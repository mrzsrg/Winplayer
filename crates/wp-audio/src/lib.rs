//! Аудиоплеер на базе rodio (декодирование + вывод).
//! Поддерживаемые форматы: MP3, FLAC, WAV, OGG Vorbis, MPEG-4 Audio
//! (`.m4a`/`.mp4`, AAC/ALAC) и другие, которые умеют декодировать
//! rodio/symphonia. MPEG-4 декодируется напрямую через Symphonia, потому
//! что rodio не умеет открывать этот контейнер из файла без паники
//! (см. модуль `symphonia_source`).
//!
//! Поведение транспорта повторяет классический референсный плеер:
//! * `stop` сбрасывает позицию, а следующий `play` заново открывает трек;
//! * `pause` — пауза с сохранением позиции, повторный `play` продолжает;
//! * `seek` действительно перематывает декодер (через `Sink::try_seek`);
//! * громкость и баланс применяются в DSP-цепочке, а не только в UI;
//! * VU считается по RMS после тембра (bass/treble) и громкости: тишина/
//!   нулевая громкость — стрелка в покое.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

mod symphonia_source;
mod tone;
pub use tone::{
    BASS_FREQ_HZ, Biquad, Limiter, LIMITER_RELEASE_SEC, LIMITER_THRESHOLD, SpectrumWindow, Tone,
    ToneParams, TREBLE_FREQ_HZ, TONE_MAX_DB,
};

use anyhow::{Context, Result};
use lofty::{Accessor, AudioFile};
use log::info;
use rodio::{Decoder, OutputStream, OutputStreamHandle, Sink, Source};
use symphonia_source::SymphoniaSource;

/// Состояние воспроизведения.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaybackState {
    Stopped,
    Playing,
    Paused,
}

/// Нижняя граница шкалы VU (дБ): тихие фрагменты начинают отклонять стрелку.
/// Переводит пиковый уровень канала в положение стрелки VU (0.0..1.0).
fn vu_level(peak: f32) -> f32 {
    if peak <= 1e-5 {
        return 0.0;
    }
    let db = 20.0 * peak.log10();
    ((db - VU_DB_FLOOR) / (VU_DB_CEIL - VU_DB_FLOOR)).clamp(0.0, 1.0)
}

const VU_DB_FLOOR: f32 = -45.0;
/// Верхняя граница шкалы VU (дБ): выше — стрелка у правого упора.
const VU_DB_CEIL: f32 = 3.0;
/// Размер окна спектра (моно-сэмплы): UI берёт последние 2048.
const SPECTRUM_WINDOW_SAMPLES: usize = 8192;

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

/// Аудиогосударство, разделяемое между UI-потоком (только чтение)
/// и аудио-потоком (чтение + запись). Хранится в `Arc` внутри `AudioPlayer`.
pub struct AudioState {
    /// Текущий sink (существует, пока играет трек).
    pub sink: Mutex<Option<Sink>>,
    /// Аудиопоток rodio (удерживается живым до выключения звука).
    pub output_stream: Mutex<Option<OutputStream>>,
    /// Дескриптор потока (нужен для создания Sink).
    pub stream_handle: Mutex<OutputStreamHandle>,

    pub playing: AtomicBool,
    pub paused: AtomicBool,
    pub loaded: AtomicBool,
    /// Последняя попытка открыть трек завершилась ошибкой/паникой декодера.
    /// Запрещает `play()` автоматически переоткрывать такой файл.
    pub open_failed: AtomicBool,

    pub position_secs: Mutex<f64>,
    pub position_at_play_start: Mutex<f64>,
    pub play_start: Mutex<Option<Instant>>,
    pub duration_secs: Mutex<f64>,

    pub volume_bits: Arc<AtomicU32>,
    pub balance_bits: Arc<AtomicU32>,
    pub meter_l: Arc<AtomicU32>,
    pub meter_r: Arc<AtomicU32>,

    pub current_path: Mutex<Option<PathBuf>>,
    pub current_info: Mutex<Option<TrackInfo>>,

    pub spectrum: Arc<SpectrumWindow>,

    /// DSP-цепочка: тембр (bass/treble) + лимитер.
    /// `tone` обёрнут в `Mutex` — только producer-поток вызывает `process()`.
    /// UI пишет параметры через `tone_params` (lock-free атомики).
    pub tone: Arc<Mutex<Tone>>,
    /// Lock-free runtime-параметры тембра (bass/treble).
    pub tone_params: Arc<ToneParams>,
}

// SAFETY: `AudioState` is shared between the audio thread (which owns and
// operates `OutputStream` / `Sink` / `OutputStreamHandle`) and the UI thread
// (read-only access via `Mutex`/atomic fields).  `rodio::OutputStream` wraps a
// `cpal::Stream` whose inner handle is `*mut ()` and is therefore `!Send`.
// However, in practice the stream is created, used and destroyed entirely
// within the dedicated audio thread spawned by `AudioDriver`; the UI thread
// never dereferences or moves the stream itself — it only reads the atomic
// and Mutex-guarded scalar fields (position, volume, tone params, …).
// All cross-thread communication goes through the `AudioCmd` channel, and
// `Mutex` guarantees exclusive access to each resource.  This makes the
// `unsafe impl` sound for the usage pattern in this crate.
unsafe impl Send for AudioState {}
unsafe impl Sync for AudioState {}

impl AudioPlayer {
    #[allow(clippy::arc_with_non_send_sync)]
    /// Создаёт новый пустой аудиоплеер.
    pub fn new() -> Result<Self> {
        let (stream, stream_handle) = OutputStream::try_default().context("output stream")?;

        let tone = Tone::new(44100, 2);
        let tone_params = tone.params().clone();
        let tone = Arc::new(Mutex::new(tone));

        let state = Arc::new(AudioState {
            sink: Mutex::new(None),
            output_stream: Mutex::new(Some(stream)),
            stream_handle: Mutex::new(stream_handle),

            playing: AtomicBool::new(false),
            paused: AtomicBool::new(true),
            loaded: AtomicBool::new(false),
            open_failed: AtomicBool::new(false),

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

            spectrum: Arc::new(SpectrumWindow::new(SPECTRUM_WINDOW_SAMPLES)),

            tone,
            tone_params,
        });

        Ok(Self { state })
    }

    /// Открывает аудиофайл. Трек встаёт на паузу в начале (как в референсном плеере:
    /// eject/двойной клик открывает и сразу начинает играть — это делает
    /// вызывающая сторона через `play()`).
    ///
    /// Декодеры сторонних форматов иногда паникуют на повреждённых файлах
    /// (например, rodio/symphonia для M4A с ошибкой seek при инициализации).
    /// Такая паника не должна убивать аудиопоток: перехватываем её и
    /// возвращаем обычную ошибку, чтобы плеер мог продолжить работу.
    /// (MPEG-4 теперь декодируется своим источником и до этого места не
    /// доходит, но защита остаётся для прочих форматов и битых файлов.)
    pub fn open(&self, path: &Path) -> Result<TrackInfo> {
        match catch_unwind(AssertUnwindSafe(|| self.open_inner(path))) {
            Ok(result) => result,
            Err(_) => Err(anyhow::anyhow!(
                "decoder panicked while opening {}",
                path.display()
            )),
        }
    }

    /// Открывает декодированный источник сэмплов для файла.
    ///
    /// MPEG-4 (`.m4a`, `.mp4`, `.m4b`, `.aac`) декодируется напрямую через
    /// Symphonia: rodio для этого контейнера паникует на инициализации
    /// (см. модуль `symphonia_source`). Остальные форматы идут проверенным
    /// путём rodio; если он не справился — пробуем Symphonia как запасной
    /// вариант (например, файл с неверным расширением).
    fn open_source(path: &Path) -> Result<Box<dyn Source<Item = f32> + Send>> {
        let extension = path
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();

        if matches!(extension.as_str(), "m4a" | "m4b" | "mp4" | "aac") {
            let source = SymphoniaSource::open(path)?;
            info!("Decoder: Symphonia (MPEG-4)");
            return Ok(Box::new(source));
        }

        let file = std::fs::File::open(path).with_context(|| format!("open {path:?}"))?;
        match Decoder::new(file) {
            Ok(decoder) => Ok(Box::new(decoder.convert_samples::<f32>())),
            Err(error) => {
                log::warn!("rodio failed to open {path:?}: {error:#}; retrying with Symphonia");
                let source = SymphoniaSource::open(path)
                    .with_context(|| format!("decode {path:?} (rodio: {error:#})"))?;
                Ok(Box::new(source))
            }
        }
    }

    fn open_inner(&self, path: &Path) -> Result<TrackInfo> {
        info!("Opening audio file: {}", path.display());

        let source = Self::open_source(path)?;

        let dsp = tone::DspSource::new(
            source,
            self.state.tone.clone(),
            self.state.spectrum.clone(),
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
        self.state.open_failed.store(false, Ordering::Relaxed);

        // Старые показания индикаторов не должны «залипать» на новом треке.
        self.state.meter_l.store(0, Ordering::Relaxed);
        self.state.meter_r.store(0, Ordering::Relaxed);
        self.state.spectrum.clear();

        Ok(track_info)
    }

    /// Фиксирует трек, который не удалось открыть.
    ///
    /// Без этого `current_path` оставался бы указывать на предыдущий трек,
    /// и следующая команда `Play` (она всегда идёт сразу за `Open`) снова
    /// запускала бы его. Пользователь при этом видел бы, что переключение
    /// на «сломанный» трек не сработало.
    fn mark_open_failed(&self, path: &Path) {
        *self.state.position_secs.lock().unwrap() = 0.0;
        *self.state.position_at_play_start.lock().unwrap() = 0.0;
        *self.state.play_start.lock().unwrap() = None;
        *self.state.duration_secs.lock().unwrap() = 0.0;
        *self.state.current_path.lock().unwrap() = Some(path.to_path_buf());
        *self.state.current_info.lock().unwrap() = Some(Self::read_metadata(path));
        self.state.loaded.store(false, Ordering::Relaxed);
        self.state.open_failed.store(true, Ordering::Relaxed);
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
        if self.state.open_failed.load(Ordering::Relaxed) {
            return false;
        }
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
        self.state.spectrum.clear();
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

    /// Дошёл ли трек до конца (Sink опустел). Только чтение — не изменяет состояние.
    ///
    /// В отдельном потоке используйте `check_finished()`, который обновляет
    /// состояние (playing/paused/loaded) при окончании трека.
    pub fn finished(&self) -> bool {
        if !self.state.playing.load(Ordering::Relaxed) {
            return false;
        }
        let Ok(sink) = self.state.sink.try_lock() else {
            // Аудиопоток сейчас удерживает лок (открывает новый трек).
            // Не блокируем UI — считаем, что трек не закончился.
            return false;
        };
        sink.as_ref().map(|sink| sink.empty()).unwrap_or(true)
    }

    /// Проверяет окончание трека и обновляет состояние (playing/paused/loaded).
    /// Должен вызываться периодически из аудиопотока.
    pub fn check_finished(&self) {
        if !self.state.playing.load(Ordering::Relaxed) {
            return;
        }
        let empty = {
            let sink_lock = self.state.sink.lock();
            match sink_lock {
                Ok(sink) => sink.as_ref().map(|sink| sink.empty()).unwrap_or(true),
                Err(p) => p
                    .into_inner()
                    .as_ref()
                    .map(|sink| sink.empty())
                    .unwrap_or(true),
            }
        };
        if empty {
            let duration = self.state.duration_secs.lock().map(|g| *g).unwrap_or(0.0);
            self.state.playing.store(false, Ordering::Relaxed);
            self.state.paused.store(true, Ordering::Relaxed);
            self.state.loaded.store(false, Ordering::Relaxed);
            *self.state.position_secs.lock().unwrap() = duration;
            *self.state.play_start.lock().unwrap() = None;
            info!("Track ended");
        }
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
    // Тембр (bass/treble + лимитер)
    // ────────────────────────────────────────────────────────────

    /// Установить усиление баса в дБ (−12..+12).
    pub fn set_bass(&self, db: f32) {
        self.state.tone_params.set_bass(db);
    }

    /// Усиление баса в дБ.
    pub fn bass_db(&self) -> f32 {
        self.state.tone_params.bass_db()
    }

    /// Установить усиление высоких в дБ (−12..+12).
    pub fn set_treble(&self, db: f32) {
        self.state.tone_params.set_treble(db);
    }

    /// Усиление высоких в дБ.
    pub fn treble_db(&self) -> f32 {
        self.state.tone_params.treble_db()
    }

    /// Быстрый снимок тембра: (bass, treble) в дБ.
    pub fn tone_snapshot(&self) -> (f32, f32) {
        self.state.tone_params.snapshot()
    }

    /// Сбросить тембр в нейтраль (0 дБ).
    pub fn tone_reset_flat(&self) {
        self.state.tone_params.set_all(0.0, 0.0);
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
    ///
    /// Последние `max_samples` моно-сэмплов для спектра. Чтение из lock-free
    /// окна: audio callback ничего не блокирует.
    pub fn spectrum_samples(&self, max_samples: usize) -> Vec<f32> {
        self.state.spectrum.latest(max_samples)
    }

    /// VU-значение (0.0..1.0), отображённое по шкале −45…+3 дБ.
    ///
    /// Шкала шире «печатной» (−20…+5 дБ на циферблате): типичный RMS трека
    /// около −12 dBFS, и при громкости по умолчанию (0.7) стрелка держится
    /// в середине шкалы. Метр считается после регулятора громкости, поэтому
    /// в тишине и при нулевой громкости стрелка остаётся в покое.
    pub fn vu(&self) -> f32 {
        let (left, right) = self.vu_channels();
        left.max(right)
    }

    /// VU-значения (0.0..1.0) отдельно для левого и правого каналов.
    ///
    /// Используется двухканальным индикатором: каждая стрелка показывает
    /// уровень своего канала, поэтому панорама и стерео-эффекты видны
    /// на обоих приборах независимо.
    pub fn vu_channels(&self) -> (f32, f32) {
        if self.state() != PlaybackState::Playing {
            return (0.0, 0.0);
        }
        let left = f32::from_bits(self.state.meter_l.load(Ordering::Relaxed));
        let right = f32::from_bits(self.state.meter_r.load(Ordering::Relaxed));
        (vu_level(left), vu_level(right))
    }

    /// Освобождает `output_stream` и `sink`, чтобы корректно завершить
    /// аудиоустройство. Вызывается из аудиопотока при остановке.
    pub fn release_output_stream(&self) {
        {
            let sink_lock = self.state.sink.lock();
            if let Ok(mut slot) = sink_lock
                && let Some(sink) = slot.take()
            {
                sink.stop();
            }
        }
        *self
            .state
            .output_stream
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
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

// ────────────────────────────────────────────────────────────
// Аудиодрайвер: AudioPlayer в отдельном потоке с каналом команд
// ────────────────────────────────────────────────────────────

/// Команды для отдельного аудиопотока. Все изменяющие операции
/// (open, play, pause, stop, seek, тембр) отправляются через канал,
/// чтобы не блокировать UI‑поток. Состояние чтения (позиция, спектр,
/// VU‑метры, метаданные) доступно через `AudioDriver::state()`.
#[derive(Debug)]
pub enum AudioCmd {
    /// Открыть файл (асинхронно, не блокирует UI).
    Open(PathBuf),
    /// Начать/продолжить воспроизведение.
    Play,
    /// Пауза.
    Pause,
    /// Остановить и сбросить позицию.
    Stop,
    /// Перезапустить текущий трек с начала.
    Restart,
    /// Перемотать на `secs` секунд.
    SeekSecs(f64),
    /// Установить громкость (0.0..1.0).
    SetVolume(f32),
    /// Установить баланс (-1.0..=1.0).
    SetBalance(f32),
    /// Установить усиление баса в дБ.
    SetBass(f32),
    /// Установить усиление высоких в дБ.
    SetTreble(f32),
    /// Установить обе ручки тембра одной командой.
    SetTone(f32, f32),
    /// Сбросить тембр в нейтраль (0 дБ).
    ToneResetFlat,
    /// Завершить аудиопоток (graceful shutdown).
    Shutdown,
}

/// Аудиодрайвер с вынесенным в отдельный поток `AudioPlayer`.
///
/// UI‑поток читает состояние через `state()` (Arc<AudioState>) и отправляет
/// изменяющие команды через канал `cmd_tx`. Это предотвращает блокировку
/// UI на время загрузки файла, перемотки и других тяжёлых операций.
pub struct AudioDriver {
    /// Клон `AudioPlayer` с тем же `Arc<AudioState>` — только для чтения.
    reader: AudioPlayer,
    /// Канал команд к аудиопотоку.
    cmd_tx: mpsc::Sender<AudioCmd>,
    /// Хэндл потока (хранится для жизни потока до Drop).
    thread: Option<JoinHandle<()>>,
}

impl AudioDriver {
    /// Создаёт драйвер и запускает аудиопоток.
    ///
    /// Аудиопоток создаёт `AudioPlayer`, а затем обрабатывает команды
    /// из канала. Периодически (каждые ~80 мс) проверяет окончание трека.
    pub fn new() -> Result<Self> {
        let (cmd_tx, cmd_rx) = mpsc::channel::<AudioCmd>();
        let (init_tx, init_rx) = mpsc::channel::<AudioPlayer>();

        let thread = thread::spawn(move || {
            let player = match AudioPlayer::new() {
                Ok(p) => p,
                Err(error) => {
                    log::error!("AudioDriver: AudioPlayer init failed: {error:#}");
                    return;
                }
            };

            // Доставляем клон для UI (тот же Arc<AudioState>).
            let reader = player.clone();
            if init_tx.send(reader).is_err() {
                return; // UI уже ушёл.
            }

            // Главный цикл: обрабатываем команды с таймаутом,
            // чтобы периодически проверять окончание трека.
            loop {
                match cmd_rx.recv_timeout(Duration::from_millis(80)) {
                    Ok(AudioCmd::Shutdown) => {
                        player.stop();
                        player.release_output_stream();
                        break;
                    }
                    Ok(cmd) => {
                        // Декодеры могут паниковать на битых файлах. Паника
                        // внутри обработчика не должна завершать аудиопоток:
                        // иначе канал команд закрывается и UI перестаёт
                        // реагировать на кнопки до перезапуска приложения.
                        let handled = catch_unwind(AssertUnwindSafe(|| handle_cmd(&player, cmd)));
                        if handled.is_err() {
                            log::error!(
                                "Audio thread: command handler panicked, resetting playback"
                            );
                            let _ = catch_unwind(AssertUnwindSafe(|| player.stop()));
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        player.check_finished();
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        });

        let reader = init_rx
            .recv()
            .context("audio thread did not respond during initialization")?;

        Ok(Self {
            reader,
            cmd_tx,
            thread: Some(thread),
        })
    }

    /// Отправляет команду в аудиопоток (неблокирующая операция).
    pub fn send(&self, cmd: AudioCmd) {
        if let Err(error) = self.cmd_tx.send(cmd) {
            log::error!("AudioDriver: command channel disconnected: {error}");
        }
    }

    // ─── Методы чтения (делегируются reader) ───

    /// Состояние воспроизведения.
    pub fn state(&self) -> PlaybackState {
        self.reader.state()
    }
    /// Текущая позиция в секундах.
    pub fn position_secs(&self) -> f64 {
        self.reader.position_secs()
    }
    /// Длительность трека в секундах.
    pub fn duration_secs(&self) -> f64 {
        self.reader.duration_secs()
    }
    /// Прогресс воспроизведения (0.0..1.0).
    pub fn progress(&self) -> f32 {
        self.reader.progress()
    }
    /// Текущая громкость (0.0..1.0).
    pub fn volume(&self) -> f64 {
        self.reader.volume()
    }
    /// Текущий баланс (-1.0..=1.0).
    pub fn balance(&self) -> f64 {
        self.reader.balance()
    }
    /// Есть ли загруженный трек.
    pub fn has_track(&self) -> bool {
        self.reader.has_track()
    }
    /// Путь текущего трека.
    pub fn current_path(&self) -> Option<PathBuf> {
        self.reader.current_path()
    }
    /// Дошёл ли трек до конца (только чтение).
    pub fn finished(&self) -> bool {
        self.reader.finished()
    }
    /// Метаданные текущего трека.
    pub fn track_info(&self) -> TrackInfo {
        self.reader.track_info()
    }
    /// Сэмплы спектра (последние N, моно, -1.0..1.0).
    pub fn spectrum_samples(&self, max_samples: usize) -> Vec<f32> {
        self.reader.spectrum_samples(max_samples)
    }
    /// VU‑значение (0.0..1.0), максимум по обоим каналам.
    pub fn vu(&self) -> f32 {
        self.reader.vu()
    }
    /// VU‑значения по каналам (левый, правый), 0.0..1.0.
    pub fn vu_channels(&self) -> (f32, f32) {
        self.reader.vu_channels()
    }
    /// Усиление баса в дБ.
    pub fn bass_db(&self) -> f32 {
        self.reader.bass_db()
    }
    /// Усиление высоких в дБ.
    pub fn treble_db(&self) -> f32 {
        self.reader.treble_db()
    }
    /// Быстрый снимок тембра: (bass, treble) в дБ.
    pub fn tone_snapshot(&self) -> (f32, f32) {
        self.reader.tone_snapshot()
    }

    // ─── Методы изменения (через канал) ───

    /// Открывает файл асинхронно (не блокирует UI).
    pub fn open(&self, path: &Path) {
        self.send(AudioCmd::Open(path.to_path_buf()));
    }
    /// Начать воспроизведение.
    pub fn play(&self) {
        self.send(AudioCmd::Play);
    }
    /// Пауза.
    pub fn pause(&self) {
        self.send(AudioCmd::Pause);
    }
    /// Остановить.
    pub fn stop(&self) {
        self.send(AudioCmd::Stop);
    }
    /// Перезапустить трек.
    pub fn restart(&self) {
        self.send(AudioCmd::Restart);
    }
    /// Перемотка (асинхронно).
    pub fn seek_secs(&self, secs: f64) {
        self.send(AudioCmd::SeekSecs(secs));
    }
    /// Установить громкость (0.0..1.0).
    pub fn set_volume(&self, volume: f64) {
        let volume = volume.clamp(0.0, 1.0) as f32;
        self.reader.state.volume_bits.store(volume.to_bits(), Ordering::Relaxed);
    }
    /// Установить баланс (-1.0..=1.0).
    pub fn set_balance(&self, balance: f64) {
        let balance = balance.clamp(-1.0, 1.0) as f32;
        self.reader.state.balance_bits.store(balance.to_bits(), Ordering::Relaxed);
    }
    /// Установить усиление баса в дБ.
    pub fn set_bass(&self, db: f32) {
        self.reader.state.tone_params.set_bass(db);
    }
    /// Установить усиление высоких в дБ.
    pub fn set_treble(&self, db: f32) {
        self.reader.state.tone_params.set_treble(db);
    }
    /// Установить обе ручки тембра одной командой.
    pub fn set_tone(&self, bass_db: f32, treble_db: f32) {
        self.reader.state.tone_params.set_all(bass_db, treble_db);
    }
    /// Сбросить тембр в нейтраль.
    pub fn tone_reset_flat(&self) {
        self.send(AudioCmd::ToneResetFlat);
    }
}

/// Обрабатывает одну команду в аудиопотоке.
fn handle_cmd(player: &AudioPlayer, cmd: AudioCmd) {
    match cmd {
        AudioCmd::Open(path) => match player.open(&path) {
            Ok(info) => log::info!(
                "Opened: {} ({} kbps, {} Hz, {} ch, {})",
                info.display_title(),
                info.bitrate_kbps,
                info.sample_rate_hz,
                info.channels,
                info.format.to_uppercase(),
            ),
            Err(error) => {
                log::error!("Failed to open {}: {error:#}", path.display());
                player.stop();
                player.mark_open_failed(&path);
            }
        },
        AudioCmd::Play => player.play(),
        AudioCmd::Pause => player.pause(),
        AudioCmd::Stop => player.stop(),
        AudioCmd::Restart => player.restart(),
        AudioCmd::SeekSecs(secs) => player.seek_secs(secs),
        AudioCmd::SetVolume(v) => player.set_volume(v as f64),
        AudioCmd::SetBalance(b) => player.set_balance(b as f64),
        AudioCmd::SetBass(db) => player.set_bass(db),
        AudioCmd::SetTreble(db) => player.set_treble(db),
        AudioCmd::SetTone(bass, treble) => player.state.tone_params.set_all(bass, treble),
        AudioCmd::ToneResetFlat => player.tone_reset_flat(),
        AudioCmd::Shutdown => {}
    }
}

impl Default for AudioDriver {
    fn default() -> Self {
        Self::new().expect("audio driver init")
    }
}

impl Drop for AudioDriver {
    fn drop(&mut self) {
        self.send(AudioCmd::Shutdown);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

/// Режим повтора, как у кнопки REPEAT.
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
