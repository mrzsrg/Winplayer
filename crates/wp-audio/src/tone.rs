//! Тембр-контроль (bass/treble) с лимитером.
//!
//! 1. **Bass** — низкочастотная полка (RBJ low shelf) на 100 Гц, ±12 дБ.
//! 2. **Treble** — высокочастотная полка (RBJ high shelf) на 10 кГц, ±12 дБ.
//!
//! Обе ручки живут в [`ToneParams`] (atomics, lock-free): UI пишет значения
//! без блокировок, а поток-продюсер читает их раз в блок и пересчитывает
//! коэффициенты только при изменении. При 0 дБ полки полностью обходятся,
//! поэтому нейтральный тембр не меняет сигнал.
//!
//! Лимитер перенесён из старой DSP-цепочки без изменений: он страхует от
//! клиппинга, когда положительный bass/treble поднимает уровень выше 0 dBFS.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rodio::Source;
use rodio::source::SeekError;

/// Частота среза низкочастотной полки.
pub const BASS_FREQ_HZ: f32 = 100.0;
/// Частота среза высокочастотной полки.
pub const TREBLE_FREQ_HZ: f32 = 10_000.0;
/// Максимальное усиление/ослабление тембра.
pub const TONE_MAX_DB: f32 = 12.0;

/// Порог лимитера (`EQ10_TRIM_CODE`), отсекающий пики около −0.6 дБ.
pub const LIMITER_THRESHOLD: f32 = 0.93;

/// Время release лимитера в секундах (`EQ10_TRIM_RELEASE`).
pub const LIMITER_RELEASE_SEC: f32 = 0.7;

/// Длительность кольцевого буфера предварительного декодирования (секунды).
///
/// Это же значение задаёт задержку между правкой ручки тембра и слышимым
/// результатом: DSP тембра работает в потоке-продюсере, поэтому изменение
/// доезжает до динамиков только после того, как буфер перезапишется.
/// 80 мс — компромисс между отзывчивостью и запасом против underrun
/// (с учётом округления ёмкости до степени двойки это ~93 мс при 44.1 кГц).
const STREAM_BUFFER_SECS: f32 = 0.08;

/// Сколько секунд аудио должно быть готово до старта воспроизведения.
const STREAM_PREFILL_SECS: f32 = 0.04;

/// Максимальное ожидание предзаполнения при открытии трека.
const STREAM_PREFILL_TIMEOUT_MS: u64 = 2000;

/// Размер блока декодирования (кадров) в потоке-продюсере.
const DECODE_BLOCK_FRAMES: usize = 1024;

/// Lock-free runtime-параметры тембра.
pub struct ToneParams {
    bass_db: AtomicU32,
    treble_db: AtomicU32,
}

impl Default for ToneParams {
    fn default() -> Self {
        Self::new()
    }
}

impl ToneParams {
    pub fn new() -> Self {
        Self {
            bass_db: AtomicU32::new(0.0f32.to_bits()),
            treble_db: AtomicU32::new(0.0f32.to_bits()),
        }
    }

    #[inline]
    pub fn set_bass(&self, db: f32) {
        self.bass_db
            .store(db.clamp(-TONE_MAX_DB, TONE_MAX_DB).to_bits(), Ordering::Release);
    }

    #[inline]
    pub fn set_treble(&self, db: f32) {
        self.treble_db
            .store(db.clamp(-TONE_MAX_DB, TONE_MAX_DB).to_bits(), Ordering::Release);
    }

    pub fn set_all(&self, bass_db: f32, treble_db: f32) {
        self.set_bass(bass_db);
        self.set_treble(treble_db);
    }

    #[inline]
    pub fn bass_db(&self) -> f32 {
        f32::from_bits(self.bass_db.load(Ordering::Relaxed))
    }

    #[inline]
    pub fn treble_db(&self) -> f32 {
        f32::from_bits(self.treble_db.load(Ordering::Relaxed))
    }

    pub fn snapshot(&self) -> (f32, f32) {
        (self.bass_db(), self.treble_db())
    }
}

/// Один биквадрат Direct Form 1 с нормированными коэффициентами (`a0 = 1`).
#[derive(Clone, Copy, Debug, Default)]
pub struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    x1: f32,
    x2: f32,
    y1: f32,
    y2: f32,
}

impl Biquad {
    pub const fn new() -> Self {
        Self {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
            x1: 0.0,
            x2: 0.0,
            y1: 0.0,
            y2: 0.0,
        }
    }

    pub fn set_identity(&mut self) {
        self.b0 = 1.0;
        self.b1 = 0.0;
        self.b2 = 0.0;
        self.a1 = 0.0;
        self.a2 = 0.0;
    }

    fn set_coefficients(&mut self, b0: f64, b1: f64, b2: f64, a0: f64, a1: f64, a2: f64) {
        if a0.abs() < 1e-12 {
            self.set_identity();
            return;
        }
        self.b0 = (b0 / a0) as f32;
        self.b1 = (b1 / a0) as f32;
        self.b2 = (b2 / a0) as f32;
        self.a1 = (a1 / a0) as f32;
        self.a2 = (a2 / a0) as f32;
    }

    /// RBJ low shelf. `gain_db = 0` даёт тождественный фильтр.
    pub fn set_low_shelf(&mut self, freq: f32, sample_rate: u32, gain_db: f32) {
        if gain_db.abs() < 1e-4 || freq <= 0.0 || sample_rate == 0 {
            self.set_identity();
            return;
        }
        let rate = sample_rate as f64;
        let w0 = 2.0 * std::f64::consts::PI * (freq as f64) / rate;
        let cos_w0 = w0.cos();
        let sin_w0 = w0.sin();
        let a = 10.0f64.powf(gain_db as f64 / 40.0);
        let alpha = sin_w0 / 2.0 * (2.0f64).sqrt();
        let sqrt_a = a.sqrt();

        let b0 = a * ((a + 1.0) - (a - 1.0) * cos_w0 + 2.0 * sqrt_a * alpha);
        let b1 = 2.0 * a * ((a - 1.0) - (a + 1.0) * cos_w0);
        let b2 = a * ((a + 1.0) - (a - 1.0) * cos_w0 - 2.0 * sqrt_a * alpha);
        let a0 = (a + 1.0) + (a - 1.0) * cos_w0 + 2.0 * sqrt_a * alpha;
        let a1 = -2.0 * ((a - 1.0) + (a + 1.0) * cos_w0);
        let a2 = (a + 1.0) + (a - 1.0) * cos_w0 - 2.0 * sqrt_a * alpha;
        self.set_coefficients(b0, b1, b2, a0, a1, a2);
    }

    /// RBJ high shelf. `gain_db = 0` даёт тождественный фильтр.
    pub fn set_high_shelf(&mut self, freq: f32, sample_rate: u32, gain_db: f32) {
        if gain_db.abs() < 1e-4 || freq <= 0.0 || sample_rate == 0 {
            self.set_identity();
            return;
        }
        let rate = sample_rate as f64;
        let w0 = 2.0 * std::f64::consts::PI * (freq as f64) / rate;
        let cos_w0 = w0.cos();
        let sin_w0 = w0.sin();
        let a = 10.0f64.powf(gain_db as f64 / 40.0);
        let alpha = sin_w0 / 2.0 * (2.0f64).sqrt();
        let sqrt_a = a.sqrt();

        let b0 = a * ((a + 1.0) + (a - 1.0) * cos_w0 + 2.0 * sqrt_a * alpha);
        let b1 = -2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w0);
        let b2 = a * ((a + 1.0) + (a - 1.0) * cos_w0 - 2.0 * sqrt_a * alpha);
        let a0 = (a + 1.0) - (a - 1.0) * cos_w0 + 2.0 * sqrt_a * alpha;
        let a1 = 2.0 * ((a - 1.0) - (a + 1.0) * cos_w0);
        let a2 = (a + 1.0) - (a - 1.0) * cos_w0 - 2.0 * sqrt_a * alpha;
        self.set_coefficients(b0, b1, b2, a0, a1, a2);
    }

    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.b1 * self.x1 + self.b2 * self.x2
            - self.a1 * self.y1
            - self.a2 * self.y2;
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }

    pub fn reset(&mut self) {
        self.x1 = 0.0;
        self.x2 = 0.0;
        self.y1 = 0.0;
        self.y2 = 0.0;
    }
}

/// Лимитер пиков («trim») из старой DSP-цепочки.
#[derive(Clone, Debug)]
pub struct Limiter {
    pub threshold: f32,
    pub release_sec: f32,
    decay: f32,
    detect: Vec<f32>,
    active: bool,
}

impl Default for Limiter {
    fn default() -> Self {
        Self::new(44100, 2)
    }
}

impl Limiter {
    pub fn new(sample_rate: u32, channels: u32) -> Self {
        let mut limiter = Self {
            threshold: LIMITER_THRESHOLD,
            release_sec: LIMITER_RELEASE_SEC,
            decay: 1.0,
            detect: Vec::new(),
            active: true,
        };
        limiter.set_sample_rate(sample_rate);
        limiter.set_channels(channels);
        limiter
    }

    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        let rate = sample_rate as f32;
        if rate > 0.0 {
            self.decay = 0.001f32.powf(1.0 / (rate * self.release_sec));
        } else {
            self.decay = 0.0;
        }
        for d in self.detect.iter_mut() {
            *d = 0.0;
        }
    }

    pub fn set_channels(&mut self, channels: u32) {
        let n = (channels.max(1)) as usize;
        self.detect.resize(n, 0.0);
    }

    pub fn set_active(&mut self, active: bool) {
        self.active = active;
    }

    /// Ограничивает пики в interleaved-буфере (`n_channels` каналов).
    pub fn process(&mut self, samples: &mut [f32], n_channels: u32) {
        if !self.active {
            return;
        }
        let ch = (n_channels.max(1)) as usize;
        if ch != self.detect.len() {
            self.set_channels(n_channels);
        }
        for frame in samples.chunks_mut(ch) {
            for (ci, sample) in frame.iter_mut().enumerate() {
                let absv = sample.abs();
                if absv > self.detect[ci] {
                    self.detect[ci] = absv;
                }
                if self.detect[ci] > self.threshold * (1.0 + 1e-6) {
                    *sample *= self.threshold / self.detect[ci];
                }
                self.detect[ci] *= self.decay;
                self.detect[ci] += 1e-30;
            }
        }
    }

    pub fn reset(&mut self) {
        for d in self.detect.iter_mut() {
            *d = 0.0;
        }
    }
}

/// Один канал: низкочастотная и высокочастотная полки.
#[derive(Clone, Copy, Debug, Default)]
struct ChannelTone {
    low: Biquad,
    high: Biquad,
}

/// Тембр-контроль: две полки на канал + лимитер.
pub struct Tone {
    channels: Vec<ChannelTone>,
    params: Arc<ToneParams>,
    sample_rate: u32,
    channel_count: u32,
    limiter: Limiter,
    cached_bass: f32,
    cached_treble: f32,
}

impl Default for Tone {
    fn default() -> Self {
        Self::new(44100, 2)
    }
}

impl Tone {
    pub fn new(sample_rate: u32, channels: u32) -> Self {
        let params = Arc::new(ToneParams::new());
        let mut tone = Self {
            channels: Vec::new(),
            params,
            sample_rate: 0,
            channel_count: 0,
            limiter: Limiter::new(44100, 2),
            cached_bass: f32::NAN,
            cached_treble: f32::NAN,
        };
        tone.configure(sample_rate, channels);
        tone
    }

    pub fn params(&self) -> &Arc<ToneParams> {
        &self.params
    }

    pub fn configure(&mut self, sample_rate: u32, channels: u32) {
        let ch = channels.max(1);
        if sample_rate == self.sample_rate && ch == self.channel_count {
            return;
        }
        self.sample_rate = sample_rate;
        self.channel_count = ch;
        self.channels = vec![ChannelTone::default(); ch as usize];
        self.limiter.set_sample_rate(sample_rate);
        self.limiter.set_channels(ch);
        // Заставляем пересчитать коэффициенты на ближайшем блоке.
        self.cached_bass = f32::NAN;
        self.cached_treble = f32::NAN;
    }

    fn refresh_coefficients(&mut self) {
        let bass = self.params.bass_db().clamp(-TONE_MAX_DB, TONE_MAX_DB);
        let treble = self.params.treble_db().clamp(-TONE_MAX_DB, TONE_MAX_DB);
        if bass.to_bits() == self.cached_bass.to_bits()
            && treble.to_bits() == self.cached_treble.to_bits()
        {
            return;
        }
        self.cached_bass = bass;
        self.cached_treble = treble;
        for channel in &mut self.channels {
            channel
                .low
                .set_low_shelf(BASS_FREQ_HZ, self.sample_rate, bass);
            channel
                .high
                .set_high_shelf(TREBLE_FREQ_HZ, self.sample_rate, treble);
        }
    }

    /// Применяет тембр к interleaved-буферу.
    pub fn process(&mut self, samples: &mut [f32], n_channels: u32) {
        self.refresh_coefficients();
        if self.cached_bass.abs() < 1e-4 && self.cached_treble.abs() < 1e-4 {
            return;
        }
        let ch = (n_channels.max(1)) as usize;
        if ch != self.channels.len() {
            self.configure(self.sample_rate.max(1), n_channels);
            self.refresh_coefficients();
        }
        for (ci, channel) in self.channels.iter_mut().enumerate() {
            let mut i = ci;
            while i < samples.len() {
                let sample = channel.low.process(samples[i]);
                samples[i] = channel.high.process(sample);
                i += ch;
            }
        }
        if self.cached_bass > 0.0 || self.cached_treble > 0.0 {
            self.limiter.process(samples, n_channels);
        }
    }

    pub fn reset(&mut self) {
        for channel in &mut self.channels {
            channel.low.reset();
            channel.high.reset();
        }
        self.limiter.reset();
    }
}

/// Потоковый источник: декодирование и тембр выполняются в отдельном потоке,
/// audio callback забирает готовые кадры из lock-free кольца и применяет
/// громкость/баланс (чтобы ручки реагировали мгновенно).
pub(crate) struct DspSource {
    ring: Arc<SampleRing>,
    finished: Arc<AtomicBool>,
    seek: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    producer: Option<JoinHandle<()>>,
    /// Громкость и баланс читаются прямо в audio callback: правка ручки
    /// слышна сразу, без ожидания перезаписи кольцевого буфера.
    volume: Arc<AtomicU32>,
    balance: Arc<AtomicU32>,
    channels: u32,
    sample_rate: u32,
    total_duration: Option<Duration>,
    frame: Vec<f32>,
    frame_pos: usize,
    meter_l: Arc<AtomicU32>,
    meter_r: Arc<AtomicU32>,
    spectrum: Arc<SpectrumWindow>,
    meter_sum_l: f64,
    meter_sum_r: f64,
    meter_frames: usize,
}

/// Громкость и баланс → независимые усиления левого и правого канала.
fn channel_gains(volume: f32, balance: f32) -> (f32, f32) {
    let volume = volume.clamp(0.0, 1.0);
    let balance = balance.clamp(-1.0, 1.0);
    if balance < 0.0 {
        (volume, volume * (1.0 + balance))
    } else {
        (volume * (1.0 - balance), volume)
    }
}

/// Кольцевое окно последних моно-сэмплов для спектра (без блокировок).
pub struct SpectrumWindow {
    data: Vec<AtomicU32>,
    mask: usize,
    write: AtomicUsize,
}

impl SpectrumWindow {
    pub fn new(capacity: usize) -> Self {
        let capacity = capacity.max(64).next_power_of_two();
        Self {
            data: (0..capacity).map(|_| AtomicU32::new(0)).collect(),
            mask: capacity - 1,
            write: AtomicUsize::new(0),
        }
    }

    pub fn push(&self, sample: f32) {
        let pos = self.write.load(Ordering::Relaxed);
        self.data[pos & self.mask].store(sample.to_bits(), Ordering::Relaxed);
        self.write.store(pos.wrapping_add(1), Ordering::Release);
    }

    pub fn latest(&self, max_samples: usize) -> Vec<f32> {
        let end = self.write.load(Ordering::Acquire);
        let len = max_samples.min(self.data.len()).min(end);
        let start = end - len;
        (start..end)
            .map(|i| f32::from_bits(self.data[i & self.mask].load(Ordering::Relaxed)))
            .collect()
    }

    pub fn clear(&self) {
        for cell in &self.data {
            cell.store(0, Ordering::Relaxed);
        }
        self.write.store(self.data.len(), Ordering::Release);
    }
}

/// Lock-free SPSC-кольцо целых кадров (interleaved).
struct SampleRing {
    data: Vec<AtomicU32>,
    mask: usize,
    channels: usize,
    write: AtomicUsize,
    read: AtomicUsize,
}

impl SampleRing {
    fn new(capacity_frames: usize, channels: usize) -> Self {
        let capacity = capacity_frames.max(2).next_power_of_two();
        Self {
            data: (0..capacity * channels)
                .map(|_| AtomicU32::new(0))
                .collect(),
            mask: capacity - 1,
            channels,
            write: AtomicUsize::new(0),
            read: AtomicUsize::new(0),
        }
    }

    fn capacity_frames(&self) -> usize {
        self.mask + 1
    }

    fn available_frames(&self) -> usize {
        let write = self.write.load(Ordering::Acquire);
        let read = self.read.load(Ordering::Acquire);
        write.wrapping_sub(read)
    }

    fn free_frames(&self) -> usize {
        self.capacity_frames() - self.available_frames()
    }

    fn write_frames(&self, frames: &[f32]) -> usize {
        let ch = self.channels;
        debug_assert_eq!(frames.len() % ch, 0);
        let total = frames.len() / ch;
        let write = self.write.load(Ordering::Relaxed);
        let read = self.read.load(Ordering::Acquire);
        let free = self.capacity_frames() - write.wrapping_sub(read);
        let n = total.min(free);
        if n == 0 {
            return 0;
        }

        let start = write & self.mask;
        let first = n.min(self.capacity_frames() - start);
        for (offset, value) in frames[..first * ch].iter().enumerate() {
            self.data[start * ch + offset].store(value.to_bits(), Ordering::Relaxed);
        }
        let rest = n - first;
        for (offset, value) in frames[first * ch..(first + rest) * ch].iter().enumerate() {
            self.data[offset].store(value.to_bits(), Ordering::Relaxed);
        }
        self.write.store(write.wrapping_add(n), Ordering::Release);
        n
    }

    fn read_frame(&self, out: &mut [f32]) -> bool {
        let read = self.read.load(Ordering::Relaxed);
        let write = self.write.load(Ordering::Acquire);
        if read == write {
            return false;
        }
        let ch = self.channels;
        let start = (read & self.mask) * ch;
        for (offset, out_sample) in out[..ch].iter_mut().enumerate() {
            *out_sample = f32::from_bits(self.data[start + offset].load(Ordering::Relaxed));
        }
        self.read.store(read.wrapping_add(1), Ordering::Release);
        true
    }

    fn flush(&self) {
        let write = self.write.load(Ordering::Acquire);
        self.read.store(write, Ordering::Release);
    }
}

fn take_seek(seek: &AtomicU64) -> Option<Duration> {
    let value = seek.swap(0, Ordering::AcqRel);
    (value != 0).then(|| Duration::from_millis(value - 1))
}

impl DspSource {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new<I: Source<Item = f32> + Send + 'static>(
        inner: I,
        tone: Arc<Mutex<Tone>>,
        spectrum: Arc<SpectrumWindow>,
        volume: Arc<AtomicU32>,
        balance: Arc<AtomicU32>,
        meter_l: Arc<AtomicU32>,
        meter_r: Arc<AtomicU32>,
    ) -> Self {
        let channels = inner.channels().max(1) as u32;
        let sample_rate = inner.sample_rate().max(1);

        {
            let mut tone = tone.lock().unwrap();
            tone.configure(sample_rate, channels);
            tone.reset();
        }

        let total_duration = inner.total_duration();
        let ring = Arc::new(SampleRing::new(
            ((sample_rate as f32 * STREAM_BUFFER_SECS) as usize).max(DECODE_BLOCK_FRAMES * 2),
            channels as usize,
        ));
        let finished = Arc::new(AtomicBool::new(false));
        let seek = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));

        let producer = {
            let producer_ring = Arc::clone(&ring);
            let producer_finished = Arc::clone(&finished);
            let producer_seek = Arc::clone(&seek);
            let producer_stop = Arc::clone(&stop);
            match thread::Builder::new()
                .name("wp-audio-stream".into())
                .spawn(move || {
                    produce(
                        inner,
                        tone,
                        producer_ring,
                        producer_finished,
                        producer_seek,
                        producer_stop,
                        channels,
                    );
                }) {
                Ok(handle) => Some(handle),
                Err(error) => {
                    log::error!("Failed to spawn audio producer thread: {error}");
                    finished.store(true, Ordering::Release);
                    None
                }
            }
        };

        let prefill =
            ((sample_rate as f32 * STREAM_PREFILL_SECS) as usize).min(ring.capacity_frames() / 2);
        let deadline = Instant::now() + Duration::from_millis(STREAM_PREFILL_TIMEOUT_MS);
        while ring.available_frames() < prefill
            && !finished.load(Ordering::Acquire)
            && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(1));
        }

        Self {
            ring,
            finished,
            seek,
            stop,
            producer,
            volume,
            balance,
            channels,
            sample_rate,
            total_duration,
            frame: vec![0.0; channels as usize],
            frame_pos: channels as usize,
            meter_l,
            meter_r,
            spectrum,
            meter_sum_l: 0.0,
            meter_sum_r: 0.0,
            meter_frames: 0,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn produce<I: Source<Item = f32>>(
    mut inner: I,
    tone: Arc<Mutex<Tone>>,
    ring: Arc<SampleRing>,
    finished: Arc<AtomicBool>,
    seek: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    channels: u32,
) {
    let ch = channels.max(1) as usize;
    let mut block = vec![0.0f32; DECODE_BLOCK_FRAMES * ch];
    let mut exhausted = false;

    while !stop.load(Ordering::Acquire) {
        if let Some(pos) = take_seek(&seek) {
            ring.flush();
            tone.lock().unwrap().reset();
            if let Err(error) = inner.try_seek(pos) {
                log::warn!("Seek to {pos:?} failed in producer: {error}");
            }
            finished.store(false, Ordering::Release);
            exhausted = false;
        }

        if exhausted {
            thread::sleep(Duration::from_millis(5));
            continue;
        }

        if ring.free_frames() < DECODE_BLOCK_FRAMES {
            thread::sleep(Duration::from_millis(2));
            continue;
        }

        let mut frames = 0usize;
        'decode: while frames < DECODE_BLOCK_FRAMES {
            let base = frames * ch;
            for i in 0..ch {
                match inner.next() {
                    Some(sample) => block[base + i] = sample,
                    None => break 'decode,
                }
            }
            frames += 1;
        }

        if frames == 0 {
            exhausted = true;
            finished.store(true, Ordering::Release);
            continue;
        }

        let samples = &mut block[..frames * ch];
        tone.lock().unwrap().process(samples, channels);

        let written = ring.write_frames(samples);
        debug_assert_eq!(written, frames, "ring space was reserved before decoding");
        let _ = written;
    }

    finished.store(true, Ordering::Release);
}

/// Постоянная времени атаки стрелки VU: почти мгновенно следует за пиком.
const METER_ATTACK_SECONDS: f32 = 0.03;
/// Постоянная времени спада стрелки VU: плавное возвращение к нулю.
const METER_RELEASE_SECONDS: f32 = 0.35;
/// Шумовой порог метра (−50 дБFS): тише — стрелка стоит в покое.
const METER_GATE_RMS: f32 = 0.003_162_3;

fn update_meter(meter: &AtomicU32, value: f32, attack: f32, release: f32) {
    let value = if value < METER_GATE_RMS { 0.0 } else { value };
    let previous = f32::from_bits(meter.load(Ordering::Relaxed));
    let next = if value >= previous {
        previous * attack + value * (1.0 - attack)
    } else {
        (previous * release).max(value)
    };
    meter.store(next.to_bits(), Ordering::Relaxed);
}

impl DspSource {
    /// Применяет громкость/баланс к только что прочитанному кадру.
    ///
    /// Раньше усиление применялось в потоке-продюсере, из-за чего изменение
    /// ручки ждало перезаписи кольцевого буфера (сотни миллисекунд). Теперь
    /// его делает audio callback: реакция на VOL/BALANCE — в пределах одного
    /// буфера звуковой карты (~10–20 мс).
    fn apply_mix_frame(&mut self) {
        let volume = f32::from_bits(self.volume.load(Ordering::Relaxed));
        let balance = f32::from_bits(self.balance.load(Ordering::Relaxed));
        let (gain_l, gain_r) = channel_gains(volume, balance);
        if let Some(left) = self.frame.first_mut() {
            *left *= gain_l;
        }
        if self.channels > 1
            && let Some(right) = self.frame.get_mut(1)
        {
            *right *= gain_r;
        }
    }

    fn accumulate_meter(&mut self, sample: f32) {
        let channel = self.frame_pos - 1;
        let energy = (sample as f64) * (sample as f64);
        if self.channels > 1 {
            match channel {
                0 => self.meter_sum_l += energy,
                1 => self.meter_sum_r += energy,
                _ => {}
            }
            if channel + 1 == self.channels as usize {
                self.meter_frames += 1;
                self.push_spectrum();
            }
        } else {
            self.meter_sum_l += energy;
            self.meter_sum_r += energy;
            self.meter_frames += 1;
            self.push_spectrum();
        }

        if self.meter_frames >= DECODE_BLOCK_FRAMES {
            self.flush_meter();
        }
    }

    fn push_spectrum(&self) {
        if self.frame.is_empty() {
            return;
        }
        let sum: f32 = self.frame.iter().sum();
        self.spectrum.push(sum / self.frame.len() as f32);
    }

    fn flush_meter(&mut self) {
        let frames = self.meter_frames;
        if frames == 0 {
            return;
        }
        let dt = frames as f32 / self.sample_rate.max(1) as f32;
        let attack = (-dt / METER_ATTACK_SECONDS).exp();
        let release = (-dt / METER_RELEASE_SECONDS).exp();
        let rms_l = (self.meter_sum_l / frames as f64).sqrt() as f32;
        let rms_r = (self.meter_sum_r / frames as f64).sqrt() as f32;
        update_meter(&self.meter_l, rms_l, attack, release);
        update_meter(&self.meter_r, rms_r, attack, release);
        self.meter_sum_l = 0.0;
        self.meter_sum_r = 0.0;
        self.meter_frames = 0;
    }
}

impl Iterator for DspSource {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if self.frame_pos >= self.frame.len() {
            if !self.ring.read_frame(&mut self.frame) {
                if self.finished.load(Ordering::Acquire) {
                    return None;
                }
                self.frame.fill(0.0);
            }
            self.apply_mix_frame();
            self.frame_pos = 0;
        }
        let sample = self.frame[self.frame_pos];
        self.frame_pos += 1;
        self.accumulate_meter(sample);
        Some(sample)
    }
}

impl Source for DspSource {
    fn current_frame_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> u16 {
        self.channels as u16
    }

    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn total_duration(&self) -> Option<Duration> {
        self.total_duration
    }

    fn try_seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        let millis = pos.as_millis().min(u64::MAX as u128 - 1) as u64;
        self.seek.store(millis + 1, Ordering::Release);
        self.finished.store(false, Ordering::Release);
        self.ring.flush();
        self.frame.fill(0.0);
        self.frame_pos = self.frame.len();
        Ok(())
    }
}

impl Drop for DspSource {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.producer.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;

    #[test]
    fn flat_tone_is_passthrough() {
        let mut tone = Tone::new(44100, 1);
        let input = [0.99f32, -0.99, 1.0, -1.0, 0.93, 0.5, -0.25];
        let mut buf = input;
        tone.process(&mut buf, 1);
        for (before, after) in input.iter().zip(buf.iter()) {
            assert!(
                (before - after).abs() < 1e-6,
                "flat tone changed sample: {before} -> {after}"
            );
        }
    }

    #[test]
    fn bass_boost_increases_low_frequency_energy() {
        let mut tone = Tone::new(44100, 1);
        tone.limiter.set_active(false);
        tone.params().set_bass(12.0);

        let n = 8192usize;
        let mut buf: Vec<f32> = (0..n)
            .map(|i| 0.01 * (2.0 * PI * 60.0 * i as f32 / 44100.0).sin())
            .collect();
        let before: f32 = (buf.iter().map(|s| s * s).sum::<f32>() / n as f32).sqrt();
        tone.process(&mut buf, 1);
        let tail = &buf[n / 2..];
        let after: f32 = (tail.iter().map(|s| s * s).sum::<f32>() / tail.len() as f32).sqrt();
        let ratio = after / before;
        assert!(ratio > 2.0, "bass boost ratio too small: {ratio}");
    }

    #[test]
    fn treble_boost_increases_high_frequency_energy() {
        let mut tone = Tone::new(44100, 1);
        tone.limiter.set_active(false);
        tone.params().set_treble(12.0);

        let n = 8192usize;
        let mut buf: Vec<f32> = (0..n)
            .map(|i| 0.01 * (2.0 * PI * 12000.0 * i as f32 / 44100.0).sin())
            .collect();
        let before: f32 = (buf.iter().map(|s| s * s).sum::<f32>() / n as f32).sqrt();
        tone.process(&mut buf, 1);
        let tail = &buf[n / 2..];
        let after: f32 = (tail.iter().map(|s| s * s).sum::<f32>() / tail.len() as f32).sqrt();
        let ratio = after / before;
        assert!(ratio > 2.0, "treble boost ratio too small: {ratio}");
    }

    #[test]
    fn tone_params_clamp_to_max() {
        let params = ToneParams::new();
        params.set_bass(99.0);
        params.set_treble(-99.0);
        assert!((params.bass_db() - TONE_MAX_DB).abs() < 1e-6);
        assert!((params.treble_db() + TONE_MAX_DB).abs() < 1e-6);
    }

    #[test]
    fn limiter_clamps_peaks() {
        {
            let mut lim = Limiter::new(44100, 1);
            let mut samples = [3.0f32];
            lim.process(&mut samples, 1);
            assert!(samples[0] <= LIMITER_THRESHOLD + 1e-5);
            assert!((samples[0] - LIMITER_THRESHOLD).abs() < 1e-5);
        }
        {
            let mut lim = Limiter::new(44100, 1);
            let mut samples = [0.1f32];
            lim.process(&mut samples, 1);
            assert!((samples[0] - 0.1).abs() < 1e-6);
        }
    }

    #[test]
    fn limiter_releases_over_time() {
        let mut lim = Limiter::new(44100, 1);
        let mut s = [3.0f32];
        lim.process(&mut s, 1);
        assert!(s[0] <= LIMITER_THRESHOLD + 1e-5);

        let mut acc = [0.5f32; 66000];
        lim.process(&mut acc, 1);
        let released = &acc[acc.len() / 2..];
        assert!(
            released.iter().all(|v| *v > 0.45),
            "released portion should pass through; min released={}",
            released.iter().copied().fold(f32::INFINITY, f32::min)
        );
    }

    #[test]
    fn sample_ring_roundtrip_and_flush() {
        let ring = SampleRing::new(8, 2);
        let frames = [1.0, -1.0, 2.0, -2.0, 3.0, -3.0];
        assert_eq!(ring.write_frames(&frames), 3);
        assert_eq!(ring.available_frames(), 3);

        let mut out = [0.0f32; 2];
        assert!(ring.read_frame(&mut out));
        assert_eq!(out, [1.0, -1.0]);

        ring.flush();
        assert_eq!(ring.available_frames(), 0);
        assert!(!ring.read_frame(&mut out));
    }

    /// Ждёт, пока продюсер декодирует весь клип в кольцевой буфер.
    ///
    /// Тестовый клип короче кольца, поэтому продюсер заполняет буфер целиком.
    /// Флаг `finished` при этом ещё не выставлен: продюсер узнаёт о конце
    /// клипа только на следующей попытке декодирования, а до неё он ждёт
    /// свободного места в кольце. Без ожидания «жаждущий» потребитель
    /// (`collect`) вычитывает буфер быстрее, чем продюсер его наполняет,
    /// и получает лишние нули вместо данных — тест становится плавающим.
    fn wait_for_clip(source: &DspSource, frames: usize) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while source.ring.available_frames() < frames && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn dsp_source_streams_samples_from_producer_thread() {
        let frames = 4000usize;
        let data: Vec<f32> = (0..frames * 2)
            .map(|i| 0.1 * ((i / 2) as f32 * 0.01).sin())
            .collect();
        let inner = rodio::buffer::SamplesBuffer::new(2, 44100, data.clone());
        let tone = Arc::new(Mutex::new(Tone::new(44100, 2)));
        let spectrum = Arc::new(SpectrumWindow::new(1024));
        let volume = Arc::new(AtomicU32::new(0.5f32.to_bits()));
        let balance = Arc::new(AtomicU32::new(0.0f32.to_bits()));
        let meter_l = Arc::new(AtomicU32::new(0));
        let meter_r = Arc::new(AtomicU32::new(0));

        let mut source = DspSource::new(
            inner,
            tone,
            Arc::clone(&spectrum),
            volume,
            balance,
            meter_l,
            meter_r,
        );
        wait_for_clip(&source, frames);
        // Читаем ровно длину клипа: `finished` продюсер выставит только после
        // того, как освободится место в кольце, поэтому `collect()` до конца
        // итератора добавил бы «тишину» underrun'а.
        let output: Vec<f32> = source.by_ref().take(data.len()).collect();
        assert_eq!(output.len(), data.len());
        for (before, after) in data.iter().zip(output.iter()) {
            assert!(
                (after - before * 0.5).abs() < 1e-6,
                "volume must be applied to the output frame: {before} -> {after}"
            );
        }
        assert!(spectrum.latest(256).iter().any(|s| *s != 0.0));
    }

    fn meter_after_playback(amplitude: f32, volume: f32) -> f32 {
        let sample_rate = 44100;
        let frames = 4000usize;
        let data: Vec<f32> = (0..frames * 2)
            .map(|i| amplitude * (i as f32 * 0.1).sin())
            .collect();
        let inner = rodio::buffer::SamplesBuffer::new(2, sample_rate, data);
        let tone = Arc::new(Mutex::new(Tone::new(sample_rate, 2)));
        let spectrum = Arc::new(SpectrumWindow::new(256));
        let volume_atom = Arc::new(AtomicU32::new(volume.to_bits()));
        let balance_atom = Arc::new(AtomicU32::new(0.0f32.to_bits()));
        let meter_l = Arc::new(AtomicU32::new(0));
        let meter_r = Arc::new(AtomicU32::new(0));
        let mut source = DspSource::new(
            inner,
            tone,
            spectrum,
            volume_atom,
            balance_atom,
            Arc::clone(&meter_l),
            meter_r,
        );
        wait_for_clip(&source, frames);
        let played = source.by_ref().take(frames * 2).count();
        assert_eq!(played, frames * 2);
        f32::from_bits(meter_l.load(Ordering::Relaxed))
    }

    #[test]
    fn vu_meter_follows_volume_and_stops_in_silence() {
        let full = meter_after_playback(1.0, 1.0);
        let mid = meter_after_playback(1.0, 0.7);
        let low = meter_after_playback(1.0, 0.4);
        let silent = meter_after_playback(1.0, 0.0);

        assert_eq!(silent, 0.0, "при нулевой громкости метр должен быть 0");
        assert!(full > mid && mid > low, "{full} {mid} {low}");
        assert!(low > 0.25, "метр слишком тихий на 0.4: {low}");
    }

    #[test]
    fn vu_meter_ignores_noise_below_gate() {
        assert_eq!(
            meter_after_playback(0.002, 1.0),
            0.0,
            "шум ниже порога не должен отклонять стрелку"
        );
    }
}
