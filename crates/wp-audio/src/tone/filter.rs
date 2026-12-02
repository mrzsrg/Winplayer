//! Тембр-контроль: полки на канал и pre-gain.

use super::params::{Biquad, ToneParams};
use super::*;

/// Один канал: низкочастотная и высокочастотная полки, плюс полка СШП.
#[derive(Clone, Copy, Debug, Default)]
struct ChannelTone {
    low: Biquad,
    high: Biquad,
    /// Высокочастотная полка шумопонижения (0 дБ — обходится).
    noise: Biquad,
}

/// Тембр-контроль: две полки на канал + линейный pre-gain, плюс СШП.
pub struct Tone {
    channels: Vec<ChannelTone>,
    params: Arc<ToneParams>,
    sample_rate: u32,
    channel_count: u32,
    /// Линейное ослабление входа под максимальный буст полок.
    pub(super) pre_gain: f32,
    cached_bass: f32,
    cached_treble: f32,
    /// Последнее применённое ослабление СШП, дБ.
    cached_noise: f32,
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
            cached_noise: f32::NAN,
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
        self.cached_noise = f32::NAN;
    }

    fn refresh_coefficients(&mut self) {
        let bass = self.params.bass_db().clamp(-TONE_MAX_DB, TONE_MAX_DB);
        let treble = self.params.treble_db().clamp(-TONE_MAX_DB, TONE_MAX_DB);
        let noise = self.params.noise_gain_db();
        if bass.to_bits() == self.cached_bass.to_bits()
            && treble.to_bits() == self.cached_treble.to_bits()
            && noise.to_bits() == self.cached_noise.to_bits()
        {
            return;
        }
        self.cached_bass = bass;
        self.cached_treble = treble;
        self.cached_noise = noise;
        for channel in &mut self.channels {
            channel
                .low
                .set_low_shelf(BASS_FREQ_HZ, self.sample_rate, bass);
            channel
                .high
                .set_high_shelf(TREBLE_FREQ_HZ, self.sample_rate, treble);
            // СШП режет только ВЧ: одна полка на 2 кГц с отрицательным
            // усилением. Глубина берётся с регулятора панели.
            channel
                .noise
                .set_high_shelf(NOISE_SHELF_HZ, self.sample_rate, noise);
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

    /// Применяет тембр и СШП к interleaved-буферу.
    pub fn process(&mut self, samples: &mut [f32], n_channels: u32) {
        self.refresh_coefficients();
        if self.cached_bass.abs() < 1e-4
            && self.cached_treble.abs() < 1e-4
            && self.cached_noise.abs() < 1e-4
        {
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
                let sample = channel.high.process(sample);
                samples[i] = channel.noise.process(sample);
                i += ch;
            }
        }
    }

    pub fn reset(&mut self) {
        for channel in &mut self.channels {
            channel.low.reset();
            channel.high.reset();
            channel.noise.reset();
        }
    }
}
