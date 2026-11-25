//! Тембр-контроль (bass/treble) с линейным pre-gain.
//!
//! 1. **Bass** — низкочастотная полка (RBJ low shelf) на 100 Гц, ±12 дБ.
//! 2. **Treble** — высокочастотная полка (RBJ high shelf) на 10 кГц, ±12 дБ.
//!
//! Обе ручки живут в [`ToneParams`] (atomics, lock-free): UI пишет значения
//! без блокировок, а поток-продюсер читает их раз в блок и пересчитывает
//! коэффициенты только при изменении. При 0 дБ полки полностью обходятся,
//! поэтому нейтральный тембр не меняет сигнал.
//!
//! Чтобы поднятый тембр не клиппировал на полной шкале, вход ослабляется на
//! величину максимального усиления полок (с запасом [`PRE_GAIN_MARGIN_DB`]).
//! Это линейное масштабирование: оно не добавляет ни одной гармоники, в
//! отличие от прежнего `tanh`-лимитера, который был статической
//! нелинейностью на каждом пике. Плата — общий уровень тише на величину
//! буста; при нейтральном и отрицательном тембре pre-gain равен 1.0.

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

/// Запас по уровню под pre-gain, дБ.
///
/// Полки имеют ненулевой переходный процесс, поэтому ослабляем чуть больше
/// максимального статического усиления: 0.5 дБ гарантируют, что даже пик
/// полной шкалы после буста останется ниже 1.0.
const PRE_GAIN_MARGIN_DB: f32 = 0.5;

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

/// Постоянная времени сглаживания громкости и баланса, секунды.
///
/// Громкость применяется в audio callback; без сглаживания шаг ручки даёт
/// ступеньку в сигнале — «zipper noise». 3 мс убирают щелчки и при этом
/// не мешают ручке реагировать мгновенно. Заодно это фейд-ин в начале
/// трека: усилитель стартует с нуля и выходит на уровень за ~15 мс.
const VOLUME_RAMP_SEC: f32 = 0.003;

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
        self.bass_db.store(
            db.clamp(-TONE_MAX_DB, TONE_MAX_DB).to_bits(),
            Ordering::Release,
        );
    }

    #[inline]
    pub fn set_treble(&self, db: f32) {
        self.treble_db.store(
            db.clamp(-TONE_MAX_DB, TONE_MAX_DB).to_bits(),
            Ordering::Release,
        );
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

    /// Амплитудная АЧХ `|H|` на частоте `freq` — по коэффициентам, без прогона
    /// сигнала.
    ///
    /// Нужна, чтобы найти максимальное усиление полок и выбрать pre-gain.
    /// Считаем в f64: на 20 Гц при 44.1 кГц полюса стоят близко к единичной
    /// окружности, и f32-вычисления дают заметную ошибку.
    pub fn magnitude_at(&self, freq: f32, sample_rate: u32) -> f32 {
        if sample_rate == 0 || !freq.is_finite() || freq < 0.0 {
            return 1.0;
        }
        let w = 2.0 * std::f64::consts::PI * (freq as f64) / sample_rate as f64;
        let (sin1, cos1) = w.sin_cos();
        let (sin2, cos2) = (2.0 * w).sin_cos();
        let b0 = self.b0 as f64;
        let b1 = self.b1 as f64;
        let b2 = self.b2 as f64;
        let a1 = self.a1 as f64;
        let a2 = self.a2 as f64;
        // z^-1 = cos w − j sin w, z^-2 = cos 2w − j sin 2w.
        let num_re = b0 + b1 * cos1 + b2 * cos2;
        let num_im = -(b1 * sin1 + b2 * sin2);
        let den_re = 1.0 + a1 * cos1 + a2 * cos2;
        let den_im = -(a1 * sin1 + a2 * sin2);
        let num = (num_re * num_re + num_im * num_im).sqrt();
        let den = (den_re * den_re + den_im * den_im).sqrt();
        if den < 1e-12 { 0.0 } else { (num / den) as f32 }
    }
}

/// Один канал: низкочастотная и высокочастотная полки.
#[derive(Clone, Copy, Debug, Default)]
struct ChannelTone {
    low: Biquad,
    high: Biquad,
}

/// Тембр-контроль: две полки на канал + линейный pre-gain.
pub struct Tone {
    channels: Vec<ChannelTone>,
    params: Arc<ToneParams>,
    sample_rate: u32,
    channel_count: u32,
    /// Линейное ослабление входа под максимальный буст полок.
    pre_gain: f32,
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
            pre_gain: 1.0,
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
        // Заставляем пересчитать коэффициенты и pre-gain на ближайшем блоке.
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
        self.update_pre_gain();
    }

    /// Пересчитывает pre-gain по фактической АЧХ полок.
    ///
    /// Ищем максимальное усиление на сетке частот и ослабляем вход так, чтобы
    /// пик полной шкалы после буста остался ниже 1.0. Это линейная операция:
    /// форма сигнала не меняется, только уровень. При отрицательном тембре
    /// максимум ≤ 1.0, ослаблять нечего — pre-gain остаётся 1.0.
    fn update_pre_gain(&mut self) {
        let peak = self.peak_shelf_gain();
        self.pre_gain = if peak > 1.0 {
            10f32.powf(-PRE_GAIN_MARGIN_DB / 20.0) / peak
        } else {
            1.0
        };
    }

    /// Максимум `|H_low(f)| * |H_high(f)|` на логарифмической сетке 20 Гц …
    /// `min(Найквист, 20 кГц)`.
    fn peak_shelf_gain(&self) -> f32 {
        let Some(channel) = self.channels.first() else {
            return 1.0;
        };
        let top = (self.sample_rate as f32 / 2.0).clamp(20.0, 20_000.0);
        let ratio = top / 20.0;
        let steps = 256;
        let mut peak = 0.0f32;
        for i in 0..=steps {
            let t = i as f32 / steps as f32;
            let freq = 20.0 * ratio.powf(t);
            let gain = channel.low.magnitude_at(freq, self.sample_rate)
                * channel.high.magnitude_at(freq, self.sample_rate);
            peak = peak.max(gain);
        }
        peak.max(1.0)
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
        let pre_gain = self.pre_gain;
        for (ci, channel) in self.channels.iter_mut().enumerate() {
            let mut i = ci;
            while i < samples.len() {
                let sample = channel.low.process(samples[i] * pre_gain);
                samples[i] = channel.high.process(sample);
                i += ch;
            }
        }
    }

    pub fn reset(&mut self) {
        for channel in &mut self.channels {
            channel.low.reset();
            channel.high.reset();
        }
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
    /// Уровни каналов (регуляторы «СПРОИЗВЕДЕНИЕ» магнитофона «Нота-202»).
    /// Это отдельная пара ручек поверх общей громкости: ею балансируют каналы
    /// записи, не трогая VOL главного окна.
    left_level: Arc<AtomicU32>,
    right_level: Arc<AtomicU32>,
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
    /// Сглаженные усиления каналов (см. [`VOLUME_RAMP_SEC`]).
    gain_l: f32,
    gain_r: f32,
    gain_coeff: f32,
}

/// Громкость, баланс и уровни каналов → независимые усиления левого и правого
/// канала.
///
/// Баланс сводит каналы к одному (как регулятор BALANCE главного окна), а
/// уровни каналов «Ноты» ослабляют каждый канал отдельно: 1.0 — полная
/// громкость, 0.0 — канал молчит.
fn channel_gains(volume: f32, balance: f32, left_level: f32, right_level: f32) -> (f32, f32) {
    let volume = volume.clamp(0.0, 1.0);
    let balance = balance.clamp(-1.0, 1.0);
    let (left, right) = if balance < 0.0 {
        (volume, volume * (1.0 + balance))
    } else {
        (volume * (1.0 - balance), volume)
    };
    (
        left * left_level.clamp(0.0, 1.0),
        right * right_level.clamp(0.0, 1.0),
    )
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
        left_level: Arc<AtomicU32>,
        right_level: Arc<AtomicU32>,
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

        let gain_coeff = 1.0 - (-1.0 / (sample_rate as f32 * VOLUME_RAMP_SEC)).exp();

        Self {
            ring,
            finished,
            seek,
            stop,
            producer,
            volume,
            balance,
            left_level,
            right_level,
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
            gain_l: 0.0,
            gain_r: 0.0,
            gain_coeff,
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
    /// буфера звуковой карты (~10–20 мс). Усиление сглаживается по кадрам,
    /// чтобы шаг ручки не давал ступеньку (щелчок) в сигнале.
    fn apply_mix_frame(&mut self) {
        let volume = f32::from_bits(self.volume.load(Ordering::Relaxed));
        let balance = f32::from_bits(self.balance.load(Ordering::Relaxed));
        let left_level = f32::from_bits(self.left_level.load(Ordering::Relaxed));
        let right_level = f32::from_bits(self.right_level.load(Ordering::Relaxed));
        let (target_l, target_r) = channel_gains(volume, balance, left_level, right_level);
        self.gain_l += (target_l - self.gain_l) * self.gain_coeff;
        self.gain_r += (target_r - self.gain_r) * self.gain_coeff;
        if let Some(left) = self.frame.first_mut() {
            *left *= self.gain_l;
        }
        if self.channels > 1
            && let Some(right) = self.frame.get_mut(1)
        {
            *right *= self.gain_r;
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
            let got = self.ring.read_frame(&mut self.frame);
            if !got {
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

    /// `magnitude_at` должен совпадать с номиналом полки: +12 дБ — это ×3.98
    /// на плато, −12 дБ — ×0.251, а тождественный фильтр — ровно 1.0.
    #[test]
    fn biquad_magnitude_matches_shelf_response() {
        let identity = Biquad::new().magnitude_at(1000.0, 44100);
        assert!((identity - 1.0).abs() < 1e-6, "identity = {identity}");

        let mut shelf = Biquad::new();
        shelf.set_low_shelf(BASS_FREQ_HZ, 44100, 12.0);
        let boost = shelf.magnitude_at(20.0, 44100);
        assert!((boost - 3.98).abs() < 0.1, "boost = {boost}");

        shelf.set_low_shelf(BASS_FREQ_HZ, 44100, -12.0);
        let cut = shelf.magnitude_at(20.0, 44100);
        assert!((cut - 0.251).abs() < 0.02, "cut = {cut}");

        // Высокочастотная полка: плато на верхнем краю.
        shelf.set_high_shelf(TREBLE_FREQ_HZ, 44100, 12.0);
        let treble = shelf.magnitude_at(19_000.0, 44100);
        assert!((treble - 3.98).abs() < 0.2, "treble = {treble}");
    }

    /// Отрицательный тембр только ослабляет сигнал в полосе, поэтому
    /// pre-gain не нужен и обязан остаться единицей.
    #[test]
    fn pre_gain_is_unity_for_cuts() {
        let mut tone = Tone::new(44100, 2);
        tone.params().set_bass(-12.0);
        tone.params().set_treble(-12.0);
        let mut buf = [0.0f32; 8];
        tone.process(&mut buf, 2);
        assert!(
            (tone.pre_gain - 1.0).abs() < 1e-6,
            "pre_gain = {}",
            tone.pre_gain
        );
    }

    /// +12 дБ буста — это ×3.98; pre-gain с запасом 0.5 дБ должен быть около
    /// 0.237, то есть чуть меньше 1/3.98.
    #[test]
    fn pre_gain_compensates_max_boost() {
        let mut tone = Tone::new(44100, 2);
        tone.params().set_bass(12.0);
        let mut buf = [0.0f32; 8];
        tone.process(&mut buf, 2);
        assert!(
            tone.pre_gain > 0.2 && tone.pre_gain < 0.25,
            "pre_gain = {}",
            tone.pre_gain
        );
    }

    /// Главное свойство замены лимитера: синус полной шкалы с максимальным
    /// бустом обеих полок не выходит за 1.0, и это достигается линейно.
    #[test]
    fn full_scale_sine_with_max_boost_does_not_clip() {
        let mut tone = Tone::new(44100, 1);
        tone.params().set_bass(12.0);
        tone.params().set_treble(12.0);

        let n = 44100usize;
        let mut buf: Vec<f32> = (0..n)
            .map(|i| (2.0 * PI * 40.0 * i as f32 / 44100.0).sin())
            .collect();
        tone.process(&mut buf, 1);

        let peak = buf[n / 2..].iter().fold(0.0f32, |acc, s| acc.max(s.abs()));
        assert!(peak <= 1.0, "peak {peak} exceeds full scale");
        assert!(
            peak > 0.5,
            "pre-gain must not silence the signal: peak {peak}"
        );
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
        let left_level = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        let right_level = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        let meter_l = Arc::new(AtomicU32::new(0));
        let meter_r = Arc::new(AtomicU32::new(0));

        let mut source = DspSource::new(
            inner,
            tone,
            Arc::clone(&spectrum),
            volume,
            balance,
            left_level,
            right_level,
            meter_l,
            meter_r,
        );
        wait_for_clip(&source, frames);
        // Читаем ровно длину клипа: `finished` продюсер выставит только после
        // того, как освободится место в кольце, поэтому `collect()` до конца
        // итератора добавил бы «тишину» underrun'а.
        let output: Vec<f32> = source.by_ref().take(data.len()).collect();
        assert_eq!(output.len(), data.len());
        // Первые ~15 мс — плавный фейд-ин (защита от щелчка на старте),
        // поэтому сравниваем установившийся участок.
        let skip_samples = 2_000 * 2;
        for (before, after) in data.iter().zip(output.iter()).skip(skip_samples) {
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
        let left_atom = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        let right_atom = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        let meter_l = Arc::new(AtomicU32::new(0));
        let meter_r = Arc::new(AtomicU32::new(0));
        let mut source = DspSource::new(
            inner,
            tone,
            spectrum,
            volume_atom,
            balance_atom,
            left_atom,
            right_atom,
            Arc::clone(&meter_l),
            meter_r,
        );
        wait_for_clip(&source, frames);
        let played = source.by_ref().take(frames * 2).count();
        assert_eq!(played, frames * 2);
        f32::from_bits(meter_l.load(Ordering::Relaxed))
    }

    #[test]
    fn channel_levels_scale_each_side_independently() {
        // Уровни 1.0 ничего не меняют: тракт прежний.
        assert_eq!(channel_gains(0.8, 0.0, 1.0, 1.0), (0.8, 0.8));
        // Левый канал приглушён — правый не тронут.
        let (left, right) = channel_gains(0.8, 0.0, 0.5, 1.0);
        assert!((left - 0.4).abs() < 1e-6 && (right - 0.8).abs() < 1e-6);
        // Ноль — канал молчит, второй продолжает играть.
        let (left, right) = channel_gains(0.8, 0.0, 0.0, 1.0);
        assert_eq!(left, 0.0);
        assert!((right - 0.8).abs() < 1e-6);
        // Баланс и уровень канала перемножаются: вправо — левый уже ослаблен.
        let (left, right) = channel_gains(1.0, 0.5, 0.5, 1.0);
        assert!((left - 0.25).abs() < 1e-6 && (right - 1.0).abs() < 1e-6);
        // Уровни зажаты в 0..1, суммарное усиление не превышает громкость.
        let (left, right) = channel_gains(0.5, 0.0, 7.0, -3.0);
        assert_eq!((left, right), (0.5, 0.0));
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
