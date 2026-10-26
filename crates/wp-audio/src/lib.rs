//! Аудиоплеер на базе rodio (декодирование + вывод).
//! Поддерживаемые форматы: MP3, FLAC, WAV, OGG Vorbis и другие, которые
//! умеет декодировать rodio/symphonia.
//!
//! Поведение транспорта повторяет классический Референс:
//! * `stop` сбрасывает позицию, а следующий `play` заново открывает трек;
//! * `pause` — пауза с сохранением позиции, повторный `play` продолжает;
//! * `seek` действительно перематывает декодер (через `Sink::try_seek`);
//! * громкость и баланс применяются в DSP-цепочке, а не только в UI;
//! * VU считается по RMS после EQ/громкости.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

mod eq;
pub use eq::{
    Biquad, EQ_BANDS, EQ_CLAMP, EQ_FREQS_ISO, EQ_FREQS_WIN, EQ_Q, EQ_RELEASE_SEC, Equalizer,
    Limiter,
};

use anyhow::{Context, Result};
use lofty::{Accessor, AudioFile};
use log::info;
use rodio::{Decoder, OutputStream, OutputStreamHandle, Sink, Source};

/// Состояние воспроизведения.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaybackState {
    Stopped,
    Playing,
    Paused,
}

/// Метаданные трека.
#[derive(Clone, Debug, Default)]
pub struct TrackInfo {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub duration_secs: f64,
    pub bitrate_kbps: u16,
    pub sample_rate_hz: u32,
    pub channels: u16,
    /// Расширение файла в нижнем регистре (`mp3`, `flac`, `wav`, ...).
    pub format: String,
}

impl TrackInfo {
    /// Строка для бегущей строки/плейлиста: `Исполнитель - Название`.
    pub fn display_title(&self) -> String {
        match (&self.artist, &self.title) {
            (Some(artist), Some(title)) if !artist.is_empty() => format!("{artist} - {title}"),
            (_, Some(title)) if !title.is_empty() => title.clone(),
            _ => String::from("unknown"),
        }
    }
}

/// Аудиоплеер.
#[derive(Clone)]
pub struct AudioPlayer {
    state: Arc<AudioState>,
}

#[allow(dead_code)]
struct AudioState {
    sink: Mutex<Option<Sink>>,
    output_stream: Mutex<Option<OutputStream>>,
    stream_handle: Mutex<OutputStreamHandle>,

    playing: AtomicBool,
    paused: AtomicBool,
    loaded: AtomicBool,

    position_secs: Mutex<f64>,
    position_at_play_start: Mutex<f64>,
    play_start: Mutex<Option<Instant>>,
    duration_secs: Mutex<f64>,

    volume_bits: Arc<AtomicU32>,
    balance_bits: Arc<AtomicU32>,
    meter_l: Arc<AtomicU32>,
    meter_r: Arc<AtomicU32>,

    current_path: Mutex<Option<PathBuf>>,
    current_info: Mutex<Option<TrackInfo>>,

    spectrum_buffer: Arc<Mutex<VecDeque<f32>>>,
    spectrum_buffer_len: usize,

    /// DSP-цепочка: эквалайзер + лимитер (Референс 10-band AGC).
    eq: Arc<Mutex<Equalizer>>,
}

impl AudioPlayer {
    #[allow(clippy::arc_with_non_send_sync)]
    /// Создаёт новый пустой аудиоплеер.
    pub fn new() -> Result<Self> {
        let (stream, stream_handle) = OutputStream::try_default().context("output stream")?;

        let state = Arc::new(AudioState {
            sink: Mutex::new(None),
            output_stream: Mutex::new(Some(stream)),
            stream_handle: Mutex::new(stream_handle),

            playing: AtomicBool::new(false),
            paused: AtomicBool::new(true),
            loaded: AtomicBool::new(false),

            position_secs: Mutex::new(0.0),
            position_at_play_start: Mutex::new(0.0),
            play_start: Mutex::new(None),
            duration_secs: Mutex::new(0.0),

            volume_bits: Arc::new(AtomicU32::new(0.7f32.to_bits())),
            balance_bits: Arc::new(AtomicU32::new(0.0f32.to_bits())),
            meter_l: Arc::new(AtomicU32::new(0)),
            meter_r: Arc::new(AtomicU32::new(0)),

            current_path: Mutex::new(None),
            current_info: Mutex::new(None),

            spectrum_buffer: Arc::new(Mutex::new(VecDeque::with_capacity(48000 / 2))),
            spectrum_buffer_len: 48000 / 2,

            eq: Arc::new(Mutex::new(Equalizer::new(44100, 2))),
        });

        Ok(Self { state })
    }

    /// Открывает аудиофайл. Трек встаёт на паузу в начале (как в Референс:
    /// eject/двойной клик открывает и сразу начинает играть — это делает
    /// вызывающая сторона через `play()`).
    pub fn open(&self, path: &Path) -> Result<TrackInfo> {
        info!("Opening audio file: {}", path.display());

        let file = std::fs::File::open(path).with_context(|| format!("open {path:?}"))?;
        let decoder = Decoder::new(file).with_context(|| format!("decode {path:?}"))?;
        let source = decoder.convert_samples::<f32>();

        let dsp = eq::DspSource::new(
            source,
            self.state.eq.clone(),
            self.state.spectrum_buffer.clone(),
            self.state.spectrum_buffer_len,
            self.state.volume_bits.clone(),
            self.state.balance_bits.clone(),
            self.state.meter_l.clone(),
            self.state.meter_r.clone(),
        );
        let decoder_duration = dsp.total_duration().map(|d| d.as_secs_f64()).unwrap_or(0.0);

        // Новый Sink на каждый трек: после `stop()` старый Sink уже нельзя
        // использовать повторно, поэтому он просто выбрасывается.
        let sink = {
            let handle = self.state.stream_handle.lock().unwrap().clone();
            Sink::try_new(&handle).context("sink")?
        };
        sink.set_volume(1.0);
        sink.append(dsp);
        sink.pause();

        {
            let mut slot = self.state.sink.lock().unwrap();
            if let Some(old) = slot.take() {
                old.stop();
            }
            *slot = Some(sink);
        }

        let mut track_info = Self::read_metadata(path);
        if track_info.duration_secs <= 0.0 {
            track_info.duration_secs = decoder_duration;
        }

        *self.state.position_secs.lock().unwrap() = 0.0;
        *self.state.position_at_play_start.lock().unwrap() = 0.0;
        *self.state.play_start.lock().unwrap() = None;
        *self.state.duration_secs.lock().unwrap() = track_info.duration_secs;
        *self.state.current_path.lock().unwrap() = Some(path.to_path_buf());
        *self.state.current_info.lock().unwrap() = Some(track_info.clone());

        self.state.playing.store(false, Ordering::Relaxed);
        self.state.paused.store(true, Ordering::Relaxed);
        self.state.loaded.store(true, Ordering::Relaxed);

        // Старые показания индикаторов не должны «залипать» на новом треке.
        self.state.meter_l.store(0, Ordering::Relaxed);
        self.state.meter_r.store(0, Ordering::Relaxed);
        if let Ok(mut buf) = self.state.spectrum_buffer.lock() {
            buf.clear();
        }

        Ok(track_info)
    }

    fn read_metadata(path: &Path) -> TrackInfo {
        let format = path
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let fallback_title = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(|stem| stem.to_string());

        let mut info = TrackInfo {
            title: fallback_title,
            format,
            ..TrackInfo::default()
        };

        let mut file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(_) => return info,
        };
        let Ok(tagged_file) = lofty::read_from(&mut file, true) else {
            return info;
        };

        let properties = tagged_file.properties();
        let tags = tagged_file.tags();
        let first_tag = tags.first();
        if let Some(title) = first_tag.and_then(|tag| tag.title()) {
            info.title = Some(title.to_string());
        }
        info.artist = first_tag
            .and_then(|tag| tag.artist())
            .map(|value| value.to_string());
        info.album = first_tag
            .and_then(|tag| tag.album())
            .map(|value| value.to_string());
        info.duration_secs = properties.duration().as_secs_f64();
        // lofty возвращает битрейт уже в кбит/с.
        info.bitrate_kbps = properties.audio_bitrate().unwrap_or(0).min(u16::MAX as u32) as u16;
        info.sample_rate_hz = properties.sample_rate().unwrap_or(0);
        info.channels = properties.channels().unwrap_or(0) as u16;
        info
    }

    /// Перезагружает текущий трек с начала (после `stop` или конца трека).
    fn reload_current(&self) -> bool {
        let path = self.state.current_path.lock().unwrap().clone();
        let Some(path) = path else {
            return false;
        };
        match self.open(&path) {
            Ok(_) => true,
            Err(error) => {
                log::error!("Failed to reopen {}: {error:#}", path.display());
                false
            }
        }
    }

    /// Начинает (или продолжает) воспроизведение.
    ///
    /// Если трек был остановлен, он открывается заново с начала — именно
    /// поэтому после Stop кнопка Play снова играет (в старом коде Sink
    /// оставался пустым и звука не было).
    pub fn play(&self) {
        if !self.state.loaded.load(Ordering::Relaxed) && !self.reload_current() {
            return;
        }

        let empty = self
            .state
            .sink
            .lock()
            .unwrap()
            .as_ref()
            .map(|sink| sink.empty())
            .unwrap_or(true);
        if empty && !self.reload_current() {
            return;
        }

        if let Some(sink) = self.state.sink.lock().unwrap().as_ref() {
            sink.play();
        }

        self.state.playing.store(true, Ordering::Relaxed);
        self.state.paused.store(false, Ordering::Relaxed);
        let now = Instant::now();
        *self.state.play_start.lock().unwrap() = Some(now);
        *self.state.position_at_play_start.lock().unwrap() =
            *self.state.position_secs.lock().unwrap();
        info!("Playback: playing");
    }

    /// Ставит на паузу с сохранением позиции.
    pub fn pause(&self) {
        if let Some(sink) = self.state.sink.lock().unwrap().as_ref() {
            sink.pause();
        }
        let pos = self.compute_position();
        *self.state.position_secs.lock().unwrap() = pos;
        *self.state.play_start.lock().unwrap() = None;
        self.state.playing.store(false, Ordering::Relaxed);
        self.state.paused.store(true, Ordering::Relaxed);
        info!("Playback: paused");
    }

    /// Останавливает воспроизведение и сбрасывает позицию в начало.
    pub fn stop(&self) {
        let sink = self.state.sink.lock().unwrap().take();
        if let Some(sink) = sink {
            sink.stop();
        }
        self.state.playing.store(false, Ordering::Relaxed);
        self.state.paused.store(true, Ordering::Relaxed);
        self.state.loaded.store(false, Ordering::Relaxed);
        *self.state.position_secs.lock().unwrap() = 0.0;
        *self.state.play_start.lock().unwrap() = None;
        *self.state.position_at_play_start.lock().unwrap() = 0.0;
        self.state.meter_l.store(0, Ordering::Relaxed);
        self.state.meter_r.store(0, Ordering::Relaxed);
        info!("Playback: stopped");
    }

    /// Перезапускает текущий трек с начала.
    pub fn restart(&self) {
        if self.reload_current() {
            self.play();
        }
    }

    /// Возвращает текущее состояние.
    pub fn state(&self) -> PlaybackState {
        if self.state.playing.load(Ordering::Relaxed) && !self.state.paused.load(Ordering::Relaxed)
        {
            PlaybackState::Playing
        } else if self.state.loaded.load(Ordering::Relaxed)
            && self.state.paused.load(Ordering::Relaxed)
            && *self.state.position_secs.lock().unwrap() > 0.0
        {
            PlaybackState::Paused
        } else {
            PlaybackState::Stopped
        }
    }

    /// Дошёл ли трек до конца (Sink опустел).
    pub fn finished(&self) -> bool {
        if !self.state.playing.load(Ordering::Relaxed) {
            return false;
        }
        let empty = self
            .state
            .sink
            .lock()
            .unwrap()
            .as_ref()
            .map(|sink| sink.empty())
            .unwrap_or(true);
        if empty {
            let duration = self.duration_secs();
            self.state.playing.store(false, Ordering::Relaxed);
            self.state.paused.store(true, Ordering::Relaxed);
            self.state.loaded.store(false, Ordering::Relaxed);
            *self.state.position_secs.lock().unwrap() = duration;
            *self.state.play_start.lock().unwrap() = None;
        }
        empty
    }

    /// Устанавливает громкость (0.0..1.0).
    pub fn set_volume(&self, volume: f64) {
        let volume = volume.clamp(0.0, 1.0) as f32;
        self.state
            .volume_bits
            .store(volume.to_bits(), Ordering::Relaxed);
    }

    /// Возвращает текущую громкость.
    pub fn volume(&self) -> f64 {
        f32::from_bits(self.state.volume_bits.load(Ordering::Relaxed)) as f64
    }

    /// Есть ли загруженный трек (в том числе после Stop).
    pub fn has_track(&self) -> bool {
        self.state.current_path.lock().unwrap().is_some()
    }

    /// Путь текущего трека.
    pub fn current_path(&self) -> Option<PathBuf> {
        self.state.current_path.lock().unwrap().clone()
    }

    /// Устанавливает баланс (-1.0 — левый, 0.0 — центр, +1.0 — правый).
    pub fn set_balance(&self, balance: f64) {
        let balance = balance.clamp(-1.0, 1.0) as f32;
        self.state
            .balance_bits
            .store(balance.to_bits(), Ordering::Relaxed);
    }

    /// Возвращает баланс (-1.0..+1.0).
    pub fn balance(&self) -> f64 {
        f32::from_bits(self.state.balance_bits.load(Ordering::Relaxed)) as f64
    }

    /// Текущая позиция в секундах (с учётом времени от начала воспроизведения).
    pub fn position_secs(&self) -> f64 {
        self.compute_position()
    }

    /// Вычисляет текущую позицию с учётом прошедшего времени от начала воспроизведения.
    fn compute_position(&self) -> f64 {
        let base = *self.state.position_secs.lock().unwrap();
        if self.state.playing.load(Ordering::Relaxed)
            && !self.state.paused.load(Ordering::Relaxed)
            && let Some(start) = *self.state.play_start.lock().unwrap()
        {
            let elapsed = start.elapsed().as_secs_f64();
            let start_pos = *self.state.position_at_play_start.lock().unwrap();
            let dur = *self.state.duration_secs.lock().unwrap();
            return (start_pos + elapsed).clamp(0.0, dur.max(0.0));
        }
        base
    }

    /// Длительность трека в секундах.
    pub fn duration_secs(&self) -> f64 {
        *self.state.duration_secs.lock().unwrap()
    }

    /// Прогресс воспроизведения (0.0..1.0).
    pub fn progress(&self) -> f32 {
        let pos = self.position_secs();
        let dur = self.duration_secs();
        if dur > 0.0 {
            (pos / dur).clamp(0.0, 1.0) as f32
        } else {
            0.0
        }
    }

    /// Перемотка на заданную позицию (секунды). Реально позиционирует декодер.
    pub fn seek_secs(&self, secs: f64) {
        let duration = self.state.duration_secs.lock().unwrap().max(0.0);
        let target = secs.clamp(0.0, duration);

        if self.state.loaded.load(Ordering::Relaxed)
            && let Some(sink) = self.state.sink.lock().unwrap().as_ref()
            && let Err(error) = sink.try_seek(Duration::from_secs_f64(target))
        {
            log::warn!("Seek to {target:.2}s failed: {error}");
        }

        *self.state.position_secs.lock().unwrap() = target;
        if self.state.playing.load(Ordering::Relaxed) {
            *self.state.play_start.lock().unwrap() = Some(Instant::now());
            *self.state.position_at_play_start.lock().unwrap() = target;
        }
        info!("Seek: {:.2}s", target);
    }

    // ────────────────────────────────────────────────────────────
    // Эквалайзер (Референс 10-band + preamp + лимитер)
    // ────────────────────────────────────────────────────────────

    /// Включён ли эквалайзер/лимитер.
    pub fn eq_enabled(&self) -> bool {
        self.state.eq.lock().unwrap().is_enabled()
    }

    /// Включить/выключить DSP-цепочку.
    pub fn set_eq_enabled(&self, enabled: bool) {
        self.state.eq.lock().unwrap().set_enabled(enabled);
        info!("EQ: {}", if enabled { "on" } else { "off" });
    }

    /// Установить усиление полосы `band` (0..10) в дБ (−12..12).
    pub fn set_eq_band_gain(&self, band: usize, db: f32) {
        self.state.eq.lock().unwrap().set_band_gain(band, db);
    }

    /// Усиление полосы `band` в дБ.
    pub fn eq_band_gain_db(&self, band: usize) -> f32 {
        self.state.eq.lock().unwrap().band_gain_db(band)
    }

    /// Усиления всех 10 полос в дБ.
    pub fn eq_band_gains_db(&self) -> [f32; EQ_BANDS] {
        self.state.eq.lock().unwrap().band_gains_db()
    }

    /// Установить preamp-усиление в дБ.
    pub fn set_eq_preamp(&self, db: f32) {
        self.state.eq.lock().unwrap().set_preamp(db);
    }

    pub fn eq_preamp_db(&self) -> f32 {
        self.state.eq.lock().unwrap().preamp_db()
    }

    /// Загрузить пресет Референс `.eq`: `data[0]` — preamp-byte, `data[1..=10]` —
    /// 10 полос. Байт переводится в дБ через `VALTODB`.
    pub fn eq_load_preset(&self, data: [i8; 11]) {
        self.state.eq.lock().unwrap().load_preset(data);
        info!("EQ: preset loaded");
    }

    /// Сбросить все полосы и preamp в нейтраль (0 дБ).
    pub fn eq_reset_flat(&self) {
        let mut eq = self.state.eq.lock().unwrap();
        eq.reset_flat();
        eq.set_enabled(true);
    }

    /// Метаданные текущего трека (кэшированные).
    pub fn track_info(&self) -> TrackInfo {
        self.state
            .current_info
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_default()
    }

    /// Возвращает сэмплы для спектра (последние N сэмплов, моно, -1.0..1.0).
    pub fn spectrum_samples(&self, max_samples: usize) -> Vec<f32> {
        let buf = self.state.spectrum_buffer.lock().unwrap();
        let len = buf.len().min(max_samples);
        if len == 0 {
            return Vec::new();
        }
        let start = buf.len() - len;
        buf.iter().skip(start).copied().collect()
    }

    /// VU-значение (0.0..1.0), отображённое по шкале −20…+5 дБ.
    pub fn vu(&self) -> f32 {
        if self.state() != PlaybackState::Playing {
            return 0.0;
        }
        let left = f32::from_bits(self.state.meter_l.load(Ordering::Relaxed));
        let right = f32::from_bits(self.state.meter_r.load(Ordering::Relaxed));
        let peak = left.max(right);
        if peak <= 1e-5 {
            return 0.0;
        }
        let db = 20.0 * peak.log10();
        ((db + 20.0) / 25.0).clamp(0.0, 1.0)
    }
}

impl Default for AudioPlayer {
    fn default() -> Self {
        Self::new().expect("audio player init")
    }
}

impl Drop for AudioPlayer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Режим повтора, как у кнопки REPEAT в Референс.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RepeatMode {
    Off,
    All,
    One,
}

impl RepeatMode {
    /// Следующий режим по клику: выкл → весь список → один трек → выкл.
    pub fn cycle(self) -> Self {
        match self {
            Self::Off => Self::All,
            Self::All => Self::One,
            Self::One => Self::Off,
        }
    }

    pub fn is_on(self) -> bool {
        !matches!(self, Self::Off)
    }
}

/// Запись трека в плейлисте.
#[derive(Clone, Debug)]
pub struct PlaylistEntry {
    pub path: PathBuf,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub duration_secs: f64,
}

impl PlaylistEntry {
    /// `Исполнитель - Название`, иначе название, иначе имя файла.
    pub fn display_title(&self) -> String {
        match (&self.artist, &self.title) {
            (Some(artist), Some(title)) if !artist.is_empty() && !title.is_empty() => {
                format!("{artist} - {title}")
            }
            (_, Some(title)) if !title.is_empty() => title.clone(),
            _ => self
                .path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("unknown")
                .to_string(),
        }
    }
}

/// Плейлист аудиотреков.
#[derive(Clone, Debug)]
pub struct AudioPlaylist {
    entries: Vec<PlaylistEntry>,
    current_index: Option<usize>,
    repeat: RepeatMode,
    shuffle: bool,
    rng_state: u64,
}

impl Default for AudioPlaylist {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioPlaylist {
    /// Создаёт пустой плейлист.
    pub fn new() -> Self {
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|value| value.as_nanos() as u64)
            .unwrap_or(0x9e37_79b9_7f4a_7c15);
        Self {
            entries: Vec::new(),
            current_index: None,
            repeat: RepeatMode::Off,
            shuffle: false,
            rng_state: seed | 1,
        }
    }

    /// Количество треков.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Пуст ли плейлист.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Все треки.
    pub fn entries(&self) -> &[PlaylistEntry] {
        &self.entries
    }

    /// Текущий трек.
    pub fn current(&self) -> Option<&PlaylistEntry> {
        self.current_index.and_then(|index| self.entries.get(index))
    }

    /// Индекс текущего трека.
    pub fn current_index(&self) -> Option<usize> {
        self.current_index
    }

    pub fn repeat(&self) -> RepeatMode {
        self.repeat
    }

    pub fn set_repeat(&mut self, repeat: RepeatMode) {
        self.repeat = repeat;
    }

    pub fn shuffle(&self) -> bool {
        self.shuffle
    }

    pub fn set_shuffle(&mut self, shuffle: bool) {
        self.shuffle = shuffle;
    }

    /// Суммарная длительность плейлиста в секундах.
    pub fn total_duration_secs(&self) -> f64 {
        self.entries.iter().map(|entry| entry.duration_secs).sum()
    }

    /// Добавляет трек в плейлист, читая метаданные через lofty.
    /// Возвращает индекс добавленного трека.
    pub fn add(&mut self, path: &Path) -> Result<usize> {
        let info = Self::read_entry_metadata(path)?;
        let entry = PlaylistEntry {
            path: path.to_path_buf(),
            title: info.title,
            artist: info.artist,
            duration_secs: info.duration_secs,
        };
        let was_empty = self.entries.is_empty();
        self.entries.push(entry);
        let index = self.entries.len() - 1;
        if was_empty {
            self.current_index = Some(index);
        }
        Ok(index)
    }

    /// Добавляет несколько файлов; возвращает индексы успешно добавленных.
    pub fn add_many(&mut self, paths: &[PathBuf]) -> Vec<usize> {
        let mut indices = Vec::new();
        for path in paths {
            match self.add(path) {
                Ok(index) => indices.push(index),
                Err(error) => log::warn!("Skipping {}: {error:#}", path.display()),
            }
        }
        indices
    }

    /// Удаляет трек по индексу.
    pub fn remove(&mut self, index: usize) -> Option<PlaylistEntry> {
        if index >= self.entries.len() {
            return None;
        }
        let removed = self.entries.remove(index);
        match self.current_index {
            Some(current) if current == index => {
                self.current_index = if self.entries.is_empty() {
                    None
                } else {
                    Some(current.min(self.entries.len() - 1))
                };
            }
            Some(current) if current > index => {
                self.current_index = Some(current - 1);
            }
            _ => {}
        }
        Some(removed)
    }

    /// Перемещает трек внутри плейлиста (drag & drop).
    /// Возвращает `false`, если индексы некорректны или перемещение не требуется.
    pub fn move_entry(&mut self, from: usize, to: usize) -> bool {
        if from >= self.entries.len() || to >= self.entries.len() || from == to {
            return false;
        }
        let current_path = self.current().map(|entry| entry.path.clone());
        let entry = self.entries.remove(from);
        self.entries.insert(to, entry);
        self.current_index =
            current_path.and_then(|path| self.entries.iter().position(|entry| entry.path == path));
        true
    }

    /// Удаляет несколько треков; текущий трек отслеживается по пути.
    pub fn remove_many(&mut self, indices: &[usize]) {
        let current_path = self.current().map(|entry| entry.path.clone());
        let mut indices = indices.to_vec();
        indices.sort_unstable();
        indices.dedup();
        for index in indices.into_iter().rev() {
            if index < self.entries.len() {
                self.entries.remove(index);
            }
        }
        self.current_index =
            current_path.and_then(|path| self.entries.iter().position(|entry| entry.path == path));
        if self.entries.is_empty() {
            self.current_index = None;
        }
    }

    /// Выбирает трек по индексу.
    pub fn select(&mut self, index: usize) -> bool {
        if index < self.entries.len() {
            self.current_index = Some(index);
            true
        } else {
            false
        }
    }

    fn random_index(&mut self, exclude: Option<usize>) -> Option<usize> {
        if self.entries.is_empty() {
            return None;
        }
        if self.entries.len() == 1 {
            return Some(0);
        }
        for _ in 0..32 {
            self.rng_state ^= self.rng_state << 13;
            self.rng_state ^= self.rng_state >> 7;
            self.rng_state ^= self.rng_state << 17;
            let index = (self.rng_state % self.entries.len() as u64) as usize;
            if Some(index) != exclude {
                return Some(index);
            }
        }
        Some((exclude.unwrap_or(0) + 1) % self.entries.len())
    }

    /// Следующий трек при автоматическом переходе (учитывает repeat/shuffle).
    pub fn next_auto(&mut self) -> Option<&PlaylistEntry> {
        if self.entries.is_empty() {
            return None;
        }
        let current = self.current_index.unwrap_or(0);
        let next = if self.shuffle {
            self.random_index(Some(current))?
        } else if current + 1 < self.entries.len() {
            current + 1
        } else {
            match self.repeat {
                RepeatMode::All | RepeatMode::One => 0,
                RepeatMode::Off => return None,
            }
        };
        self.current_index = Some(next);
        self.entries.get(next)
    }

    /// Следующий трек по кнопке Next (ручной переход всегда идёт вперёд).
    pub fn next_manual(&mut self) -> Option<&PlaylistEntry> {
        if self.entries.is_empty() {
            return None;
        }
        let current = self.current_index.unwrap_or(0);
        let next = if self.shuffle {
            self.random_index(Some(current))?
        } else if current + 1 < self.entries.len() {
            current + 1
        } else if self.repeat.is_on() {
            0
        } else {
            return None;
        };
        self.current_index = Some(next);
        self.entries.get(next)
    }

    /// Предыдущий трек по кнопке Prev.
    pub fn prev_manual(&mut self) -> Option<&PlaylistEntry> {
        if self.entries.is_empty() {
            return None;
        }
        let current = self.current_index.unwrap_or(0);
        let prev = if self.shuffle {
            self.random_index(Some(current))?
        } else if current > 0 {
            current - 1
        } else if self.repeat.is_on() {
            self.entries.len() - 1
        } else {
            return None;
        };
        self.current_index = Some(prev);
        self.entries.get(prev)
    }

    /// Сортировка по «Исполнитель - Название» (MISC → Sort).
    pub fn sort_by_title(&mut self) {
        let current_path = self.current().map(|entry| entry.path.clone());
        self.entries.sort_by(|left, right| {
            left.display_title()
                .to_lowercase()
                .cmp(&right.display_title().to_lowercase())
        });
        self.current_index =
            current_path.and_then(|path| self.entries.iter().position(|entry| entry.path == path));
    }

    /// Очищает плейлист.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.current_index = None;
    }

    fn read_entry_metadata(path: &Path) -> Result<PlaylistEntry> {
        let mut file = std::fs::File::open(path).with_context(|| format!("open {path:?}"))?;
        let tagged_file =
            lofty::read_from(&mut file, true).with_context(|| format!("read metadata {path:?}"))?;
        let properties = tagged_file.properties();
        let tags = tagged_file.tags();
        let first_tag = tags.first();
        Ok(PlaylistEntry {
            path: path.to_path_buf(),
            title: first_tag
                .and_then(|tag| tag.title())
                .map(|value| value.to_string())
                .or_else(|| {
                    path.file_stem()
                        .and_then(|stem| stem.to_str())
                        .map(|stem| stem.to_string())
                }),
            artist: first_tag
                .and_then(|tag| tag.artist())
                .map(|value| value.to_string()),
            duration_secs: properties.duration().as_secs_f64(),
        })
    }
}
