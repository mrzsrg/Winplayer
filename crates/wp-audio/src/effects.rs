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
