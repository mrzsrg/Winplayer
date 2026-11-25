//! WASAPI exclusive output — прямой вывод в драйвер без микшера Windows.
//!
//! В shared-режиме Windows всегда микширует звук в свой формат (обычно
//! 48 кГц / float) и ресемплирует всё, что не совпадает. Здесь мы открываем
//! устройство в `AUDCLNT_SHAREMODE_EXCLUSIVE` ровно с частотой и числом
//! каналов файла: микшер Windows в тракт не попадает, ресемплинга нет.
//!
//! Если устройство не принимает формат файла (или занято другим приложением),
//! [`Prepared::start`] возвращает ошибку, и вызывающая сторона откатывается
//! на обычный shared-путь rodio с sinc-ресемплером.
//!
//! Особенности реализации:
//! * `IAudioClient`/`IAudioRenderClient` — `!Send`, поэтому устройство
//!   открывается и весь рендер живёт в отдельном потоке `wp-audio-wasapi`;
//!   обмен с ним идёт через атомики и один `mpsc`-канал.
//! * Тайминг — polling (`GetCurrentPadding`), а не event-driven: так больше
//!   совместимых драйверов и нет stutter на USB-аудио.
//! * Буфер ~50 мс; длительность округляется так, чтобы размер в байтах был
//!   кратен 128 (требование части драйверов Intel HDA).
//! * Поток сообщает о своей жизни флагом `Shared::alive`. Если WASAPI падает
//!   (например, `AUDCLNT_E_BUFFER_TOO_LARGE` на `GetBuffer`), `ExclusiveSink`
//!   перестаёт считаться рабочим: плеер видит конец трека и отправляет
//!   эффекты «Ноты» в shared-выход, а не в мёртвый рендер-цикл.
//! * Формат перебирается по убыванию разрядности: F32 → I32 → I24 → I16.
//!   Для моно дополнительно пробуется стерео с дублированием канала.

#![cfg(windows)]

use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use log::{debug, info, warn};
use rodio::Source;
use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_EXCLUSIVE, IAudioClient, IAudioRenderClient, IMMDeviceEnumerator,
    MMDeviceEnumerator, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0, eMultimedia,
    eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::core::GUID;

use crate::effects::EffectMixer;

/// `WAVE_FORMAT_EXTENSIBLE` из mmreg.h.
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
/// `KSDATAFORMAT_SUBTYPE_PCM`.
const SUBTYPE_PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
/// `KSDATAFORMAT_SUBTYPE_IEEE_FLOAT`.
const SUBTYPE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

/// `AUDCLNT_E_BUFFER_TOO_LARGE`: драйвер не готов отдать запрошенный кусок
/// буфера за один `GetBuffer`.
///
/// Для цикла рендера это не сбой устройства, а повод попросить кусок поменьше:
/// запрос уменьшается вдвое, а потолок запроса восстанавливается после серии
/// удачных записей.
const AUDCLNT_E_BUFFER_TOO_LARGE: i32 = 0x8889_0006u32 as i32;

/// Запрошенная длительность буфера, мс.
const BUFFER_MS: u32 = 50;
/// Больше 8 каналов в exclusive не пробуем — такие файлы редкость.
const MAX_CHANNELS: u16 = 8;
/// Сколько ждать, пока буфер доиграет после конца трека.
const DRAIN_GRACE_MS: u64 = BUFFER_MS as u64 + 250;
/// Сколько раз пробовать перезапустить поток, если `GetBuffer` падает, а размер
/// буфера не изменился. Три попытки покрывают дрожание драйвера при смене
/// устройства, но не подвешивают рендер, если поток сломан по-настоящему. Тем
/// же пределом ограничено число перечитываний размера буфера: драйвер, который
/// сообщает новый размер на каждый запрос, не должен крутить цикл вечно. Бюджет
/// перечитываний восстанавливается после удачной записи в буфер, так что предел
/// ограничивает только серии неудач подряд.
const BUFFER_RETRIES: u32 = 3;
/// Сколько удачных записей подряд нужно, чтобы снова удвоить потолок одного
/// запроса к `GetBuffer` после `AUDCLNT_E_BUFFER_TOO_LARGE`.
const WRITE_CAP_GROWTH_STEPS: u32 = 32;

/// Период диагностической строки о реально отрендеренных кадрах и пике сигнала.
///
/// Без неё «поток не качает данные» и «поток качает тишину» неотличимы в логе:
/// оба сценария не пишут ничего, а снаружи выглядят одинаково — «секунды идут,
/// а музыки нет».
const LEVEL_LOG_INTERVAL: Duration = Duration::from_secs(2);

/// Насколько звук может убежать вперёд реального времени до того, как поток
/// притормозит.
///
/// Устройство тянет буфер в своём темпе, и писать быстрее него бессмысленно.
/// Пока `GetCurrentPadding` исправно возвращает заполненность, лишнего не
/// напишешь — свободного места просто нет. Но сразу после `Start` устройство
/// не всегда начинает выборку: `GetCurrentPadding` какое-то время отдаёт 0, и
/// тогда цикл успевает отдать десятки секунд звука за долю секунды. Кадры
/// уходят в никуда, источник убегает вперёд, а когда устройство всё-таки
/// стартует, звук «проматывается» рывком. Часы — единственный независимый от
/// драйвера ограничитель, поэтому темп рендера сверяется с ними.
const MAX_RENDER_LEAD_SECS: f64 = 0.25;

/// Сколько цикл терпит полностью заполненный буфер, прежде чем признать, что
/// устройство не выбирает данные, и перезапустить клиент.
///
/// Исправное устройство выбирает кадры непрерывно: заполненный до предела
/// буфер живёт единицы миллисекунд (цикл ровно 2 мс ждёт перед повторным
/// `GetCurrentPadding`). Сотня с небольшим миллисекунд оставляет запас
/// планировщику и медленным драйверам, но не даёт тишине растянуться.
const STALL_RESTART_MS: u64 = 120;

/// Не перезапускать поток чаще этого. Перезапуск сам по себе разгоняет движок
/// эндпоинта, и на виртуальных устройствах (SteelSeries Sonar и подобные) звук
/// может появиться уже после возврата из `Start`; частые рестарты не дали бы
/// ему проснуться вообще.
const STALL_RESTART_BACKOFF_MS: u64 = 500;

/// Почему выбран текущий режим вывода.
///
/// Разделение нужно, чтобы плеер мог сам вернуться на exclusive-вывод, когда
/// программа записи закроется, — но только если shared был выбран именно
/// из-за неё, а не по явной настройке.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputMode {
    /// Exclusive-вывод — основной режим с максимальной прозрачностью.
    Exclusive,
    /// Shared-вывод включён явно: `WINPLAYER_OUTPUT=shared`
    /// (старый алиас `WINPLAYER_EXCLUSIVE=0`). Exclusive-клиент не
    /// открывается никогда, поэтому конфликта за устройство нет.
    SharedRequested,
    /// Shared-вывод включён автоматически: в системе работает программа
    /// записи (OBS и т.п.), которой нужен loopback из микшера Windows.
    SharedForCapture,
}

impl OutputMode {
    /// Открывается ли сейчас exclusive-клиент.
    pub fn is_exclusive(self) -> bool {
        matches!(self, OutputMode::Exclusive)
    }
}

/// Текущий режим вывода с учётом настроек и запущенных программ записи.
///
/// Порядок проверок:
/// 1. Переменные окружения — явная настройка важнее автоопределения.
/// 2. Запущенная программа записи (см. [`crate::capture::recording_app`]) —
///    её loopback-захват работает только при shared-выводе.
/// 3. Иначе — exclusive.
///
/// Функция вызывается из аудиопотока, поэтому список процессов кэшируется
/// на пару секунд: переключение происходит с той же задержкой.
pub fn mode() -> OutputMode {
    if let Some(exclusive) = env_override() {
        return if exclusive {
            OutputMode::Exclusive
        } else {
            OutputMode::SharedRequested
        };
    }
    if crate::capture::recording_app().is_some() {
        OutputMode::SharedForCapture
    } else {
        OutputMode::Exclusive
    }
}

/// Явная настройка режима из переменных окружения.
///
/// `None` — переменные не заданы, режим выбирается автоматически.
fn env_override() -> Option<bool> {
    if let Ok(value) = std::env::var("WINPLAYER_OUTPUT") {
        return Some(!matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "shared" | "0" | "false" | "no" | "off"
        ));
    }
    match std::env::var("WINPLAYER_EXCLUSIVE") {
        Ok(value) => Some(!matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        )),
        Err(_) => None,
    }
}

/// TPDF-дизер для 16-битного вывода.
///
/// Усечение f32 до целого даёт ошибку, коррелированную с сигналом, — на слух
/// это гармонические искажения. TPDF (разность двух равномерных величин)
/// превращает её в белый шум с уровнем около −93 дБFS и убирает корреляцию.
/// Для 24/32 бит дизер не нужен: его уровень ниже шума любого ЦАП, там
/// достаточно математического округления.
struct Dither {
    state: u32,
}

impl Dither {
    fn new() -> Self {
        Self { state: 0x9E37_79B9 }
    }

    /// Одно значение TPDF в диапазоне (−1, 1) младшего разряда 16-бит.
    #[inline]
    fn next(&mut self) -> f32 {
        let a = self.uniform();
        let b = self.uniform();
        a - b
    }

    /// xorshift32, равномерное значение в `[0, 1)`.
    #[inline]
    fn uniform(&mut self) -> f32 {
        self.state ^= self.state << 13;
        self.state ^= self.state >> 17;
        self.state ^= self.state << 5;
        (self.state >> 8) as f32 * (1.0 / 16_777_216.0)
    }
}

/// Общее состояние рендер-потока и [`ExclusiveSink`].
struct Shared {
    paused: AtomicBool,
    stop: AtomicBool,
    ended: AtomicBool,
    /// Рендер-поток жив и обслуживает запросы.
    ///
    /// Поднимается до открытия устройства и гаснет при любом выходе из цикла,
    /// в том числе после сбоя WASAPI (`GetBuffer`/`Start`). Мёртвый поток
    /// ничего не выводит, хотя sink остаётся у плеера: по этому флагу плеер
    /// понимает, что трек кончился, и что эффектам снова нужен обычный
    /// shared-выход. Без флага щелчки «Ноты» уходили в никуда — sink выглядел
    /// активным exclusive-выходом, который на самом деле уже не рендерил.
    alive: AtomicBool,
    /// 0 — нет запроса, иначе `миллисекунды + 1`.
    seek_ms: AtomicU64,
    /// Короткие эффекты «Ноты»: подмешиваются в каждый выходной кадр,
    /// поэтому звучат и на паузе основного трека.
    effects: Arc<Mutex<EffectMixer>>,
}

/// Сообщение рендер-потоку.
enum Msg {
    Source(Box<dyn Source<Item = f32> + Send>),
    Stop,
}

/// Формат сэмплов, который согласилось принять устройство.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SampleFormat {
    F32,
    I24,
    I16,
    I32,
}

impl SampleFormat {
    fn bytes(self) -> usize {
        match self {
            Self::F32 | Self::I32 => 4,
            Self::I24 => 3,
            Self::I16 => 2,
        }
    }

    fn bits(self) -> u16 {
        self.bytes() as u16 * 8
    }

    fn subformat(self) -> GUID {
        match self {
            Self::F32 => SUBTYPE_FLOAT,
            _ => SUBTYPE_PCM,
        }
    }

    /// Записывает один сэмпл в буфер WASAPI.
    ///
    /// 16-битный выход дитерится TPDF перед округлением; 24/32-битный только
    /// округляется. Голое `as i16`/`as i32` усекало к нулю, а ошибка усечения
    /// коррелирована с сигналом — это гармонические искажения, а не шум.
    ///
    /// # Safety
    /// `base` должен указывать на буфер минимум на `(index + 1) * bytes()`
    /// байт, выровненный как угодно (`write_unaligned`).
    unsafe fn write(self, base: *mut u8, index: usize, sample: f32, dither: &mut Dither) {
        let sample = if sample.is_finite() {
            sample.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        match self {
            Self::F32 => unsafe {
                ptr::write_unaligned(base.add(index * 4).cast::<f32>(), sample);
            },
            Self::I16 => unsafe {
                let value = (sample * 32_768.0 + dither.next())
                    .round()
                    .clamp(-32_768.0, 32_767.0) as i16;
                ptr::write_unaligned(base.add(index * 2).cast::<i16>(), value);
            },
            Self::I24 => unsafe {
                let value = (sample * 8_388_608.0)
                    .round()
                    .clamp(-8_388_608.0, 8_388_607.0) as i32;
                let bytes = value.to_le_bytes();
                ptr::copy_nonoverlapping(bytes.as_ptr(), base.add(index * 3), 3);
            },
            Self::I32 => unsafe {
                let value = (sample * 2_147_483_648.0)
                    .round()
                    .clamp(-2_147_483_648.0, 2_147_483_647.0) as i32;
                ptr::write_unaligned(base.add(index * 4).cast::<i32>(), value);
            },
        }
    }

    /// Записывает цифровую тишину — без дизера.
    ///
    /// Дизерить паддинг буфера смысла нет: это добавило бы шумовую полку
    /// −93 дБFS в паузы, ничего не улучшив.
    ///
    /// # Safety
    /// Как у [`Self::write`].
    unsafe fn write_silent(self, base: *mut u8, index: usize) {
        let bytes = self.bytes();
        unsafe { ptr::write_bytes(base.add(index * bytes), 0, bytes) };
    }
}

/// Параметры успешно открытого устройства.
#[derive(Clone, Copy, Debug)]
struct Opened {
    rate: u32,
    channels: u16,
    format: SampleFormat,
    buffer_frames: u32,
}

/// Устройство открыто, но источник ещё не передан.
///
/// `start` доводит до готовности `IAudioClient` (это происходит в рендер-потоке:
/// интерфейсы `!Send`) и возвращает ошибку, если ни один формат не подошёл.
/// После `feed` структура превращается в [`ExclusiveSink`].
pub struct Prepared {
    tx: Sender<Msg>,
    handle: Option<JoinHandle<()>>,
    shared: Arc<Shared>,
    latency_ms: u64,
}

impl Prepared {
    /// Открывает устройство вывода в exclusive-режиме под формат источника.
    ///
    /// `channels` — каналы файла; для моно допускается стерео с дублированием.
    /// `effects` — общий микшер коротких звуков, который рендер-поток
    /// подмешивает в выход, в том числе на паузе.
    pub fn start(rate: u32, channels: u32, effects: Arc<Mutex<EffectMixer>>) -> Result<Self> {
        if rate == 0 {
            return Err(anyhow!("invalid sample rate"));
        }
        if channels == 0 || channels > MAX_CHANNELS as u32 {
            return Err(anyhow!("unsupported channel count {channels}"));
        }

        let shared = Arc::new(Shared {
            paused: AtomicBool::new(true),
            stop: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            alive: AtomicBool::new(false),
            seek_ms: AtomicU64::new(0),
            effects,
        });
        let (tx, rx) = mpsc::channel::<Msg>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<Opened, String>>();

        let thread_shared = Arc::clone(&shared);
        let handle = thread::Builder::new()
            .name("wp-audio-wasapi".into())
            .spawn(move || wasapi_thread(rate, channels as u16, thread_shared, rx, ready_tx))
            .context("spawn WASAPI thread")?;

        match ready_rx.recv() {
            Ok(Ok(opened)) => Ok(Self {
                tx,
                handle: Some(handle),
                shared,
                latency_ms: opened.buffer_frames as u64 * 1000 / opened.rate.max(1) as u64,
            }),
            Ok(Err(error)) => {
                let _ = handle.join();
                Err(anyhow!(error))
            }
            Err(_) => {
                let _ = handle.join();
                Err(anyhow!("WASAPI thread stopped during initialization"))
            }
        }
    }

    /// Передаёт декодированный источник рендер-потоку.
    ///
    /// При ошибке источник возвращается вызывающей стороне — его можно
    /// отдать в shared-путь, не открывая файл заново.
    #[allow(clippy::type_complexity)]
    pub fn feed(
        mut self,
        source: Box<dyn Source<Item = f32> + Send>,
    ) -> std::result::Result<ExclusiveSink, Box<dyn Source<Item = f32> + Send>> {
        match self.tx.send(Msg::Source(source)) {
            Ok(()) => {
                let handle = self.handle.take();
                Ok(ExclusiveSink {
                    handle: Mutex::new(handle),
                    shared: Arc::clone(&self.shared),
                    latency_ms: self.latency_ms,
                })
            }
            Err(mpsc::SendError(Msg::Source(source))) => {
                if let Some(handle) = self.handle.take() {
                    let _ = handle.join();
                }
                Err(source)
            }
            Err(_) => unreachable!("only Msg::Source is sent here"),
        }
    }
}

impl Drop for Prepared {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = self.tx.send(Msg::Stop);
            let _ = handle.join();
        }
    }
}

/// Управление потоком exclusive-вывода.
///
/// Повторяет подмножество API `rodio::Sink`, которое использует плеер.
pub struct ExclusiveSink {
    handle: Mutex<Option<JoinHandle<()>>>,
    shared: Arc<Shared>,
    latency_ms: u64,
}

impl ExclusiveSink {
    /// Длительность выходного буфера в миллисекундах.
    pub fn latency_ms(&self) -> u64 {
        self.latency_ms
    }
    /// Начать/продолжить воспроизведение.
    pub fn play(&self) {
        self.shared.paused.store(false, Ordering::Release);
    }

    /// Пауза: рендер-поток останавливает устройство, не теряя позицию.
    pub fn pause(&self) {
        self.shared.paused.store(true, Ordering::Release);
    }

    /// Остановить поток и дождаться освобождения устройства.
    pub fn stop(&self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(handle) = self.handle.lock().unwrap().take() {
            let _ = handle.join();
        }
    }

    /// Жив ли рендер-поток: у exclusive-выхода это единственный путь звука.
    ///
    /// `false` означает, что поток завершился (сбой WASAPI, ошибка открытия)
    /// и больше ничего не выводит — ни трек, ни эффекты.
    pub fn is_alive(&self) -> bool {
        self.shared.alive.load(Ordering::Acquire)
    }

    /// Трек закончился (источник исчерпан) или рендер-поток уже завершился.
    pub fn empty(&self) -> bool {
        self.shared.ended.load(Ordering::Acquire) || !self.is_alive()
    }

    /// Перемотка. Реальное позиционирование делает рендер-поток.
    pub fn try_seek(&self, pos: Duration) -> std::result::Result<(), String> {
        let millis = pos.as_millis().min(u64::MAX as u128 - 1) as u64;
        self.shared.seek_ms.store(millis + 1, Ordering::Release);
        Ok(())
    }
}

impl Drop for ExclusiveSink {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Держит [`Shared::alive`] поднятым, пока жив рендер-поток.
///
/// Гасит флаг при любом выходе из потока, включая панику: без этого «умерший»
/// exclusive-выход выглядел бы рабочим и забирал бы на себя эффекты.
struct AliveGuard(Arc<Shared>);

impl AliveGuard {
    fn new(shared: Arc<Shared>) -> Self {
        shared.alive.store(true, Ordering::Release);
        Self(shared)
    }
}

impl Drop for AliveGuard {
    fn drop(&mut self) {
        self.0.alive.store(false, Ordering::Release);
    }
}

/// Тело рендер-потока: COM, открытие устройства, ожидание источника, рендер.
fn wasapi_thread(
    rate: u32,
    source_channels: u16,
    shared: Arc<Shared>,
    rx: Receiver<Msg>,
    ready: Sender<Result<Opened, String>>,
) {
    let com = ComGuard::new();

    // Флаг жизни поднимается до открытия устройства: `Prepared::start` ждёт
    // ответа из этого потока, поэтому к моменту появления `ExclusiveSink`
    // `alive` уже `true` и `empty()` не примет новый sink за завершённый.
    // Объявлен раньше `client`/`render`, значит гаснет уже после того, как
    // интерфейсы отпущены: shared-выводу для эффектов не приходится ждать
    // освобождения устройства (`AUDCLNT_E_DEVICE_IN_USE`).
    let _alive = AliveGuard::new(Arc::clone(&shared));

    let opened = open_device(rate, source_channels);
    let (client, render, info) = match opened {
        Ok(value) => value,
        Err(error) => {
            let _ = ready.send(Err(format!("{error:#}")));
            return;
        }
    };
    if ready.send(Ok(info)).is_err() {
        return;
    }

    let source = match rx.recv() {
        Ok(Msg::Source(source)) => source,
        _ => return,
    };

    info!(
        "WASAPI exclusive: {} Hz, {} ch, {}-bit, buffer {} frames ({:.1} ms)",
        info.rate,
        info.channels,
        info.format.bits(),
        info.buffer_frames,
        info.buffer_frames as f64 * 1000.0 / info.rate as f64,
    );

    render_loop(&client, &render, &info, &shared, source);

    drop(com);
}

/// Инициализирует COM (MTA) на текущем потоке и снимает инициализацию в Drop.
struct ComGuard {
    initialized: bool,
}

impl ComGuard {
    fn new() -> Self {
        // S_FALSE (уже инициализирован в MTA) — тоже успех. RPC_E_CHANGED_MODE
        // означает чужой апартамент: тогда CoUninitialize вызывать нельзя.
        let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
        Self { initialized }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.initialized {
            unsafe { CoUninitialize() };
        }
    }
}

/// Порядок перебора форматов: от лучшего к худшему.
///
/// Устройство получает лучший формат, который реально принимает. Раньше I16
/// шёл раньше I32, и драйвер, берущий оба, открывался в 16 битах.
const FORMAT_PRIORITY: [SampleFormat; 4] = [
    SampleFormat::F32,
    SampleFormat::I32,
    SampleFormat::I24,
    SampleFormat::I16,
];

/// Перебирает форматы и каналы, пока устройство не согласится открыться.
fn open_device(
    rate: u32,
    source_channels: u16,
) -> Result<(IAudioClient, IAudioRenderClient, Opened)> {
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
            .context("create MMDeviceEnumerator")?;
    // Для медиаплеера нужна роль eMultimedia, а не eConsole: если у системы
    // разные «устройства по умолчанию» для системы и мультимедиа, это разные
    // выходы.
    let device = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia) }
        .context("default render endpoint")?;

    let mut errors = Vec::new();

    for channels in candidate_channels(source_channels) {
        for format in FORMAT_PRIORITY {
            // После неудачного Initialize клиент непригоден — берём новый.
            let client: IAudioClient = match unsafe { device.Activate(CLSCTX_ALL, None) } {
                Ok(client) => client,
                Err(error) => return Err(anyhow!("activate IAudioClient: {error}")),
            };

            let wfx = format_buffer(format, rate, channels);
            let hns = buffer_duration(rate, format, channels);
            // `WAVEFORMATEXTENSIBLE::Format` лежит по смещению 0; берём
            // указатель от всей структуры, чтобы не создавать ссылку на
            // поле packed-структуры.
            let fmt_ptr = (&wfx as *const WAVEFORMATEXTENSIBLE).cast::<WAVEFORMATEX>();

            if let Err(error) =
                unsafe { client.Initialize(AUDCLNT_SHAREMODE_EXCLUSIVE, 0, hns, 0, fmt_ptr, None) }
            {
                errors.push(format!("{format:?}/{channels}ch: {error}"));
                continue;
            }

            let buffer_frames = unsafe { client.GetBufferSize() }.context("GetBufferSize")?;
            let render: IAudioRenderClient =
                unsafe { client.GetService() }.context("IAudioRenderClient")?;

            return Ok((
                client,
                render,
                Opened {
                    rate,
                    channels,
                    format,
                    buffer_frames,
                },
            ));
        }
    }

    Err(anyhow!(
        "device rejected all exclusive formats ({}): {}",
        errors.len(),
        errors.join("; ")
    ))
}

/// Каналы устройства-кандидаты: для моно сначала 1, затем 2 (дублирование).
fn candidate_channels(source_channels: u16) -> Vec<u16> {
    let mut channels = vec![source_channels];
    if source_channels == 1 {
        channels.push(2);
    }
    channels
}

/// Собирает `WAVEFORMATEXTENSIBLE` (40 байт) для exclusive-режима.
fn format_buffer(format: SampleFormat, rate: u32, channels: u16) -> WAVEFORMATEXTENSIBLE {
    let block_align = channels * format.bytes() as u16;
    WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE,
            nChannels: channels,
            nSamplesPerSec: rate,
            nAvgBytesPerSec: rate * block_align as u32,
            nBlockAlign: block_align,
            wBitsPerSample: format.bits(),
            cbSize: 22,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 {
            wValidBitsPerSample: format.bits(),
        },
        dwChannelMask: channel_mask(channels),
        SubFormat: format.subformat(),
    }
}

/// Маска каналов по умолчанию (стандартные раскладки).
fn channel_mask(channels: u16) -> u32 {
    match channels {
        1 => 0x4,   // FC
        2 => 0x3,   // FL | FR
        3 => 0x7,   // FL | FR | FC
        4 => 0x33,  // FL | FR | BL | BR
        5 => 0x37,  // FL | FR | FC | BL | BR
        6 => 0x3F,  // 5.1
        7 => 0x13F, // 6.1
        8 => 0x63F, // 7.1
        _ => 0,
    }
}

/// Длительность буфера в единицах 100 нс.
///
/// Целевые ~50 мс, но число кадров увеличивается до тех пор, пока размер
/// буфера в байтах не станет кратен 128 (требование части драйверов).
fn buffer_duration(rate: u32, format: SampleFormat, channels: u16) -> i64 {
    let frame_bytes = (format.bytes() * channels as usize).max(1) as u64;
    let mut frames = ((rate as u64 * BUFFER_MS as u64) / 1000).max(1);
    while !(frames * frame_bytes).is_multiple_of(128) {
        frames += 1;
    }
    (frames * 10_000_000 / rate as u64) as i64
}

fn take_seek(seek: &AtomicU64) -> Option<Duration> {
    let value = seek.swap(0, Ordering::AcqRel);
    (value != 0).then(|| Duration::from_millis(value - 1))
}

/// Основной цикл: polling `GetCurrentPadding`, заполнение свободного места.
fn render_loop(
    client: &IAudioClient,
    render: &IAudioRenderClient,
    info: &Opened,
    shared: &Shared,
    mut source: Box<dyn Source<Item = f32> + Send>,
) {
    let out_channels = info.channels as usize;
    let in_channels = (source.channels() as usize).clamp(1, MAX_CHANNELS as usize);
    let mut frame = vec![0.0f32; in_channels];
    let mut dither = Dither::new();
    let mut started = false;
    // Драйвер может переоткрыть поток на лету и вернуть другой размер буфера;
    // тогда прежний `info.buffer_frames` даёт `AUDCLNT_E_BUFFER_TOO_LARGE`.
    // Держим рабочую копию и обновляем её по `GetBufferSize`.
    let mut buffer_frames = info.buffer_frames;
    // Потолок одного запроса к `GetBuffer`. Полный буфер сразу после `Start`
    // обязателен: драйвер, получивший за первую запись меньше полного буфера,
    // «замирает» — `GetCurrentPadding` уходит в `buffer_frames` и больше не
    // убывает, то есть секунды в интерфейсе идут, а музыки нет. Поэтому
    // стартовый потолок — весь буфер, и уменьшается он только если драйвер
    // действительно ответил `AUDCLNT_E_BUFFER_TOO_LARGE`.
    let mut write_cap = buffer_frames.max(1);
    let mut write_successes = 0u32;
    let mut buffer_failures = 0u32;
    let mut buffer_resizes = 0u32;
    // Диагностика «тишины»: сколько кадров реально отдано устройству и
    // каков пик сигнала. Без этого молчащий поток неотличим от исправного
    // по логу — обе ситуации не пишут ничего.
    let mut frames_total = 0u64;
    let mut frames_since_log = 0u64;
    let mut peak_since_log = 0.0f32;
    // Кадры и момент старта текущего сеанса рендера — для сверки темпа с часами
    // (см. [`MAX_RENDER_LEAD_SECS`]).
    let mut frames_session = 0u64;
    let mut session_start = Instant::now();
    // Сколько из записей интервала получили целиком свободный буфер
    // (`GetCurrentPadding` вернул 0). В норме такое бывает только на старте
    // потока; если так происходит постоянно — устройство не выбирает буфер,
    // и рендер идёт быстрее реального времени.
    let mut empty_buffer_writes = 0u32;
    let mut interval_writes = 0u32;
    let mut last_level_log = Instant::now();
    // Сколько цикл стоит с полностью заполненным буфером.
    let mut stall_since: Option<Instant> = None;
    // Перезапуски устройства за текущий интервал отчёта.
    let mut stall_restarts = 0u32;
    // Когда поток перезапускали в последний раз (см. [`STALL_RESTART_BACKOFF_MS`]).
    let mut last_restart: Option<Instant> = None;
    // Одна строка на вход в простой: иначе пауза забивает лог каждые 5 мс.
    let mut idle_logged = false;

    'render: loop {
        if shared.stop.load(Ordering::Acquire) {
            break;
        }

        if let Some(position) = take_seek(&shared.seek_ms)
            && let Err(error) = source.try_seek(position)
        {
            warn!("WASAPI exclusive seek failed: {error}");
        }

        // Эффекты «Ноты» звучат независимо от трека: на паузе устройство
        // продолжает рендерить тишину с подмешанными щелчками, пока микшер
        // не опустеет. Без эффектов пауза по-прежнему отпускает устройство.
        let effects_active = !shared
            .effects
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_empty();

        let paused = shared.paused.load(Ordering::Acquire);
        if paused && !effects_active {
            if started {
                // Пауза: останавливаем устройство и чистим буфер, чтобы
                // после продолжения не прозвучал старый хвост.
                unsafe {
                    let _ = client.Stop();
                    let _ = client.Reset();
                }
                started = false;
            }
            if !idle_logged {
                info!("WASAPI exclusive: idle (paused) — device released, nothing rendered");
                idle_logged = true;
            }
            thread::sleep(Duration::from_millis(5));
            continue;
        }
        idle_logged = false;

        if !started {
            unsafe {
                let _ = client.Reset();
            }
            if let Err(error) = unsafe { client.Start() } {
                warn!("WASAPI exclusive start failed: {error}");
                shared.ended.store(true, Ordering::Release);
                break;
            }
            info!("WASAPI exclusive: render started");
            // Отсчёт диагностического интервала — от старта рендера: иначе
            // первый отчёт после паузы покрывал бы простой и объявлял тишиной
            // один-два кадра на входе в трек.
            last_level_log = Instant::now();
            peak_since_log = 0.0;
            frames_since_log = 0;
            empty_buffer_writes = 0;
            interval_writes = 0;
            frames_session = 0;
            session_start = Instant::now();
            started = true;
        }

        // На паузе основной источник не двигаем: пишем только эффекты.
        let mut source_done = paused || shared.ended.load(Ordering::Acquire);
        if source_done && !effects_active {
            // Источник закончился: даём буферу доиграть и выходим.
            let deadline = Instant::now() + Duration::from_millis(DRAIN_GRACE_MS);
            while Instant::now() < deadline {
                let padding = unsafe { client.GetCurrentPadding() }.unwrap_or(0);
                if padding == 0 {
                    break;
                }
                thread::sleep(Duration::from_millis(5));
            }
            break;
        }

        let padding = match unsafe { client.GetCurrentPadding() } {
            Ok(padding) => padding,
            Err(error) => {
                warn!("WASAPI exclusive GetCurrentPadding failed: {error}");
                break;
            }
        };
        let free = buffer_frames.saturating_sub(padding);
        if free == 0 {
            // Буфер заполнен до предела — писать некуда. Исправное устройство
            // выбирает кадры непрерывно, поэтому это состояние живёт единицы
            // миллисекунд. Если оно не рассасывается, клиент «залип»: `Start`
            // вернул S_OK, но выборка не пошла. Так бывает после простоя —
            // Windows усыпляет неиспользуемый эндпоинт, и первый `Start`
            // свежеоткрытого клиента его не будит: секунды в интерфейсе идут,
            // а музыки нет (и `GetCurrentPadding` честно показывает полный
            // буфер). Перезапуск заставляет движок заново открыть поток:
            // `Reset` сбрасывает зависший пакет, `Start` возвращает выборку.
            let stalled = *stall_since.get_or_insert_with(Instant::now);
            let backoff_passed = last_restart
                .is_none_or(|at| at.elapsed() >= Duration::from_millis(STALL_RESTART_BACKOFF_MS));
            if backoff_passed && stalled.elapsed() >= Duration::from_millis(STALL_RESTART_MS) {
                stall_since = None;
                last_restart = Some(Instant::now());
                stall_restarts += 1;
                // Только последовательно: `Reset` требует остановленного клиента.
                let stopped = unsafe { client.Stop() };
                let reset = unsafe { client.Reset() };
                let restarted = unsafe { client.Start() };
                // После перезапуска буфер пуст: первый кусок снова должен быть
                // во весь буфер, иначе драйвер получит маленькую первую запись.
                write_cap = buffer_frames.max(1);
                write_successes = 0;
                // Часы темпа — заново: простой не должен выглядеть отставанием.
                frames_session = 0;
                session_start = Instant::now();
                match restarted {
                    Ok(()) => {
                        if stall_restarts == 1 {
                            warn!(
                                "WASAPI exclusive: device stopped consuming the buffer (padding {padding} of {buffer_frames} frames for {} ms); stream restarted",
                                stalled.elapsed().as_millis()
                            );
                        } else {
                            debug!(
                                "WASAPI exclusive: device stalled again ({stall_restarts} restarts, stop {stopped:?}, reset {reset:?})"
                            );
                        }
                    }
                    Err(error) => {
                        warn!("WASAPI exclusive: stream restart failed: {error}");
                        shared.ended.store(true, Ordering::Release);
                        break;
                    }
                }
            }
            thread::sleep(Duration::from_millis(2));
            continue;
        }
        stall_since = None;

        // Темп: не отдаём устройству больше, чем оно могло бы выбрать по часам.
        // Пока `GetCurrentPadding` честно показывает занятость, лишнего не
        // запишешь, но сразу после `Start` устройство не всегда начинает
        // выборку, и свободного места в буфере оказывается «на всё» —
        // разогнавшийся цикл уводит источник вперёд на десятки секунд, а
        // звук потом проматывается рывком.
        let lead = frames_session as f64 / info.rate as f64 - session_start.elapsed().as_secs_f64();
        if lead > MAX_RENDER_LEAD_SECS {
            thread::sleep(Duration::from_millis(2));
            continue;
        }

        // Раз за разом отдаём драйверу всё свободное место буфера: устройство
        // стартует только после того, как получило полный буфер, а дальше
        // экономит на пересылках. Потолок `write_cap` — страховка на случай
        // `AUDCLNT_E_BUFFER_TOO_LARGE`; он восстанавливается, как только
        // драйвер согласен на крупные куски.
        let mut request = free.min(write_cap);
        let buffer = loop {
            match unsafe { render.GetBuffer(request) } {
                Ok(buffer) => {
                    buffer_failures = 0;
                    // Удачная запись — прогресс: бюджет перечитываний размера
                    // возвращается, иначе через несколько смен буфера за сеанс
                    // реальная смена размера осталась бы незамеченной.
                    buffer_resizes = 0;
                    // Потолок запроса подрастает обратно до полного буфера:
                    // одна ошибка `AUDCLNT_E_BUFFER_TOO_LARGE` не должна
                    // навсегда приковывать поток к маленькому куску. Считаем
                    // именно удачные записи, а не «полные» запросы: на ходу
                    // свободного места в буфере всегда меньше потолка, и по
                    // размеру запроса рост никогда бы не сработал.
                    if write_cap < buffer_frames {
                        write_successes += 1;
                        if write_successes >= WRITE_CAP_GROWTH_STEPS {
                            write_successes = 0;
                            write_cap = (write_cap * 2).min(buffer_frames);
                            debug!(
                                "WASAPI exclusive: write cap restored to {write_cap} of {buffer_frames} frames"
                            );
                        }
                    }
                    break buffer;
                }
                Err(error) if error.code().0 == AUDCLNT_E_BUFFER_TOO_LARGE && request > 1 => {
                    // Устройство живо, просто не отдаёт такой большой кусок.
                    let smaller = (request / 2).max(1);
                    debug!(
                        "WASAPI exclusive: GetBuffer({request}) too large (buffer {buffer_frames}, padding {padding}), retrying with {smaller} frames"
                    );
                    request = smaller;
                    write_cap = smaller;
                    write_successes = 0;
                    buffer_failures = 0;
                }
                Err(error) => {
                    // Размер буфера мог измениться под нами. Перечитываем его
                    // и пробуем ещё раз.
                    let reported = unsafe { client.GetBufferSize() }.unwrap_or(0);
                    if reported != 0 && reported != buffer_frames && buffer_resizes < BUFFER_RETRIES
                    {
                        buffer_resizes += 1;
                        warn!(
                            "WASAPI exclusive buffer size changed: {buffer_frames} -> {reported} frames ({error})"
                        );
                        buffer_frames = reported;
                        write_cap = reported.max(1);
                        write_successes = 0;
                        buffer_failures = 0;
                        continue 'render;
                    }
                    buffer_failures += 1;
                    if buffer_failures <= BUFFER_RETRIES {
                        warn!(
                            "WASAPI exclusive GetBuffer({request}) failed: {error} (buffer {buffer_frames} frames, padding {padding}); retry {buffer_failures}/{BUFFER_RETRIES}"
                        );
                        // Перезапускаем поток: после сбоя в буфере мог остаться
                        // «висящий» пакет, из-за которого `GetBuffer` будет падать
                        // и дальше.
                        unsafe {
                            let _ = client.Stop();
                            let _ = client.Reset();
                        }
                        started = false;
                        thread::sleep(Duration::from_millis(2));
                        continue 'render;
                    }
                    warn!(
                        "WASAPI exclusive GetBuffer({request}) failed: {error} (buffer {buffer_frames} frames, padding {padding}); giving up"
                    );
                    break 'render;
                }
            }
        };

        let mut mixer = shared
            .effects
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut effects_on = !mixer.is_empty();
        let mut frames_written = 0usize;
        let mut exhausted = false;
        while frames_written < request as usize {
            if source_done && !effects_on {
                break;
            }

            let mut frame_valid = false;
            if !source_done {
                let mut complete = true;
                for sample in frame.iter_mut() {
                    match source.next() {
                        Some(value) => *sample = value,
                        None => {
                            complete = false;
                            break;
                        }
                    }
                }
                if complete {
                    frame_valid = true;
                } else {
                    exhausted = true;
                    source_done = true;
                }
            }

            let (mut effect_l, mut effect_r) = (0.0, 0.0);
            if effects_on {
                mixer.mix(info.rate, &mut effect_l, &mut effect_r);
                if mixer.is_empty() {
                    effects_on = false;
                }
            }

            let base = frames_written * out_channels;
            for channel in 0..out_channels {
                // Для моно→стерео дублируем единственный канал источника.
                let source_value = if frame_valid {
                    frame[channel.min(in_channels - 1)]
                } else {
                    0.0
                };
                let effect_value = if out_channels == 1 {
                    (effect_l + effect_r) * 0.5
                } else if channel == 0 {
                    effect_l
                } else if channel == 1 {
                    effect_r
                } else {
                    0.0
                };
                peak_since_log = peak_since_log.max((source_value + effect_value).abs());
                unsafe {
                    info.format.write(
                        buffer,
                        base + channel,
                        source_value + effect_value,
                        &mut dither,
                    )
                };
            }
            frames_written += 1;
        }
        drop(mixer);

        // Остаток свободного места — тишина.
        let total_samples = request as usize * out_channels;
        let mut index = frames_written * out_channels;
        while index < total_samples {
            unsafe { info.format.write_silent(buffer, index) };
            index += 1;
        }

        if let Err(error) = unsafe { render.ReleaseBuffer(request, 0) } {
            warn!("WASAPI exclusive ReleaseBuffer failed: {error}");
            break;
        }

        frames_total += request as u64;
        frames_since_log += request as u64;
        frames_session += request as u64;
        interval_writes += 1;
        if padding == 0 {
            empty_buffer_writes += 1;
        }
        let interval = last_level_log.elapsed();
        if interval >= LEVEL_LOG_INTERVAL {
            // Темп рендера: сколько секунд звука отдано за секунду реального
            // времени. Устройство тянет буфер в своём темпе, поэтому норма —
            // около 1.0. Заметно больше — признак того, что буфер не
            // выбирается (после `Reset`/`Start` устройство ещё не пошло),
            // и поток пишет вхолостую: часы и VU идут, а звука нет.
            // Сам разгон ограничен [`MAX_RENDER_LEAD_SECS`], поэтому выход за
            // 1.5× означает, что устройство молчит уже дольше четверти секунды.
            let audio_secs = frames_since_log as f64 / info.rate as f64;
            let pace = audio_secs / interval.as_secs_f64().max(1e-3);
            info!(
                "WASAPI exclusive: {frames_total} frames rendered ({:.1}s), last request {request} wrote {frames_written}, pace {pace:.2}x, empty-buffer {empty_buffer_writes}/{interval_writes} writes, peak {peak_since_log:.4}",
                frames_total as f64 / info.rate as f64,
            );
            // Пик ровно ноль при заполненном буфере — признак того, что
            // источник отдаёт тишину (например, громкость в 0). Проверяем
            // только интервалы с реальным рендером (≥ 0.5 с): пара кадров
            // на входе в трек тишиной не считается.
            if peak_since_log == 0.0 && frames_since_log * 2 >= info.rate as u64 {
                warn!(
                    "WASAPI exclusive: {frames_since_log} frames of pure silence in last interval (source or volume is zero)"
                );
            }
            if pace > 1.5 {
                warn!(
                    "WASAPI exclusive: render pace {pace:.2}x over {:.1}s — device is not consuming the buffer, frames are being dropped",
                    interval.as_secs_f64()
                );
            }
            peak_since_log = 0.0;
            frames_since_log = 0;
            empty_buffer_writes = 0;
            interval_writes = 0;
            stall_restarts = 0;
            last_level_log = Instant::now();
        }

        if exhausted {
            shared.ended.store(true, Ordering::Release);
        }
    }

    if started {
        unsafe {
            let _ = client.Stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Собирает sink с заданным состоянием рендер-потока — без устройства.
    fn sink(alive: bool, ended: bool) -> ExclusiveSink {
        let shared = Arc::new(Shared {
            paused: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            ended: AtomicBool::new(ended),
            alive: AtomicBool::new(alive),
            seek_ms: AtomicU64::new(0),
            effects: Arc::new(Mutex::new(EffectMixer::new())),
        });
        ExclusiveSink {
            handle: Mutex::new(None),
            shared,
            latency_ms: 50,
        }
    }

    /// Живой поток обслуживает трек, поэтому sink не считается пустым.
    #[test]
    fn live_sink_is_not_empty() {
        let sink = sink(true, false);
        assert!(sink.is_alive());
        assert!(!sink.empty());
    }

    /// Завершившийся поток не рендерит ни трек, ни эффекты: плеер должен
    /// увидеть конец трека и заново открыть выход.
    #[test]
    fn dead_sink_reports_empty() {
        let sink = sink(false, false);
        assert!(!sink.is_alive());
        assert!(sink.empty());
    }

    /// Флаг жизни гасится при выходе из рендер-цикла (в том числе по панике).
    #[test]
    fn alive_guard_clears_flag_on_drop() {
        let shared = Arc::clone(&sink(true, false).shared);
        assert!(shared.alive.load(Ordering::Acquire));
        {
            let _guard = AliveGuard(Arc::clone(&shared));
            assert!(shared.alive.load(Ordering::Acquire));
        }
        assert!(!shared.alive.load(Ordering::Acquire));
    }

    /// Форматы перебираются от лучшего к худшему: 32-битные раньше 24/16.
    #[test]
    fn format_priority_descends_in_resolution() {
        let bits: Vec<u16> = FORMAT_PRIORITY.iter().map(|format| format.bits()).collect();
        assert_eq!(bits, [32, 32, 24, 16]);
    }

    /// TPDF лежит в пределах одного младшего разряда и реально покрывает
    /// почти весь диапазон.
    #[test]
    fn dither_is_tpdf_bounded() {
        let mut dither = Dither::new();
        let (mut min, mut max) = (0.0f32, 0.0f32);
        for _ in 0..100_000 {
            let value = dither.next();
            min = min.min(value);
            max = max.max(value);
        }
        assert!(
            min < -0.99 && max > 0.99,
            "TPDF must cover almost [-1, 1]: {min}..{max}"
        );
        assert!(
            min >= -1.0 && max <= 1.0,
            "TPDF must stay within one LSB: {min}..{max}"
        );
    }

    /// 24-битное квантование округляет к ближайшему, а не усекает к нулю.
    #[test]
    fn i24_rounds_to_nearest() {
        let mut dither = Dither::new();
        let mut buf = [0u8; 6];
        let half_lsb = 0.5 / 8_388_608.0;
        unsafe {
            SampleFormat::I24.write(buf.as_mut_ptr(), 0, half_lsb, &mut dither);
            SampleFormat::I24.write(buf.as_mut_ptr(), 1, -half_lsb, &mut dither);
        }
        assert_eq!(i32::from_le_bytes([buf[0], buf[1], buf[2], 0]), 1);
        assert_eq!(i32::from_le_bytes([buf[3], buf[4], buf[5], 0xFF]), -1);
    }

    /// 16-битный выход: ошибка не больше 1 LSB, и дизер добавляет шум даже
    /// к цифровой тишине (иначе это было бы просто округление).
    #[test]
    fn i16_dither_keeps_error_within_one_lsb() {
        let mut dither = Dither::new();
        let mut buf = [0u8; 2];
        let mut silent_noise = 0usize;
        for i in 0..2000 {
            let sample = if i % 2 == 0 { 0.0 } else { 0.25 };
            unsafe { SampleFormat::I16.write(buf.as_mut_ptr(), 0, sample, &mut dither) };
            let value = i16::from_le_bytes(buf) as f32;
            let ideal = sample * 32_768.0;
            assert!(
                (value - ideal).abs() <= 1.0,
                "quantization error above 1 LSB: {value} vs {ideal}"
            );
            if sample == 0.0 && value != 0.0 {
                silent_noise += 1;
            }
        }
        assert!(silent_noise > 0, "dither must add noise to digital silence");
    }
}
