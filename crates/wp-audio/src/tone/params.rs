//! Параметры тембра и биквадратный фильтр.

use super::*;

/// Lock-free runtime-параметры тембра и шумопонижения.
pub struct ToneParams {
    bass_db: AtomicU32,
    treble_db: AtomicU32,
    /// Клавиша СШП нажата: шумопонижение включено.
    noise_on: AtomicBool,
    /// Глубина СШП по регулятору (0..1).
    noise_level: AtomicU32,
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
            noise_on: AtomicBool::new(false),
            noise_level: AtomicU32::new(1.0f32.to_bits()),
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

    /// Включает (`true`) или выключает (`false`) СШП и задаёт глубину 0..1.
    ///
    /// Глубина — положение регулятора «СШП» на панели магнитофона: 1.0 —
    /// полная кривая декодера (−10 дБ на ВЧ), 0.0 — фильтр прозрачен.
    #[inline]
    pub fn set_noise(&self, on: bool, level: f32) {
        self.noise_level
            .store(level.clamp(0.0, 1.0).to_bits(), Ordering::Release);
        self.noise_on.store(on, Ordering::Release);
    }

    #[inline]
    pub fn noise(&self) -> bool {
        self.noise_on.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn noise_level(&self) -> f32 {
        f32::from_bits(self.noise_level.load(Ordering::Relaxed))
    }

    /// Ослабление ВЧ в дБ: отрицательное, 0.0 — СШП выключена или её
    /// регулятор стоит в нуле.
    #[inline]
    pub fn noise_gain_db(&self) -> f32 {
        if self.noise() {
            -NOISE_MAX_DB * self.noise_level()
        } else {
            0.0
        }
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
