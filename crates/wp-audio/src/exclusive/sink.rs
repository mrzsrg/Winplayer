//! Состояние рендер-потока, sink и параметры exclusive-выхода.

use super::device::wasapi_thread;
use super::*;

/// TPDF-дизер для 16-битного вывода.
///
/// Усечение f32 до целого даёт ошибку, коррелированную с сигналом, — на слух
/// это гармонические искажения. TPDF (разность двух равномерных величин)
/// превращает её в белый шум с уровнем около −93 дБFS и убирает корреляцию.
/// Для 24/32 бит дизер не нужен: его уровень ниже шума любого ЦАП, там
/// достаточно математического округления.
pub(super) struct Dither {
    state: u32,
}

impl Dither {
    pub(super) fn new() -> Self {
        Self { state: 0x9E37_79B9 }
    }

    /// Одно значение TPDF в диапазоне (−1, 1) младшего разряда 16-бит.
    #[inline]
    pub(super) fn next(&mut self) -> f32 {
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
pub(super) struct Shared {
    pub(super) paused: AtomicBool,
    pub(super) stop: AtomicBool,
    pub(super) ended: AtomicBool,
    /// Рендер-поток жив и обслуживает запросы.
    ///
    /// Поднимается до открытия устройства и гаснет при любом выходе из цикла,
    /// в том числе после сбоя WASAPI (`GetBuffer`/`Start`). Мёртвый поток
    /// ничего не выводит, хотя sink остаётся у плеера: по этому флагу плеер
    /// понимает, что трек кончился, и что эффектам снова нужен обычный
    /// shared-выход. Без флага щелчки «Ноты» уходили в никуда — sink выглядел
    /// активным exclusive-выходом, который на самом деле уже не рендерил.
    pub(super) alive: AtomicBool,
    /// 0 — нет запроса, иначе `миллисекунды + 1`.
    pub(super) seek_ms: AtomicU64,
    /// Короткие эффекты «Ноты»: подмешиваются в каждый выходной кадр,
    /// поэтому звучат и на паузе основного трека.
    pub(super) effects: Arc<Mutex<EffectMixer>>,
    /// Живая подмена источника (смена темпа ленты). Плеер кладёт сюда новую
    /// цепочку декодер+ресемплер+DSP, а рендер-поток забирает её на ближайшем
    /// тике — устройство при этом не переоткрывается. Смена темпа не меняет
    /// ни частоту, ни каналы устройства, поэтому переоткрывать клиент не
    /// нужно: раньше это давало ~200 мс паузы (fade + join + Initialize).
    pub(super) replacement: Mutex<Option<Box<dyn Source<Item = f32> + Send>>>,
}

/// Сообщение рендер-потоку.
pub(super) enum Msg {
    Source(Box<dyn Source<Item = f32> + Send>),
    Stop,
}

/// Формат сэмплов, который согласилось принять устройство.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SampleFormat {
    F32,
    I24,
    I16,
    I32,
}

impl SampleFormat {
    pub(super) fn bytes(self) -> usize {
        match self {
            Self::F32 | Self::I32 => 4,
            Self::I24 => 3,
            Self::I16 => 2,
        }
    }

    pub(super) fn bits(self) -> u16 {
        self.bytes() as u16 * 8
    }

    pub(super) fn subformat(self) -> GUID {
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
    pub(super) unsafe fn write(
        self,
        base: *mut u8,
        index: usize,
        sample: f32,
        dither: &mut Dither,
    ) {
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
    pub(super) unsafe fn write_silent(self, base: *mut u8, index: usize) {
        let bytes = self.bytes();
        unsafe { ptr::write_bytes(base.add(index * bytes), 0, bytes) };
    }
}

/// Параметры успешно открытого устройства.
#[derive(Clone, Copy, Debug)]
pub(super) struct Opened {
    pub(super) rate: u32,
    pub(super) channels: u16,
    pub(super) format: SampleFormat,
    pub(super) buffer_frames: u32,
}

/// Устройство открыто, но источник ещё не передан.
///
/// `start` доводит до готовности `IAudioClient` (это происходит в рендер-потоке:
/// интерфейсы `!Send`) и возвращает ошибку, если ни один формат не подошёл.
/// После `feed` структура превращается в [`ExclusiveSink`].
pub struct Prepared {
    tx: Sender<Msg>,
    handle: Option<JoinHandle<()>>,
    pub(super) shared: Arc<Shared>,
    pub(super) latency_ms: u64,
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
            replacement: Mutex::new(None),
        });
        let (tx, rx) = mpsc::channel::<Msg>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<Opened, String>>();

        let thread_shared = Arc::clone(&shared);
        let handle = thread::Builder::new()
            .name("wp-audio-wasapi".into())
            .spawn(move || wasapi_thread(rate, channels as u16, thread_shared, rx, ready_tx))
            .context("spawn WASAPI thread")?;

        match ready_rx.recv_timeout(START_TIMEOUT) {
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
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // Поток инициализации не ответил: не ждём join (он мог бы
                // зависнуть на том же драйвере), а просим поток завершиться
                // и освобождаем вызывающего для shared-вывода.
                warn!(
                    "WASAPI exclusive: device not ready in {} s; falling back to shared output",
                    START_TIMEOUT.as_secs()
                );
                let _ = tx.send(Msg::Stop);
                Err(anyhow!("WASAPI device did not become ready"))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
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
    pub(super) handle: Mutex<Option<JoinHandle<()>>>,
    pub(super) shared: Arc<Shared>,
    pub(super) latency_ms: u64,
}

impl ExclusiveSink {
    /// Длительность выходного буфера в миллисекундах.
    pub fn latency_ms(&self) -> u64 {
        self.latency_ms
    }

    /// Подменить источник трека без переоткрытия устройства (смена темпа).
    ///
    /// Рендер-поток забирает новую цепочку на ближайшем тике. Возвращает
    /// `false`, только если поток уже мёртв; иначе цепочка заменяет
    /// предыдущую и будет использована при следующей записи буфера.
    pub fn replace_source(&self, source: Box<dyn Source<Item = f32> + Send>) -> bool {
        if !self.is_alive() {
            return false;
        }
        *self.shared.replacement.lock_ok() = Some(source);
        true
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
        if let Some(handle) = self.handle.lock_ok().take() {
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
pub(super) struct AliveGuard(pub(super) Arc<Shared>);

impl AliveGuard {
    pub(super) fn new(shared: Arc<Shared>) -> Self {
        shared.alive.store(true, Ordering::Release);
        Self(shared)
    }
}

impl Drop for AliveGuard {
    fn drop(&mut self) {
        self.0.alive.store(false, Ordering::Release);
    }
}
