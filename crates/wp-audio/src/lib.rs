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

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(windows)]
mod capture;
mod convert;
mod effects;
#[cfg(windows)]
mod exclusive;
mod symphonia_source;
mod tone;

use effects::{EffectData, EffectMixer, EffectsSource};
pub use tone::{
    BASS_FREQ_HZ, Biquad, SpectrumWindow, TONE_MAX_DB, TREBLE_FREQ_HZ, Tone, ToneParams,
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
/// Минимальная длительность фейд-аута перед паузой/остановкой, мс.
///
/// Усиление сглаживается с τ ≈ 3 мс, поэтому 20 мс хватает, чтобы уйти
/// ниже −55 дБ. Для WASAPI exclusive дополнительно выжидается реальная
/// длительность буфера устройства (она может быть ~100 мс): иначе Stop
/// срезал бы ещё не затухший звук. См. `with_fade_out`.
const FADE_OUT_MS: u64 = 20;

/// Сколько раз пробовать открыть shared-выход для эффектов.
///
/// Exclusive-поток отпускает `IAudioClient` и только потом гасит флаг жизни,
/// поэтому первый щелчок после сбоя exclusive может прийти на ещё занятое
/// устройство. Три попытки с паузой покрывают эту гонку.
const EFFECT_OUTPUT_ATTEMPTS: u32 = 3;
/// Пауза между попытками открыть shared-выход для эффектов, мс.
const EFFECT_OUTPUT_RETRY_MS: u64 = 15;

/// Частота дискретизации, с которой cpal/rodio откроют устройство вывода.
///
/// В shared-режиме WASAPI это частота микшера Windows (обычно 48 кГц):
/// открыть поток с другой частотой нельзя, поэтому источники приходится
/// ресемплировать — см. модуль [`convert`].
fn default_output_rate() -> Option<u32> {
    use cpal::traits::{DeviceTrait, HostTrait};

    let host = cpal::default_host();
    let device = host.default_output_device()?;
    let config = device.default_output_config().ok()?;
    Some(config.sample_rate().0)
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

/// Активный выход плеера.
///
/// `Exclusive` — bit-perfect WASAPI exclusive на нативной частоте файла
/// (см. модуль [`exclusive`]); `Rodio` — обычный shared-вывод Windows,
/// куда источник попадает через sinc-ресемплер, если частота не совпала.
enum PlayerSink {
    Rodio(Sink),
    #[cfg(windows)]
    Exclusive(exclusive::ExclusiveSink),
}

impl PlayerSink {
    fn play(&self) {
        match self {
            Self::Rodio(sink) => sink.play(),
            #[cfg(windows)]
            Self::Exclusive(sink) => sink.play(),
        }
    }

    fn pause(&self) {
        match self {
            Self::Rodio(sink) => sink.pause(),
            #[cfg(windows)]
            Self::Exclusive(sink) => sink.pause(),
        }
    }

    fn stop(&self) {
        match self {
            Self::Rodio(sink) => sink.stop(),
            #[cfg(windows)]
            Self::Exclusive(sink) => sink.stop(),
        }
    }

    fn empty(&self) -> bool {
        match self {
            Self::Rodio(sink) => sink.empty(),
            #[cfg(windows)]
            Self::Exclusive(sink) => sink.empty(),
        }
    }

    fn try_seek(&self, position: Duration) -> std::result::Result<(), String> {
        match self {
            Self::Rodio(sink) => sink.try_seek(position).map_err(|error| error.to_string()),
            #[cfg(windows)]
            Self::Exclusive(sink) => sink.try_seek(position),
        }
    }

    /// Задержка выходного буфера, мс (нужна для длительности фейд-аута).
    fn latency_ms(&self) -> u64 {
        match self {
            Self::Rodio(_) => 0,
            #[cfg(windows)]
            Self::Exclusive(sink) => sink.latency_ms(),
        }
    }

    /// Выводит ли sink короткие эффекты сам, в своём рендер-цикле.
    ///
    /// Exclusive-поток микширует эффекты вместе с треком, но только пока он
    /// жив. Завершившийся поток (сбой WASAPI, ошибка устройства) уже ничего не
    /// рендерит, поэтому эффектам нужен отдельный shared-sink — иначе щелчки
    /// «Ноты» пропадали бы молча.
    fn renders_effects(&self) -> bool {
        #[cfg(windows)]
        {
            match self {
                Self::Exclusive(sink) => sink.is_alive(),
                Self::Rodio(_) => false,
            }
        }
        #[cfg(not(windows))]
        {
            false
        }
    }
}

/// Аудиогосударство, разделяемое между UI-потоком (только чтение)
/// и аудио-потоком (чтение + запись). Хранится в `Arc` внутри `AudioPlayer`.
pub struct AudioState {
    /// Текущий sink (существует, пока играет трек).
    pub(crate) sink: Mutex<Option<PlayerSink>>,
    /// Аудиопоток rodio. Создаётся лениво — только если exclusive-путь
    /// недоступен; shared-поток не должен мешать exclusive-устройству.
    pub output_stream: Mutex<Option<OutputStream>>,
    /// Дескриптор потока (нужен для создания Sink).
    pub stream_handle: Mutex<Option<OutputStreamHandle>>,

    pub playing: AtomicBool,
    pub paused: AtomicBool,
    pub loaded: AtomicBool,
    /// Трек сейчас открывается (декодер, устройство, DSP). Пока флаг поднят,
    /// старый пустой sink ещё может лежать в слоте, поэтому `finished()` не
    /// должен сообщать о конце трека — иначе UI успевает несколько раз
    /// обработать «конец» и остановить только что запущенный следующий трек.
    pub opening: AtomicBool,
    /// UI уже получил сигнал «трек закончился». Конец сообщается один раз,
    /// чтобы повторные кадры не слали Stop десятки раз, пока аудиопоток
    /// останавливает exclusive-устройство.
    pub end_reported: AtomicBool,
    /// Последняя попытка открыть трек завершилась ошибкой/паникой декодера.
    /// Запрещает `play()` автоматически переоткрывать такой файл.
    pub open_failed: AtomicBool,

    pub position_secs: Mutex<f64>,
    pub position_at_play_start: Mutex<f64>,
    pub play_start: Mutex<Option<Instant>>,
    pub duration_secs: Mutex<f64>,

    /// Текущий трек выведен через shared только потому, что в системе
    /// работает программа записи (OBS и т.п.). После её закрытия плеер
    /// возвращается на exclusive-вывод (см. `sync_output_mode`).
    ///
    /// Явная настройка `WINPLAYER_OUTPUT=shared` этот флаг не поднимает:
    /// тогда exclusive не включается вообще.
    pub(crate) shared_for_capture: AtomicBool,

    pub volume_bits: Arc<AtomicU32>,
    pub balance_bits: Arc<AtomicU32>,
    /// Уровни каналов: регуляторы «СПРОИЗВЕДЕНИЕ» I и II канала магнитофона
    /// «Нота-202». Отдельная пара ручек поверх общей громкости, поэтому по
    /// умолчанию обе в 1.0.
    pub left_level_bits: Arc<AtomicU32>,
    pub right_level_bits: Arc<AtomicU32>,
    /// Темп протяжки: 1.0 — обычная скорость, 0.5 — лента 9,53 см/с.
    pub speed_bits: Arc<AtomicU32>,
    pub meter_l: Arc<AtomicU32>,
    pub meter_r: Arc<AtomicU32>,

    pub current_path: Mutex<Option<PathBuf>>,
    pub current_info: Mutex<Option<TrackInfo>>,

    /// Микшер коротких эффектов (щелчки «Ноты», перемотка).
    ///
    /// В exclusive-режиме он подмешивается прямо в рендер-цикл устройства
    /// (см. [`exclusive::render_loop`]); в shared-режиме — в отдельный
    /// rodio-sink с источником [`EffectsSource`], который продолжает играть
    /// даже когда основной трек стоит на паузе.
    pub(crate) effect_mixer: Arc<Mutex<EffectMixer>>,
    /// Отдельный sink для эффектов в shared-режиме.
    pub(crate) effect_sink: Mutex<Option<Sink>>,
    /// Кэш декодированных эффектов по пути.
    pub(crate) effect_cache: Mutex<HashMap<PathBuf, Arc<EffectData>>>,

    pub spectrum: Arc<SpectrumWindow>,

    /// Частота дискретизации устройства вывода (WASAPI mix format).
    /// Источники с другой частотой ресемплируются в неё нашим sinc-фильтром,
    /// иначе rodio сделал бы это линейной интерполяцией.
    output_rate: Option<u32>,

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
    ///
    /// Аудиоустройство здесь ещё не открывается: сначала трек пробует
    /// WASAPI exclusive на нативной частоте файла, и только при неудаче
    /// лениво создаётся обычный shared-поток rodio. Если открыть rodio
    /// сразу, его поток занял бы устройство и мешал exclusive-у.
    pub fn new() -> Result<Self> {
        let output_rate = default_output_rate();
        if let Some(rate) = output_rate {
            info!("Output device sample rate: {rate} Hz");
        } else {
            log::warn!("Could not query output device sample rate; rodio will resample");
        }
        #[cfg(windows)]
        match exclusive::mode() {
            exclusive::OutputMode::Exclusive => info!(
                "WASAPI exclusive output enabled (best quality; WINPLAYER_OUTPUT=shared switches to recording mode)"
            ),
            exclusive::OutputMode::SharedRequested => info!(
                "Recording mode: shared output (WINPLAYER_OUTPUT=shared); OBS captures it natively"
            ),
            exclusive::OutputMode::SharedForCapture => info!(
                "Recording mode: shared output because a capture app is running; OBS captures it natively"
            ),
        }

        let tone = Tone::new(44100, 2);
        let tone_params = tone.params().clone();
        let tone = Arc::new(Mutex::new(tone));

        let state = Arc::new(AudioState {
            sink: Mutex::new(None),
            output_stream: Mutex::new(None),
            stream_handle: Mutex::new(None),

            playing: AtomicBool::new(false),
            paused: AtomicBool::new(true),
            loaded: AtomicBool::new(false),
            opening: AtomicBool::new(false),
            end_reported: AtomicBool::new(false),
            open_failed: AtomicBool::new(false),

            position_secs: Mutex::new(0.0),
            position_at_play_start: Mutex::new(0.0),
            play_start: Mutex::new(None),
            duration_secs: Mutex::new(0.0),
            shared_for_capture: AtomicBool::new(false),

            volume_bits: Arc::new(AtomicU32::new(0.7f32.to_bits())),
            balance_bits: Arc::new(AtomicU32::new(0.0f32.to_bits())),
            left_level_bits: Arc::new(AtomicU32::new(1.0f32.to_bits())),
            right_level_bits: Arc::new(AtomicU32::new(1.0f32.to_bits())),
            speed_bits: Arc::new(AtomicU32::new(1.0f32.to_bits())),
            meter_l: Arc::new(AtomicU32::new(0)),
            meter_r: Arc::new(AtomicU32::new(0)),

            current_path: Mutex::new(None),
            current_info: Mutex::new(None),

            effect_mixer: Arc::new(Mutex::new(EffectMixer::new())),
            effect_sink: Mutex::new(None),
            effect_cache: Mutex::new(HashMap::new()),

            spectrum: Arc::new(SpectrumWindow::new(SPECTRUM_WINDOW_SAMPLES)),

            output_rate,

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
        self.state.opening.store(true, Ordering::Release);
        let result = match catch_unwind(AssertUnwindSafe(|| self.open_inner(path))) {
            Ok(result) => result,
            Err(_) => Err(anyhow::anyhow!(
                "decoder panicked while opening {}",
                path.display()
            )),
        };
        self.state.opening.store(false, Ordering::Release);
        result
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

        // Темп ленты: замедление делает sinc-ресемплер ещё до DSP, поэтому
        // VU и спектр видят то, что реально слышно. При 1.0x обёртки нет и
        // поток остаётся bit-perfect.
        let source = convert::with_speed(Self::open_source(path)?, self.speed());
        let native_rate = source.sample_rate().max(1);
        let native_channels = source.channels().max(1) as u32;

        // Устройство должно быть свободно до открытия нового клиента:
        // WASAPI exclusive не примет второй клиент, даже если это мы сами.
        // Заодно shared-поток rodio закрывается, чтобы не мешать exclusive.
        self.detach_current_output();

        // DSP (тембр, лимитер, громкость, VU) работает на нативной частоте
        // файла. В exclusive сигнал уходит в устройство как есть, без
        // ресемплинга; в shared-ветке уже обработанный поток конвертируется
        // в частоту устройства нашим sinc-фильтром.
        let dsp = tone::DspSource::new(
            source,
            self.state.tone.clone(),
            self.state.spectrum.clone(),
            self.state.volume_bits.clone(),
            self.state.balance_bits.clone(),
            self.state.left_level_bits.clone(),
            self.state.right_level_bits.clone(),
            self.state.meter_l.clone(),
            self.state.meter_r.clone(),
        );
        let decoder_duration = dsp.total_duration().map(|d| d.as_secs_f64()).unwrap_or(0.0);

        let mut source = Some(Box::new(dsp) as Box<dyn Source<Item = f32> + Send>);
        let mut sink: Option<PlayerSink> = None;

        #[cfg(windows)]
        let output_mode = exclusive::mode();

        #[cfg(windows)]
        if output_mode.is_exclusive() {
            // Exclusive не должен конкурировать с нашим же shared-потоком:
            // закрываем его до открытия клиента. При откате `ensure_shared_output`
            // создаст поток заново.
            self.release_shared_output();
            match exclusive::Prepared::start(
                native_rate,
                native_channels,
                Arc::clone(&self.state.effect_mixer),
            ) {
                Ok(prepared) => {
                    let fed = source.take().expect("source is fed once");
                    match prepared.feed(fed) {
                        Ok(exclusive) => {
                            // Трек открывается на паузе — play() запустит рендер.
                            exclusive.pause();
                            sink = Some(PlayerSink::Exclusive(exclusive));
                        }
                        Err(returned) => {
                            log::warn!(
                                "WASAPI exclusive: render thread rejected the source; falling back to shared output"
                            );
                            source = Some(returned);
                        }
                    }
                }
                Err(error) => {
                    log::warn!(
                        "WASAPI exclusive unavailable ({error:#}); falling back to shared output"
                    );
                }
            }
        }

        // Новый Sink на каждый трек: после `stop()` старый Sink уже нельзя
        // использовать повторно, поэтому он просто выбрасывается.
        let sink = match sink {
            Some(sink) => sink,
            None => {
                let source = source.take().expect("source is unused by exclusive path");
                let handle = self.ensure_shared_output()?;
                // Частоту приводим к частоте устройства сами: линейный
                // ресемплер rodio заметно портит ВЧ (см. `convert`).
                let source = convert::adapt(source, self.state.output_rate);
                let sink = Sink::try_new(&handle).context("sink")?;
                sink.set_volume(1.0);
                sink.append(source);
                sink.pause();
                PlayerSink::Rodio(sink)
            }
        };

        *self.state.sink.lock().unwrap() = Some(sink);

        // Причина shared-вывода: только автоопределение программы записи
        // даёт право вернуться на exclusive, когда она закроется.
        #[cfg(windows)]
        self.state.shared_for_capture.store(
            matches!(output_mode, exclusive::OutputMode::SharedForCapture),
            Ordering::Relaxed,
        );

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
        self.state.end_reported.store(false, Ordering::Release);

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

        self.state.end_reported.store(false, Ordering::Release);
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
        // Пауза с фейд-аутом: мгновенный обрыв сигнала на ненулевом уровне
        // слышен как щелчок.
        self.with_fade_out(|| {
            if let Some(sink) = self.state.sink.lock().unwrap().as_ref() {
                sink.pause();
            }
        });
        let pos = self.compute_position();
        *self.state.position_secs.lock().unwrap() = pos;
        *self.state.play_start.lock().unwrap() = None;
        self.state.playing.store(false, Ordering::Relaxed);
        self.state.paused.store(true, Ordering::Relaxed);
        info!("Playback: paused");
    }

    /// Останавливает воспроизведение и сбрасывает позицию в начало.
    pub fn stop(&self) {
        let sink = self.with_fade_out(|| self.state.sink.lock().unwrap().take());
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

    /// Выполняет действие, предварительно уводя звук в тишину.
    ///
    /// Усиление в audio callback сглаживается (τ ≈ 3 мс), поэтому достаточно
    /// на [`FADE_OUT_MS`] выставить громкость в 0 — сигнал уходит в тишину
    /// без ступеньки, и пауза/остановка не щёлкают. После действия громкость
    /// возвращается; если пользователь успел подвинуть ручку, его значение
    /// не затирается (compare_exchange).
    fn with_fade_out<T>(&self, action: impl FnOnce() -> T) -> T {
        let saved = self.state.volume_bits.load(Ordering::Relaxed);
        // Уже закончившийся трек (или пустой sink) гасить не нужно.
        let (fading, latency_ms) = {
            let slot = self
                .state
                .sink
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            match slot.as_ref() {
                Some(sink) => (
                    saved != 0.0f32.to_bits() && !sink.empty(),
                    sink.latency_ms(),
                ),
                None => (false, 0),
            }
        };
        if fading {
            self.state
                .volume_bits
                .store(0.0f32.to_bits(), Ordering::Relaxed);
            // В exclusive буфер уже заполнен вперёд: ждём не меньше его
            // длительности, иначе Stop срежет ещё не затухший звук.
            let wait_ms = FADE_OUT_MS.max(latency_ms + 20);
            thread::sleep(Duration::from_millis(wait_ms));
        }
        let result = action();
        if fading {
            let _ = self.state.volume_bits.compare_exchange(
                0.0f32.to_bits(),
                saved,
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
        }
        result
    }

    /// Декодирует эффект (MP3 и др.) в interleaved `f32` и кэширует его.
    ///
    /// Эффекты короткие, поэтому держим их целиком в памяти: повторные
    /// щелчки не должны каждый раз трогать диск и декодер.
    fn effect_data(&self, path: &Path) -> Result<Arc<EffectData>> {
        if let Some(data) = self
            .state
            .effect_cache
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(path)
        {
            return Ok(Arc::clone(data));
        }

        let file = std::fs::File::open(path).with_context(|| format!("open effect {path:?}"))?;
        let decoder = Decoder::new(file).with_context(|| format!("decode effect {path:?}"))?;
        let channels = decoder.channels().max(1) as usize;
        let sample_rate = decoder.sample_rate().max(1);
        let samples: Vec<f32> = decoder.convert_samples::<f32>().collect();
        let data = Arc::new(EffectData {
            samples,
            channels,
            sample_rate,
        });
        self.state
            .effect_cache
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(path.to_path_buf(), Arc::clone(&data));
        Ok(data)
    }

    /// Проигрывает короткий эффект поверх текущего трека.
    ///
    /// `looped` используется для звука перемотки: он повторяется, пока его
    /// не снимут [`Self::clear_looped_effects`] или [`Self::clear_effects`].
    /// Новый зацикленный эффект заменяет предыдущий (переключение Prev/Next).
    pub fn play_effect(&self, path: &Path, looped: bool) {
        let data = match self.effect_data(path) {
            Ok(data) => data,
            Err(error) => {
                log::warn!("Failed to load effect {}: {error:#}", path.display());
                return;
            }
        };
        {
            let mut mixer = self
                .state
                .effect_mixer
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if looped {
                mixer.clear_looped();
            }
            mixer.push(Arc::clone(&data), looped);
        }
        log::info!(
            "Effect: {} ({} Hz, {} ch, looped={looped})",
            path.display(),
            data.sample_rate,
            data.channels,
        );

        // В exclusive эффекты идут через общий с треком рендер-цикл. Если
        // активного exclusive-выхода нет (или его поток уже завершился),
        // поднимаем отдельный shared-sink: он играет и при паузе основного
        // трека.
        let exclusive = self
            .state
            .sink
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .is_some_and(PlayerSink::renders_effects);
        if !exclusive {
            self.ensure_effect_output();
        }
    }

    /// Немедленно убирает все эффекты (например, при выключении питания).
    pub fn clear_effects(&self) {
        self.state
            .effect_mixer
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clear();
    }

    /// Убирает только зацикленные эффекты (перемотку), не трогая короткие
    /// щелчки, которые уже начали звучать.
    pub fn clear_looped_effects(&self) {
        self.state
            .effect_mixer
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clear_looped();
    }

    /// Лениво создаёт отдельный shared-sink для эффектов.
    ///
    /// Вызывается только когда нет работающего exclusive-выхода: иначе
    /// устройство занято эксклюзивно и второй поток открывать нельзя.
    fn ensure_effect_output(&self) {
        if self
            .state
            .effect_sink
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_some()
        {
            return;
        }

        // Устройство могло освободиться мгновение назад: exclusive-поток
        // отпускает `IAudioClient` и только потом гасит флаг жизни, а мы уже
        // здесь. Пара повторов с короткой паузой закрывает эту гонку — иначе
        // первый щелчок «Ноты» после сбоя exclusive пропадал бы.
        let mut handle = None;
        let mut last_error = String::new();
        for attempt in 0..EFFECT_OUTPUT_ATTEMPTS {
            match self.ensure_shared_output() {
                Ok(value) => {
                    handle = Some(value);
                    break;
                }
                Err(error) => {
                    last_error = format!("{error:#}");
                    if attempt + 1 < EFFECT_OUTPUT_ATTEMPTS {
                        thread::sleep(Duration::from_millis(EFFECT_OUTPUT_RETRY_MS));
                    }
                }
            }
        }
        let Some(handle) = handle else {
            log::warn!("Effects: shared output unavailable: {last_error}");
            return;
        };

        let rate = self.state.output_rate.unwrap_or(44_100);
        let sink = match Sink::try_new(&handle) {
            Ok(sink) => sink,
            Err(error) => {
                log::warn!("Effects: failed to create sink: {error}");
                return;
            }
        };
        sink.set_volume(1.0);
        sink.append(EffectsSource::new(
            Arc::clone(&self.state.effect_mixer),
            rate,
        ));
        sink.play();
        let mut slot = self
            .state
            .effect_sink
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if slot.is_none() {
            *slot = Some(sink);
        }
    }

    /// Полностью выгружает текущий трек.
    ///
    /// Используется, когда трек удалён из плейлиста: после этого
    /// `has_track()`/`current_path()` уже не возвращают удалённый файл, и UI
    /// не восстанавливает его название в бегущей строке.
    pub fn unload(&self) {
        self.stop();
        *self.state.current_path.lock().unwrap() = None;
        *self.state.current_info.lock().unwrap() = None;
        *self.state.duration_secs.lock().unwrap() = 0.0;
        self.state.open_failed.store(false, Ordering::Relaxed);
        info!("Playback: track unloaded");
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
        if !self.state.playing.load(Ordering::Relaxed)
            || self.state.opening.load(Ordering::Acquire)
            || self.state.end_reported.load(Ordering::Acquire)
        {
            return false;
        }
        let Ok(sink) = self.state.sink.try_lock() else {
            // Аудиопоток сейчас удерживает лок (открывает новый трек).
            // Не блокируем UI — считаем, что трек не закончился.
            return false;
        };
        // `None` при `playing = true` означает, что трек сейчас меняется:
        // старый sink уже снят, новый ещё не поставлен. Это не конец трека.
        let empty = sink.as_ref().map(|sink| sink.empty()).unwrap_or(false);
        // Конец сообщаем один раз: повторные кадры не должны слать Stop,
        // пока аудиопоток останавливает устройство.
        empty && !self.state.end_reported.swap(true, Ordering::AcqRel)
    }

    /// Проверяет окончание трека и обновляет состояние (playing/paused/loaded).
    /// Должен вызываться периодически из аудиопотока.
    pub fn check_finished(&self) {
        if !self.state.playing.load(Ordering::Relaxed) || self.state.opening.load(Ordering::Acquire)
        {
            return;
        }
        let empty = {
            let sink_lock = self.state.sink.lock();
            match sink_lock {
                Ok(sink) => sink.as_ref().map(|sink| sink.empty()).unwrap_or(false),
                Err(p) => p
                    .into_inner()
                    .as_ref()
                    .map(|sink| sink.empty())
                    .unwrap_or(false),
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

    /// Устанавливает уровни каналов (0.0..1.0): левый и правый.
    ///
    /// Это ручки «СПРОИЗВЕДЕНИЕ» магнитофона «Нота-202»: они ослабляют каналы
    /// поверх общей громкости и баланса, поэтому 1.0 — полный уровень.
    pub fn set_channel_levels(&self, left: f64, right: f64) {
        let left = left.clamp(0.0, 1.0) as f32;
        let right = right.clamp(0.0, 1.0) as f32;
        self.state
            .left_level_bits
            .store(left.to_bits(), Ordering::Relaxed);
        self.state
            .right_level_bits
            .store(right.to_bits(), Ordering::Relaxed);
    }

    /// Возвращает уровни каналов (левый, правый).
    pub fn channel_levels(&self) -> (f64, f64) {
        (
            f32::from_bits(self.state.left_level_bits.load(Ordering::Relaxed)) as f64,
            f32::from_bits(self.state.right_level_bits.load(Ordering::Relaxed)) as f64,
        )
    }

    /// Устанавливает темп протяжки: 1.0 — как в записи, 0.5 — лента
    /// 9,53 см/с (вдвое медленнее и на октаву ниже).
    ///
    /// Темп входит в сам поток сэмплов, поэтому трек переоткрывается с
    /// сохранением позиции — короткая пауза, как при переключении скорости на
    /// настоящем магнитофоне. Позиция в секундах записи при этом не скачет:
    /// [`compute_position`](Self::compute_position) считает её по темпу ленты.
    pub fn set_speed(&self, speed: f32) {
        if !speed.is_finite() {
            return;
        }
        let speed = speed.clamp(convert::MIN_SPEED, convert::MAX_SPEED);
        let previous = self.speed();
        if (previous - speed).abs() < 1e-4 {
            return;
        }
        // Позицию фиксируем по старому темпу — уже после смены она считалась
        // бы с новым коэффициентом и прыгнула бы вперёд/назад.
        let position = self.compute_position();
        self.state
            .speed_bits
            .store(speed.to_bits(), Ordering::Relaxed);
        *self.state.position_secs.lock().unwrap() = position;
        if self.state.playing.load(Ordering::Relaxed) && !self.state.paused.load(Ordering::Relaxed)
        {
            *self.state.play_start.lock().unwrap() = Some(Instant::now());
            *self.state.position_at_play_start.lock().unwrap() = position;
        }
        if !self.state.loaded.load(Ordering::Relaxed) {
            return;
        }
        if self.reopen_keeping_position() {
            info!("Playback speed: {previous:.2}x -> {speed:.2}x, reopened at {position:.2}s");
        }
    }

    /// Текущий темп протяжки (1.0 — обычная скорость).
    pub fn speed(&self) -> f32 {
        f32::from_bits(self.state.speed_bits.load(Ordering::Relaxed))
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
            // Лента на 9,53 см/с проходит вдвое меньше секунд записи за то же
            // реальное время, поэтому темп масштабирует и позицию.
            let travelled = elapsed * self.speed() as f64;
            return (start_pos + travelled).clamp(0.0, dur.max(0.0));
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
        // Перемотка «Ноты» двигает позицию десятки раз в секунду — на уровне
        // `info` такой лог забивал бы файл, поэтому только `debug`.
        log::debug!("Seek: {:.2}s", target);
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

    /// Лениво открывает shared-поток rodio и возвращает его дескриптор.
    ///
    /// Вызывается только при откате с exclusive-пути. Поток живёт до
    /// следующей попытки exclusive или до завершения работы плеера.
    fn ensure_shared_output(&self) -> Result<OutputStreamHandle> {
        if let Some(handle) = self
            .state
            .stream_handle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            return Ok(handle.clone());
        }

        let mut stream_slot = self
            .state
            .output_stream
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut handle_slot = self
            .state
            .stream_handle
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if handle_slot.is_none() {
            let (stream, handle) = OutputStream::try_default().context("output stream")?;
            *stream_slot = Some(stream);
            *handle_slot = Some(handle);
        }
        handle_slot.clone().context("output stream handle")
    }

    /// Закрывает shared-поток rodio, не трогая текущий sink.
    fn release_shared_output(&self) {
        // Сначала эффект-sink: он держит handle и не должен пережить поток.
        *self
            .state
            .effect_sink
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        *self
            .state
            .output_stream
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        *self
            .state
            .stream_handle
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Убирает текущий выход (с фейд-аутом).
    ///
    /// Exclusive-клиент отпускается вместе с потоком sink'а, иначе новый
    /// `IAudioClient` получил бы `AUDCLNT_E_DEVICE_IN_USE` от самих себя.
    /// Shared-поток rodio здесь не закрывается: если exclusive не подойдёт,
    /// он будет переиспользован без переоткрытия устройства.
    fn detach_current_output(&self) {
        let old = self.with_fade_out(|| self.state.sink.lock().unwrap().take());
        if let Some(sink) = old {
            sink.stop();
        }
    }

    /// Пересматривает режим вывода при появлении/закрытии программы записи.
    ///
    /// Вызывается из аудиопотока по таймауту цикла команд (раз в ~80 мс) —
    /// ровно там же, где проверяется конец трека. Проверка дешёвая: список
    /// процессов кэшируется в [`capture`] на пару секунд.
    ///
    /// Сценарии:
    /// * запустился OBS → exclusive-клиент монопольно владеет устройством, и
    ///   loopback-захват OBS писал бы тишину; трек переоткрывается в shared;
    /// * OBS закрылся → если shared был выбран именно из-за него, трек
    ///   возвращается на exclusive с прежней позиции;
    /// * `WINPLAYER_OUTPUT=shared` → режим не меняется никогда.
    pub fn sync_output_mode(&self) {
        #[cfg(windows)]
        self.sync_output_mode_windows();
    }

    #[cfg(windows)]
    fn sync_output_mode_windows(&self) {
        if self.state.opening.load(Ordering::Relaxed) || !self.state.loaded.load(Ordering::Relaxed)
        {
            return;
        }

        let mode = exclusive::mode();
        let (exclusive_active, shared_active) = match self
            .state
            .sink
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
        {
            Some(PlayerSink::Exclusive(_)) => (true, false),
            Some(PlayerSink::Rodio(_)) => (false, true),
            None => (false, false),
        };

        let switch = match mode {
            exclusive::OutputMode::SharedForCapture => exclusive_active,
            exclusive::OutputMode::Exclusive => {
                shared_active && self.state.shared_for_capture.load(Ordering::Relaxed)
            }
            exclusive::OutputMode::SharedRequested => false,
        };
        if !switch {
            return;
        }

        let position = self.position_secs();
        if self.reopen_keeping_position() {
            let (from, to) = if exclusive_active {
                ("exclusive", "shared")
            } else {
                ("shared", "exclusive")
            };
            info!("Output mode: {from} -> {to}, reopened at {position:.2}s");
        }
    }

    /// Переоткрывает текущий трек в другом режиме вывода, сохраняя позицию.
    ///
    /// Устройство освобождается (`detach_current_output`), декодер и DSP
    /// создаются заново, после чего восстанавливаются позиция и состояние
    /// воспроизведения. Слышно как короткая пауза (десятки миллисекунд).
    ///
    /// Возвращает `true`, если трек переоткрыт успешно. При ошибке плеер
    /// остаётся в состоянии «файл не открыт»: повторять попытку на каждом
    /// тике цикла бессмысленно, а следующий `play()` переоткроет файл сам.
    fn reopen_keeping_position(&self) -> bool {
        let Some(path) = self
            .state
            .current_path
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
        else {
            return false;
        };

        let position = self.position_secs();
        let was_playing = self.state.playing.load(Ordering::Relaxed)
            && !self.state.paused.load(Ordering::Relaxed);

        if let Err(error) = self.open(&path) {
            log::error!(
                "Output mode switch: cannot reopen {}: {error:#}",
                path.display()
            );
            self.mark_open_failed(&path);
            return false;
        }

        if position > 0.0 {
            self.seek_secs(position);
        }
        if was_playing {
            self.play();
        }
        true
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
            .effect_sink
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        self.release_shared_output();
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
    /// Полностью выгрузить текущий трек.
    Unload,
    /// Перезапустить текущий трек с начала.
    Restart,
    /// Перемотать на `secs` секунд.
    SeekSecs(f64),
    /// Проиграть короткий эффект (Nota). `looped` — перемотка.
    Effect { path: PathBuf, looped: bool },
    /// Убрать все эффекты.
    ClearEffects,
    /// Убрать только зацикленные эффекты (перемотку).
    ClearLoopedEffects,
    /// Установить громкость (0.0..1.0).
    SetVolume(f32),
    /// Установить темп протяжки (1.0 — обычная скорость, 0.5 — 9,53 см/с).
    SetSpeed(f32),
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
                        // Запуск/закрытие OBS посреди трека: exclusive-вывод
                        // переключается на shared и обратно (см. метод).
                        player.sync_output_mode();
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
    /// Текущие уровни каналов (левый, правый).
    pub fn channel_levels(&self) -> (f64, f64) {
        self.reader.channel_levels()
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
    /// Полностью выгрузить текущий трек (удалён из плейлиста).
    pub fn unload(&self) {
        self.send(AudioCmd::Unload);
    }
    /// Перезапустить трек.
    pub fn restart(&self) {
        self.send(AudioCmd::Restart);
    }
    /// Перемотка (асинхронно).
    pub fn seek_secs(&self, secs: f64) {
        self.send(AudioCmd::SeekSecs(secs));
    }
    /// Проиграть короткий эффект поверх трека.
    pub fn play_effect(&self, path: &Path, looped: bool) {
        self.send(AudioCmd::Effect {
            path: path.to_path_buf(),
            looped,
        });
    }
    /// Убрать все эффекты.
    pub fn clear_effects(&self) {
        self.send(AudioCmd::ClearEffects);
    }
    /// Убрать только зацикленные эффекты (перемотку).
    pub fn clear_looped_effects(&self) {
        self.send(AudioCmd::ClearLoopedEffects);
    }
    /// Установить громкость (0.0..1.0).
    pub fn set_volume(&self, volume: f64) {
        let volume = volume.clamp(0.0, 1.0) as f32;
        self.reader
            .state
            .volume_bits
            .store(volume.to_bits(), Ordering::Relaxed);
    }
    /// Установить баланс (-1.0..=1.0).
    pub fn set_balance(&self, balance: f64) {
        let balance = balance.clamp(-1.0, 1.0) as f32;
        self.reader
            .state
            .balance_bits
            .store(balance.to_bits(), Ordering::Relaxed);
    }
    /// Установить уровни каналов (0.0..=1.0): левый и правый.
    pub fn set_channel_levels(&self, left: f64, right: f64) {
        self.reader.set_channel_levels(left, right);
    }
    /// Установить темп протяжки (1.0 — обычная скорость, 0.5 — 9,53 см/с).
    ///
    /// Команда идёт в аудиопоток: смена темпа переоткрывает трек с
    /// сохранением позиции.
    pub fn set_speed(&self, speed: f32) {
        self.send(AudioCmd::SetSpeed(speed));
    }
    /// Текущий темп протяжки.
    pub fn speed(&self) -> f32 {
        self.reader.speed()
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
        AudioCmd::Unload => player.unload(),
        AudioCmd::Restart => player.restart(),
        AudioCmd::SeekSecs(secs) => player.seek_secs(secs),
        AudioCmd::Effect { path, looped } => player.play_effect(&path, looped),
        AudioCmd::ClearEffects => player.clear_effects(),
        AudioCmd::ClearLoopedEffects => player.clear_looped_effects(),
        AudioCmd::SetVolume(v) => player.set_volume(v as f64),
        AudioCmd::SetSpeed(s) => player.set_speed(s),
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
