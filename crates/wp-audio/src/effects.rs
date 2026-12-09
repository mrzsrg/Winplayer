//! Короткие звуковые эффекты поверх основного трека.
//!
//! В WASAPI exclusive отдельный shared-поток открыть нельзя, поэтому эффекты
//! подмешиваются прямо в рендер-цикл exclusive-вывода. В обычном rodio-пути
//! для них поднимается отдельный `Sink` с бесконечным источником тишины:
//! эффекты живут независимо от паузы основного трека.
//!
//! `EffectData` хранит уже декодированные interleaved-сэмплы, а `EffectMixer`
//! — позиции проигрывания. Частота эффекта может отличаться от частоты
//! устройства (44,1 кГц против 48 кГц), поэтому позиция читается с линейной
//! интерполяцией.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rodio::Source;

/// Порог, ниже которого сэмпл считается тишиной при обрезке начала эффекта.
///
/// Это уровень около −60 дБFS: настоящий щелчок начинается заметно выше, а
/// шум декодера MP3 не мешает найти первую атаку.
const SILENCE_THRESHOLD: f32 = 0.001;

/// Сколько миллисекунд сигнала оставить перед найденной атакой.
///
/// Атака у щелчка короткая, но резкая; небольшой запас не даёт обрезать её
/// фронт и при этом не слышен как задержка.
const PRE_ROLL_MS: u32 = 2;

/// Декодированный звуковой эффект.
pub struct EffectData {
    /// Межканальные сэмплы `f32` в диапазоне −1..1.
    pub samples: Vec<f32>,
    pub channels: usize,
    pub sample_rate: u32,
}

impl EffectData {
    fn frames(&self) -> usize {
        self.samples.len().checked_div(self.channels).unwrap_or(0)
    }

    /// Обрезает ведущую тишину, сохраняя пару миллисекунд перед атакой.
    ///
    /// Эффекты идут поверх трека через буфер вывода, поэтому записанная в
    /// файле тишина прибавляется к задержке нажатия. У `stop.mp3` и
    /// `off_powered_btn.mp3` её до ~75 мс — это и была «задумчивость» кнопок.
    pub fn trim_leading_silence(&mut self) {
        let frames = self.frames();
        if frames == 0 {
            return;
        }
        let first = (0..frames).find(|&frame| {
            (0..self.channels).any(|channel| self.sample(frame, channel).abs() > SILENCE_THRESHOLD)
        });
        let Some(first) = first else {
            // Эффект целиком тихий: играть нечего.
            self.samples.clear();
            return;
        };
        let preroll = (self.sample_rate as usize * PRE_ROLL_MS as usize) / 1000;
        let start = first.saturating_sub(preroll);
        if start > 0 {
            self.samples.drain(..start * self.channels);
        }
    }

    fn sample(&self, frame: usize, channel: usize) -> f32 {
        let channel = channel.min(self.channels.saturating_sub(1));
        self.samples
            .get(frame * self.channels + channel)
            .copied()
            .unwrap_or(0.0)
    }
}

struct Effect {
    data: Arc<EffectData>,
    /// Позиция чтения в кадрах (дробная — для ресемплинга).
    position: f64,
    looped: bool,
    finished: bool,
}

impl Effect {
    fn mix(&mut self, out_rate: u32, left: &mut f32, right: &mut f32) {
        let frames = self.data.frames();
        if frames == 0 {
            self.finished = true;
            return;
        }
        if self.position >= frames as f64 {
            if self.looped {
                self.position %= frames as f64;
            } else {
                self.finished = true;
                return;
            }
        }

        let base = self.position.floor() as usize;
        let frac = (self.position - base as f64) as f32;
        // На последнем кадре нелинейно перескакивать некуда: для петли
        // следующим кадром будет первый, иначе повторяем последний.
        let next = if base + 1 < frames {
            base + 1
        } else if self.looped {
            0
        } else {
            base
        };

        let l0 = self.data.sample(base, 0);
        let l1 = self.data.sample(next, 0);
        let l = l0 + (l1 - l0) * frac;
        let r = if self.data.channels > 1 {
            let r0 = self.data.sample(base, 1);
            let r1 = self.data.sample(next, 1);
            r0 + (r1 - r0) * frac
        } else {
            l
        };

        *left += l;
        *right += r;
        self.position += self.data.sample_rate as f64 / out_rate.max(1) as f64;
    }
}

/// Набор одновременно звучащих эффектов.
pub struct EffectMixer {
    effects: Vec<Effect>,
    gain: f32,
    /// Метка: первый кадр нового эффекта уже засмешан (для лога задержки).
    mix_logged: bool,
}

impl Default for EffectMixer {
    fn default() -> Self {
        Self::new()
    }
}

impl EffectMixer {
    pub fn new() -> Self {
        Self {
            effects: Vec::new(),
            // Эффекты не должны перекрывать музыку даже на пиках.
            gain: 0.9,
            mix_logged: true,
        }
    }

    /// Добавляет эффект в микс. `looped` используется для `rewind.mp3`:
    /// звук мотора повторяется, пока его не снимут кнопкой Stop.
    pub fn push(&mut self, data: Arc<EffectData>, looped: bool) {
        self.effects.retain(|effect| !effect.finished);
        self.effects.push(Effect {
            data,
            position: 0.0,
            looped,
            finished: false,
        });
        // Новый эффект: следующий mix — его первый кадр, его и замеряем.
        self.mix_logged = false;
    }

    pub fn clear(&mut self) {
        self.effects.clear();
    }

    /// Снимает только зацикленные эффекты (перемотку), не трогая короткие
    /// щелчки, которые уже начали играть.
    pub fn clear_looped(&mut self) {
        self.effects.retain(|effect| !effect.looped);
    }

    pub fn is_empty(&self) -> bool {
        self.effects.is_empty()
    }

    /// Подмешивает один выходной стереокадр.
    pub fn mix(&mut self, out_rate: u32, left: &mut f32, right: &mut f32) {
        let mut l = 0.0;
        let mut r = 0.0;
        for effect in &mut self.effects {
            effect.mix(out_rate, &mut l, &mut r);
        }
        if !self.mix_logged && !self.effects.is_empty() {
            self.mix_logged = true;
            log::info!(
                "Effect first sample mixed (latency {})",
                crate::latency::since_press_ms()
            );
        }
        self.effects.retain(|effect| !effect.finished);
        *left += l * self.gain;
        *right += r * self.gain;
    }
}

/// Бесконечный источник тишины с подмешанными эффектами для rodio.
///
/// Отдельный `Sink` с этим источником живёт всё время, пока открыт shared
/// вывод: эффекты слышны и при поставленном на паузу основном треке.
pub struct EffectsSource {
    mixer: Arc<Mutex<EffectMixer>>,
    rate: u32,
    frame: [f32; 2],
    index: usize,
}

impl EffectsSource {
    pub fn new(mixer: Arc<Mutex<EffectMixer>>, rate: u32) -> Self {
        Self {
            mixer,
            rate: rate.max(1),
            frame: [0.0; 2],
            // 2 — «кадр ещё не сгенерирован».
            index: 2,
        }
    }
}

impl Iterator for EffectsSource {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if self.index >= 2 {
            let (mut left, mut right) = (0.0, 0.0);
            if let Ok(mut mixer) = self.mixer.lock()
                && !mixer.is_empty()
            {
                mixer.mix(self.rate, &mut left, &mut right);
            }
            self.frame = [left, right];
            self.index = 0;
        }
        let value = self.frame[self.index];
        self.index += 1;
        Some(value)
    }
}

impl Source for EffectsSource {
    fn current_frame_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> u16 {
        2
    }

    fn sample_rate(&self) -> u32 {
        self.rate
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn effect(samples: Vec<f32>, channels: usize, sample_rate: u32) -> EffectData {
        EffectData {
            samples,
            channels,
            sample_rate,
        }
    }

    #[test]
    fn trim_leading_silence_keeps_a_short_preroll() {
        // 1 кГц: один сэмпл = 1 мс. Десять кадров тишины, затем сигнал.
        let mut samples = vec![0.0; 10 * 2];
        samples.extend_from_slice(&[0.5, 0.5, 0.6, 0.6]);
        let mut data = effect(samples, 2, 1000);
        data.trim_leading_silence();
        // PRE_ROLL_MS = 2 мс => остаются два тихих кадра и два сигнальных.
        assert_eq!(data.frames(), 4);
        assert_eq!(data.sample(0, 0), 0.0);
        assert_eq!(data.sample(1, 1), 0.0);
        assert_eq!(data.sample(2, 0), 0.5);
        assert_eq!(data.sample(3, 1), 0.6);
    }

    #[test]
    fn trim_leading_silence_leaves_immediate_attack_intact() {
        let samples = vec![0.3, -0.3, 0.4, -0.4];
        let mut data = effect(samples.clone(), 2, 44_100);
        data.trim_leading_silence();
        assert_eq!(data.samples, samples);
    }

    #[test]
    fn trim_leading_silence_drops_a_fully_silent_effect() {
        let mut data = effect(vec![0.0; 64], 2, 44_100);
        data.trim_leading_silence();
        assert_eq!(data.frames(), 0);
        assert!(data.samples.is_empty());
    }

    #[test]
    fn trim_detects_an_attack_in_any_channel() {
        // Правый канал оживает раньше левого — обрезка идёт по первому
        // ненулевому сэмплу любого канала.
        let mut samples = Vec::new();
        for _ in 0..20 {
            samples.extend_from_slice(&[0.0, 0.0]);
        }
        samples.extend_from_slice(&[0.0, 0.6, 0.3, 0.2]);
        let mut data = effect(samples, 2, 1000);
        data.trim_leading_silence();
        // first = 20, preroll = 2 => остаётся 4 кадра.
        assert_eq!(data.frames(), 4);
        assert_eq!(data.sample(0, 1), 0.0);
        assert_eq!(data.sample(2, 1), 0.6);
    }
}
