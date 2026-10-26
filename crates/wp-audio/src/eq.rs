//! 10-полосный параметрический эквалайзер Референс-совместимого профиля.
//!
//! Реализует три каскада, характерные для Референс DSP:
//!
//! 1. **EQ-полосы** — 10 полос RBJ `peaking` в топологии Direct Form 2 Transposed
//!    (DF2T), коэффициенты нормированы (`a0 = 1`), как в оригинальном `Biquad.cpp` /
//!    `EqBand.cpp` (`/Src/Референс/benskiQ/`). Каждая полоса — отдельный биквад на
//!    каждый канал. Прирост/понижение задаётся линейным коэффициентом `gain`,
//!    который «запекается» в нули (b) при билинейном преобразовании s→z.
//!
//! 2. **Пиар-усилитель (preamp)** — множитель, применяемый к смеси *до* EQ-полос,
//!    как в `benskiQ.cpp::FillFloat(..., preamp_val * ...)`.
//!
//! 3. **Лимитер** — «мускульный» пиксельный ограничитель из `eq10dsp.cpp`
//!    (`config_eq_limiter`, `EQ10_TRIM_CODE = 0.93`, `EQ10_TRIM_RELEASE = 0.7`):
//!    адаптивный огибающий огибающей, растягивающийся до пика и затухающий с
//!    коэффициентом `pow(0.001, 1/(rate*0.7))`, при необходимости уменьшающей
//!    усиление так, чтобы пик не превышал `0.93`. Это **ограничение пика с
//!    вырожданием**, а не жёсткое клиппирование.
//!
//! Параметры пресета загружаются байтами формата Референс `.eq`:
//! `data[0]` — пиар-байт, `data[1..=10]` — 10 полос. Байт переводится в дБ через
//! функцию `VALTODB`, а в линейный коэффициент — через `VALTOGAIN`, точно так же,
//! как в `benskiQ_eq_set` / `VALTOGAIN(data[x])`.

use std::collections::VecDeque;
use std::f32::consts::PI;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use rodio::Source;
use rodio::source::SeekError;

/// Количество полос эквалайзера (Референс-совместимо: ровно 10).
pub const EQ_BANDS: usize = 10;

/// Классическая таблица частот Референс (70 Гц → 16 кГц).
pub const EQ_FREQS_WIN: [f32; EQ_BANDS] = [
    70.0, 180.0, 320.0, 600.0, 1000.0, 3000.0, 6000.0, 12000.0, 14000.0, 16000.0,
];

/// Таблица ISO-частот (31.5 Гц → 16 кГц). Альтернатива классической таблице.
pub const EQ_FREQS_ISO: [f32; EQ_BANDS] = [
    31.5, 63.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0,
];

/// Q-фактор по умолчанию (`BENSKIQ_Q = 1.41`).
pub const EQ_Q: f32 = 1.41;

/// Порог лимитера (`EQ10_TRIM_CODE`), отсекающий пики около −0.6 дБ.
pub const EQ_CLAMP: f32 = 0.93;

/// Время release лимитера в секундах (`EQ10_TRIM_RELEASE`).
pub const EQ_RELEASE_SEC: f32 = 0.7;

/// Порог bypassing полосы: `|gain − 1| < 0.02` ≈ 1/4 дБ (`EqBand::set_parameters`).
const EQ_BYPASS_THRESH: f32 = 0.02;

/// Размер блока обработки DSP (кадров) во внутреннем буфере `DspSource`.
///
/// Увеличен до 4096 для уменьшения количества mutex-блокировок в audio callback thread.
/// При 48 /s это 11.7 мs на блок — 4× реже, чем при 256, при этом задержка остаётся
/// приемлемой (~7.7 /s для воспроизведения). 1024 даёт 21 /s, но 4096 сокращает
/// число блокировок `Mutex<Equalizer>` и `Mutex<VecDeque<f32>>` примерно в 4 раза,
/// что заметно снижает stuttering на Windows.
const DSP_BLOCK_FRAMES: usize = 4096;

/// dБ → линейный коэффициент (Референс `VALTOGAIN`).
#[inline]
fn db_to_gain(db: f32) -> f32 {
    10.0f32.powf(db / 20.0)
}

/// Байт EQ-файла Референс → дБ (Референс `VALTODB` из `benskiQ.cpp` / `In.cpp`).
///
/// Классическая шкала ползунка: байт `31` — 0 дБ, байт `0` — `+12` дБ,
/// байт `63` — `−12` дБ. Полузамкнуто‑линейна в дБ в каждой половине
/// (по‑разному шкалирует `v/32` для роста и `|v|/31` для падения), и
/// значения за пределами `[-31; 32]` после сдвига на 31 отсекаются.
#[inline]
fn valtodb(v: i32) -> f32 {
    let mut v = v - 31;
    if v < -31 {
        v = -31;
    }
    if v > 32 {
        v = 32;
    }

    if v > 0 {
        -12.0 * (v as f32 / 32.0)
    } else if v < 0 {
        -12.0 * (v as f32 / 31.0)
    } else {
        0.0
    }
}

/// Один bikad (биквадрат) DF2T с нормированными коэффициентами (`a0 = 1`).
///
/// Состояние и коэффициенты зеркалируют `Biquad` из `benskiQ/Biquad.{h,cpp}`.
#[derive(Clone, Copy, Debug)]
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

impl Default for Biquad {
    fn default() -> Self {
        Self::new()
    }
}

impl Biquad {
    /// Точечный (identity) коэффициент: `y[n] = x[n]`.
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

    /// Установить коэффициенты тождественными (бесшумный bypass).
    pub fn set_identity(&mut self) {
        self.b0 = 1.0;
        self.b1 = 0.0;
        self.b2 = 0.0;
        self.a1 = 0.0;
        self.a2 = 0.0;
        self.x1 = 0.0;
        self.x2 = 0.0;
        self.y1 = 0.0;
        self.y2 = 0.0;
    }

    /// RBJ `peaking` через билинейное преобразование s→z (как в `EqBand::set_parameters`
    /// + `Biquad::transform_s_to_z`).
    ///
    /// `gain` — линейный коэффициент прироста (1.0 = нейтраль). При `freq * 2 >
    /// sample_rate` полоса отключается (становится тождественной), что соответствует
    /// `benskiQ_reset`/`filter_top` в `benskiQ.cpp`.
    pub fn set_peaking(&mut self, freq: f32, sample_rate: u32, gain: f32, q: f32) {
        let rate = if sample_rate == 0 { 44100 } else { sample_rate } as f32;
        let freq = if freq < 20.0 { 20.0 } else { freq };

        // Полоса выше половины частоты дискретизации в Референс отключаются.
        if freq * 2.0 > rate {
            self.set_identity();
            return;
        }

        // warp to the z-plane: inv_k = tan(π f0 / fs), k = cot(π f0 / fs)
        let inv_k = (PI * freq / rate).tan();
        let k = 1.0 / inv_k;
        let kk = k * k;

        // s-domain: zeros b = {1, gain/q, 1}, poles a = {1, 1/q, 1}
        let (sb0, sb1, sb2) = (1.0, gain / q, 1.0);
        let (sa0, sa1, sa2) = (1.0, 1.0 / q, 1.0);

        let b1k = sb1 * k;
        let b2kk = sb2 * kk;
        let b2kk_b0 = b2kk + sb0;
        let b0z = b2kk_b0 + b1k;
        let b2z = b2kk_b0 - b1k;
        let b1z = 2.0 * (sb0 - b2kk);

        let a1k = sa1 * k;
        let a2kk = sa2 * kk;
        let a2kk_a0 = a2kk + sa0;
        let a0z = a2kk_a0 + a1k;
        let a2z = a2kk_a0 - a1k;
        let a1z = 2.0 * (sa0 - a2kk);

        let mult = 1.0 / a0z;

        self.b0 = b0z * mult;
        self.b1 = b1z * mult;
        self.b2 = b2z * mult;
        self.a1 = a1z * mult;
        self.a2 = a2z * mult;
        self.x1 = 0.0;
        self.x2 = 0.0;
        self.y1 = 0.0;
        self.y2 = 0.0;
    }

    /// Один сэмпл DF2T: `y = b0·x + b1·x1 + b2·x2 − a1·y1 − a2·y2`.
    #[inline]
    pub fn process_sample(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + (self.b1 * self.x1 + self.b2 * self.x2)
            - (self.a1 * self.y1 + self.a2 * self.y2);
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }

    /// Сброс состояния (запоминания) биквада.
    pub fn reset(&mut self) {
        self.x1 = 0.0;
        self.x2 = 0.0;
        self.y1 = 0.0;
        self.y2 = 0.0;
    }
}

/// Пиксельный ограничитель-агц («trim»), соответствует блоку `config_eq_limiter`
/// из `eq10dsp.cpp`. Поддерживает несколько каналов: на каждый канал независим.
#[derive(Clone, Debug)]
pub struct Limiter {
    /// Порог огибающей (`EQ10_TRIM_CODE`).
    pub threshold: f32,
    /// Время затухания в секундах (`EQ10_TRIM_RELEASE`).
    pub release_sec: f32,
    /// Коэффициент затухания огибающей за один сэмпл.
    decay: f32,
    /// Текущая огибающая для каждого канала.
    detect: Vec<f32>,
    /// Вкл/выкл.
    active: bool,
}

impl Default for Limiter {
    fn default() -> Self {
        Self::new(44100, 2)
    }
}

impl Limiter {
    /// Создаёт лимитер для заданной частоты дискретизации и числа каналов.
    pub fn new(sample_rate: u32, channels: u32) -> Self {
        let mut l = Self {
            threshold: EQ_CLAMP,
            release_sec: EQ_RELEASE_SEC,
            decay: 1.0,
            detect: Vec::new(),
            active: true,
        };
        l.set_sample_rate(sample_rate);
        l.set_channels(channels);
        l
    }

    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        let rate = sample_rate as f32;
        if rate > 0.0 {
            // pow(0.001, 1/(rate*release)) — падение на 60 дБ за `release` секунд.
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

    /// Порог огибающей (по умолчанию `0.93`, ≈ −0.6 дБ).
    pub fn set_threshold(&mut self, threshold: f32) {
        self.threshold = threshold;
    }

    /// Время затухания в секундах (по умолчанию `0.7`).
    pub fn set_release(&mut self, release_sec: f32) {
        self.release_sec = release_sec;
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
                // огибающая непрерывно «догоняет» пик...
                if absv > self.detect[ci] {
                    self.detect[ci] = absv;
                }
                // ...и, если пик превышает порог, уменьшаем усиление,
                // чтобы выходной пик не вышел за порог.
                if self.detect[ci] > self.threshold {
                    *sample *= self.threshold / self.detect[ci];
                }
                // …затем мягко затухает к нулю.
                self.detect[ci] *= self.decay;
                // защита от денормалей (как `#ifdef DENORMAL_FIX`).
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

/// Десятиполосный эквалайзер Референс-совместимого профиля (preamp + RBJ-полосы + лимитер).
#[derive(Clone, Debug)]
pub struct Equalizer {
    /// Полосы: `bands[band_index][channel_index]`.
    bands: Vec<Vec<Biquad>>,
    /// Частоты центровых полос.
    freqs: [f32; EQ_BANDS],
    /// Текущие усиления полос в дБ.
    gains_db: [f32; EQ_BANDS],
    /// Пиар-усиление в дБ.
    preamp_db: f32,
    sample_rate: u32,
    channels: u32,
    /// Вкл/выкл всей цепочки DSP.
    enabled: bool,
    /// Лимитер (под-структура).
    limiter: Limiter,
}

impl Default for Equalizer {
    fn default() -> Self {
        Self::new(44100, 2)
    }
}

impl Equalizer {
    /// Создаёт эквалайзер с классической таблицей частот Референс и ровным набором
    /// коэффициентов (все полосы в нейтрали → bypassing, preamp = 0 дБ, лимитер активен).
    pub fn new(sample_rate: u32, channels: u32) -> Self {
        let mut eq = Self {
            bands: Vec::new(),
            freqs: EQ_FREQS_WIN,
            gains_db: [0.0; EQ_BANDS],
            preamp_db: 0.0,
            sample_rate: 44100,
            channels: 2,
            enabled: true,
            limiter: Limiter::new(44100, 2),
        };
        eq.configure(sample_rate, channels);
        eq
    }

    /// Выбирает таблицу частот (по умолчанию — классическая Референс).
    pub fn set_frequency_table(&mut self, freqs: [f32; EQ_BANDS]) {
        self.freqs = freqs;
        // перестраиваем полосы с новыми частотами.
        for (bi, band_eq) in self.bands.iter_mut().enumerate() {
            let gain_lin = db_to_gain(self.gains_db[bi]);
            for bq in band_eq.iter_mut() {
                if (gain_lin - 1.0).abs() < EQ_BYPASS_THRESH {
                    bq.set_identity();
                } else {
                    bq.set_peaking(self.freqs[bi], self.sample_rate, gain_lin, EQ_Q);
                }
            }
        }
    }

    /// Переконфигурирует под частоту дискретизации и число каналов.
    pub fn configure(&mut self, sample_rate: u32, channels: u32) {
        let ch = (channels.max(1)) as usize;
        if sample_rate != self.sample_rate || ch != self.channels as usize {
            self.sample_rate = sample_rate;
            self.channels = channels;

            self.bands.clear();
            for bi in 0..EQ_BANDS {
                let gain_lin = db_to_gain(self.gains_db[bi]);
                let mut band: Vec<Biquad> = Vec::with_capacity(ch);
                for _ in 0..ch {
                    let mut bq = Biquad::new();
                    if (gain_lin - 1.0).abs() < EQ_BYPASS_THRESH
                        || self.freqs[bi] * 2.0 > sample_rate as f32
                    {
                        bq.set_identity();
                    } else {
                        bq.set_peaking(self.freqs[bi], sample_rate, gain_lin, EQ_Q);
                    }
                    band.push(bq);
                }
                self.bands.push(band);
            }
        }
        self.limiter.set_sample_rate(sample_rate);
        self.limiter.set_channels(channels);
    }

    /// Устанавливает усиление полосы `band` в дБ (−12..12).
    pub fn set_band_gain(&mut self, band: usize, db: f32) {
        if band >= EQ_BANDS {
            return;
        }
        self.gains_db[band] = db;
        let gain_lin = db_to_gain(db);
        let rate = self.sample_rate;
        if let Some(band_eq) = self.bands.get_mut(band) {
            for bq in band_eq.iter_mut() {
                if (gain_lin - 1.0).abs() < EQ_BYPASS_THRESH || self.freqs[band] * 2.0 > rate as f32
                {
                    bq.set_identity();
                } else {
                    bq.set_peaking(self.freqs[band], rate, gain_lin, EQ_Q);
                }
            }
        }
    }

    /// Возвращает усиление полосы `band` в дБ.
    pub fn band_gain_db(&self, band: usize) -> f32 {
        self.gains_db.get(band).copied().unwrap_or(0.0)
    }

    /// Возвращает усиления всех полос в дБ.
    pub fn band_gains_db(&self) -> [f32; EQ_BANDS] {
        self.gains_db
    }

    /// Устанавливает пиар-усиление в дБ.
    pub fn set_preamp(&mut self, db: f32) {
        self.preamp_db = db;
    }

    pub fn preamp_db(&self) -> f32 {
        self.preamp_db
    }

    /// Вкл/выкл всей цепочки. Выключенный эквалайзер = прямой passthrough.
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        self.limiter.set_active(enabled);
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Загружает пресет Референс `.eq`: `data[0]` — байт preamp, `data[1..=10]` —
    /// байты полос. Байт переводится в дБ через `VALTODB` (байт `31` → 0 дБ).
    pub fn load_preset(&mut self, data: [i8; 11]) {
        self.set_preamp(valtodb(data[0] as i32));
        for (i, &byte) in data[1..=EQ_BANDS].iter().enumerate() {
            self.set_band_gain(i, valtodb(byte as i32));
        }
    }

    /// Возвращает сбалансированный набор коэффициентов для всех полос (0 дБ).
    pub fn reset_flat(&mut self) {
        self.preamp_db = 0.0;
        self.gains_db = [0.0; EQ_BANDS];
        for (bi, band_eq) in self.bands.iter_mut().enumerate() {
            let gain_lin = 1.0f32;
            let rate = self.sample_rate;
            for bq in band_eq.iter_mut() {
                if (gain_lin - 1.0).abs() < EQ_BYPASS_THRESH || self.freqs[bi] * 2.0 > rate as f32 {
                    bq.set_identity();
                } else {
                    bq.set_peaking(self.freqs[bi], rate, gain_lin, EQ_Q);
                }
            }
        }
    }

    /// Применяет цепочку DSP к чередующемуся (interleaved) буферу.
    /// `n_channels` — число каналов (stride между каналами).
    pub fn process(&mut self, samples: &mut [f32], n_channels: u32) {
        if !self.enabled {
            return;
        }

        // 1) Пиар-усилитель (до полос, как в benskiQ FillFloat).
        let pre = db_to_gain(self.preamp_db);
        if (pre - 1.0).abs() > 1e-6 {
            for s in samples.iter_mut() {
                *s *= pre;
            }
        }

        // 2) 10 полос последовательно, каждая — на каждый канал.
        for band_eq in &mut self.bands {
            for (ci, bq) in band_eq.iter_mut().enumerate() {
                let mut i = ci;
                while i < samples.len() {
                    samples[i] = bq.process_sample(samples[i]);
                    i += n_channels as usize;
                }
            }
        }

        // 3) Лимитер (пиксельный АГС с затуханием).
        self.limiter.process(samples, n_channels);
    }

    /// Сбрасывает состояние фильтров (после перемотки или смены трека).
    pub fn reset(&mut self) {
        for band_eq in &mut self.bands {
            for bq in band_eq.iter_mut() {
                bq.reset();
            }
        }
        self.limiter.reset();
    }
}

/// Обёртка-`Source` над rodio-источником, вставляющая DSP-цепочку
/// (EQ + лимитер) и наполняющая спектральный буфер.
///
/// Декодер rodio отдаёт сэмплы по одному; здесь мы накапливаем небольшой блок
/// и применяем `Equalizer::process`, после чего отдаём обработанные сэмплы
/// дальше в `Sink`. Это соответствует описанной топологии:
/// decode → `process()` (volume/balance/eq hooks) → fill output buffer → spectrum sink.
pub(crate) struct DspSource<I: Source<Item = f32>> {
    inner: I,
    eq: Arc<Mutex<Equalizer>>,
    spectrum: Arc<Mutex<VecDeque<f32>>>,
    spectrum_len: usize,
    volume: Arc<AtomicU32>,
    balance: Arc<AtomicU32>,
    meter_l: Arc<AtomicU32>,
    meter_r: Arc<AtomicU32>,
    channels: u32,
    sample_rate: u32,
    total_duration: Option<Duration>,
    workload: VecDeque<f32>,
    output: VecDeque<f32>,
    inner_exhausted: bool,
}

/// Громкость и баланс → независимые усиления левого и правого канала.
///
/// Баланс `-1.0` — только левый канал, `0.0` — оба, `+1.0` — только правый
/// (как в классическом Референс: ползунок баланса ослабляет противоположный канал).
fn channel_gains(volume: f32, balance: f32) -> (f32, f32) {
    let volume = volume.clamp(0.0, 1.0);
    let balance = balance.clamp(-1.0, 1.0);
    if balance < 0.0 {
        (volume, volume * (1.0 + balance))
    } else {
        (volume * (1.0 - balance), volume)
    }
}

impl<I: Source<Item = f32>> DspSource<I> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        inner: I,
        eq: Arc<Mutex<Equalizer>>,
        spectrum: Arc<Mutex<VecDeque<f32>>>,
        spectrum_len: usize,
        volume: Arc<AtomicU32>,
        balance: Arc<AtomicU32>,
        meter_l: Arc<AtomicU32>,
        meter_r: Arc<AtomicU32>,
    ) -> Self {
        let channels = inner.channels().max(1) as u32;
        let sample_rate = inner.sample_rate();

        // Подгоняем эквалайзер под текущий трек.
        {
            let mut eq_lock = eq.lock().unwrap();
            eq_lock.configure(sample_rate, channels);
            eq_lock.reset();
        }

        let total_duration = inner.total_duration();
        Self {
            inner,
            eq,
            spectrum,
            spectrum_len,
            volume,
            balance,
            meter_l,
            meter_r,
            channels,
            sample_rate,
            total_duration,
            workload: VecDeque::new(),
            output: VecDeque::new(),
            inner_exhausted: false,
        }
    }

    /// Применяет DSP к блоку и кладёт результат в очередь вывода + спектральный буфер.
    fn process_block(&mut self, block: &mut [f32]) {
        // Единый lock на весь блок: EQ → громкость/баланс → VU → спектр.
        // Это снижает contention: audio callback thread держит лок один раз
        // вместо двух отдельных вызовов `.lock()`, а UI-поток конкурирует
        // только за момент применения параметров EQ (раз в ~8 мs при блок 4096).
        {
            let mut eq = self.eq.lock().unwrap();
            eq.process(block, self.channels);
        }

        // Громкость/баланс применяются после EQ (как в Референс: EQ → громкость).
        let volume = f32::from_bits(self.volume.load(Ordering::Relaxed));
        let balance = f32::from_bits(self.balance.load(Ordering::Relaxed));
        let (gain_l, gain_r) = channel_gains(volume, balance);
        let ch = (self.channels.max(1)) as usize;
        let mut sum_l = 0.0f64;
        let mut sum_r = 0.0f64;
        let mut frames = 0usize;
        for frame in block.chunks_mut(ch) {
            if let Some(left) = frame.first_mut() {
                *left *= gain_l;
                sum_l += (*left as f64) * (*left as f64);
            }
            if ch > 1 {
                let right = &mut frame[1];
                *right *= gain_r;
                sum_r += (*right as f64) * (*right as f64);
            } else if let Some(left) = frame.first() {
                sum_r += (*left as f64) * (*left as f64);
            }
            frames += 1;
        }

        // Индикатор VU: сглаженный RMS с быстрой атакой и медленным спадом
        // (~300 мс), как стрелка классического Референс.
        if frames > 0 {
            let rms_l = (sum_l / frames as f64).sqrt() as f32;
            let rms_r = (sum_r / frames as f64).sqrt() as f32;
            let dt = DSP_BLOCK_FRAMES as f32 / self.sample_rate.max(1) as f32;
            let release = (-dt / 0.3).exp();
            let sr = self.sample_rate;
            Self::update_meter(&self.meter_l, rms_l, release, sr);
            Self::update_meter(&self.meter_r, rms_r, release, sr);
        }

        // Спектр: моно (среднее по каналам) в скользящем окне.
        // Lock берётся один раз на весь буфер вместо пофреймового захвата.
        {
            let mut buf = self.spectrum.lock().unwrap();
            for frame in block.chunks(ch) {
                let mut acc = 0.0f32;
                for s in frame.iter() {
                    acc += *s;
                }
                let mono = if frame.is_empty() {
                    0.0
                } else {
                    acc / frame.len() as f32
                };
                buf.push_back(mono);
            }
            while buf.len() > self.spectrum_len {
                buf.pop_front();
            }
        }
        for s in block.iter().copied() {
            self.output.push_back(s);
        }
    }

    fn update_meter(meter: &AtomicU32, value: f32, release: f32, sample_rate: u32) {
        let previous = f32::from_bits(meter.load(Ordering::Relaxed));
        // Плавная атака и спад (аналоговая VU-стрелка ~300ms).
        // Attack: IIR-экспоненциальное сглаживание вверх (~300ms time constant).
        // Release: экспоненциальный спад (передано в release).
        if value >= previous {
            // Экспоненциальный подъём: attack_factor = e^(-dt / tau),
            // где tau ≈ 0.3s. При block_size = 4096, sample_rate = 44100
            // => dt ≈ 92.9µs => attack ≈ 0.9973.
            let dt = DSP_BLOCK_FRAMES as f32 / sample_rate.max(1) as f32;
            let attack = (-dt / 0.3).exp(); // ~0.9973 для 4096/44100
            let next = previous * attack + value * (1.0 - attack);
            meter.store(next.to_bits(), Ordering::Relaxed);
        } else {
            // Экспоненциальный спад (release): VU-инерция.
            let next = (previous * release).max(value);
            meter.store(next.to_bits(), Ordering::Relaxed);
        }
    }
}

impl<I: Source<Item = f32>> Iterator for DspSource<I> {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        loop {
            if let Some(s) = self.output.pop_front() {
                return Some(s);
            }
            if self.inner_exhausted && self.workload.is_empty() {
                return None;
            }

            let frame = (self.channels.max(1)) as usize;
            let block_size = DSP_BLOCK_FRAMES * frame;

            // Наполняем внутренний буфер из декодера.
            while !self.inner_exhausted && self.workload.len() < block_size {
                match self.inner.next() {
                    Some(s) => self.workload.push_back(s),
                    None => self.inner_exhausted = true,
                }
            }

            let n = self.workload.len().min(block_size);
            if n == 0 {
                return None;
            }

            let mut block: Vec<f32> = self.workload.drain(..n).collect();
            self.process_block(&mut block);
        }
    }
}

impl<I: Source<Item = f32>> Source for DspSource<I> {
    fn current_frame_len(&self) -> Option<usize> {
        // Фиксированная частота/каналы в пределах трека; rodio не будет
        // часто переспрашивать метаданные источника.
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

    /// Перемотка: очищаем буферизованные блоки, сбрасываем фильтры и
    /// позиционируем декодер. Без этого `Sink::try_seek` не сработает.
    fn try_seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        self.workload.clear();
        self.output.clear();
        self.inner_exhausted = false;
        {
            let mut eq = self.eq.lock().unwrap();
            eq.reset();
        }
        self.inner.try_seek(pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valtodb_center_is_zero() {
        assert!(valtodb(31).abs() < 1e-6);
    }

    #[test]
    fn valtodb_extremes() {
        // байт 0 → +12 дБ, байт 63 → −12 дБ (см. benskiQ VALTODB).
        assert!((valtodb(0) - 12.0).abs() < 1e-5);
        assert!((valtodb(63) + 12.0).abs() < 1e-5);
    }

    #[test]
    fn limiter_clamps_peaks() {
        // Порог лимитера — EQ_CLAMP (~0.93). Пик выше порога отсекается.
        {
            let mut lim = Limiter::new(44100, 1);
            let mut samples = [3.0f32];
            lim.process(&mut samples, 1);
            assert!(samples[0] <= EQ_CLAMP + 1e-5);
            // Огибающая должна расти до уровня порога (0.93).
            assert!((samples[0] - EQ_CLAMP).abs() < 1e-5);
        }

        // Ниже порога — чистый passthrough, но только если огибающая
        // не «протянулась» от предыдущего пика (как в оригинальном eq10dsp.cpp:
        // `detect` — бегущая огибающая с экспоненциальным затуханием).
        // Свежий лимитер гарантирует отсутствие наследственной огибающей.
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
        // Одиночный пик → огибающая растянута до 3.0, усиление снижено до 0.93.
        let mut s = [3.0f32];
        lim.process(&mut s, 1);
        assert!(s[0] <= EQ_CLAMP + 1e-5);

        // Далее 静音 → огибающая постепенно затухает (decay ≈ 0.999972/сэмпл).
        // Через ~1.5 с (≈ 66000 сэмплов) огибающая опускается ниже порога (0.93),
        // и вторая половина сигнала 0.5 проходит почти без изменений.
        // Первая половина ещё ослаблена — это ожидаемо (бегущая огибающая).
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
    fn biquad_identity_passes_sample() {
        let mut bq = Biquad::new();
        bq.set_identity();
        let y = bq.process_sample(0.5);
        assert!((y - 0.5).abs() < 1e-6);
        let y2 = bq.process_sample(-0.25);
        assert!((y2 + 0.25).abs() < 1e-6);
    }

    #[test]
    fn equalizer_preamp_scales_signal() {
        let mut eq = Equalizer::new(44100, 1);
        eq.set_preamp(6.0); // ≈ ×2
        let mut s = [0.1f32];
        eq.process(&mut s, 1);
        assert!((s[0] - 0.1 * 10.0f32.powf(6.0 / 20.0)).abs() < 1e-4);
    }

    #[test]
    fn equalizer_disabled_is_passthrough() {
        let mut eq = Equalizer::new(44100, 1);
        eq.set_preamp(12.0);
        eq.set_enabled(false);
        let mut s = [0.3f32];
        eq.process(&mut s, 1);
        // Выключено → ни preamp, ни лимитер не применяются.
        assert!((s[0] - 0.3).abs() < 1e-6);
    }

    #[test]
    fn load_preset_roundtrip_center_byte() {
        let mut eq = Equalizer::new(44100, 2);
        // 11 байт: preamp = 31 (0 дБ) + 10 полос = 31 (0 дБ).
        eq.load_preset([31; 11]);
        assert!(eq.preamp_db().abs() < 1e-6);
        for g in eq.band_gains_db() {
            assert!(g.abs() < 1e-6);
        }
    }

    #[test]
    fn peaking_boost_changes_gain_at_center() {
        // +12 дБ на 1 кГц для сигнала ровно 1 кГц должно увеличить амплитуду.
        // Чтобы лимитер (порог ~0.93) не искажал пик после усиления,
        // подаём маленький сигнал: 0.1 × 10^(12/20) ≈ 0.398 < 0.93.
        let mut eq = Equalizer::new(44100, 1);
        // Отключаем лимитер, чтобы измерить чистое усиление полосы.
        eq.limiter.set_active(false);
        eq.set_band_gain(4, 12.0); // полоса 4 → 1 кГц
        eq.set_preamp(0.0);

        let n = 1024usize;
        let mut buf: Vec<f32> = Vec::with_capacity(n);
        for i in 0..n {
            let t = (i as f32) / 44100.0;
            buf.push(0.1 * (2.0 * PI * 1000.0 * t).sin());
        }
        let before = buf.iter().map(|s| s.abs()).fold(0.0f32, f32::max);
        eq.process(&mut buf, 1);
        let after = buf.iter().map(|s| s.abs()).fold(0.0f32, f32::max);
        let expected = 0.1 * 10.0f32.powf(12.0 / 20.0);
        assert!(
            after > before * 1.2,
            "boost should increase peak: {} -> {}",
            before,
            after
        );
        assert!(
            (after - expected).abs() < 1e-3,
            "peak should reach ~{} after +12 dB boost, got {}",
            expected,
            after
        );
    }
}
