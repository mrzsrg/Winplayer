//! Источник цифровой тишины для видео без звуковой дорожки.
//!
//! Часы плеера, перемотка и автопереход считаются по аудиопотоку
//! (`AudioPlayer::position_secs`/`check_finished`). У видеофайла без
//! аудиодорожки декодировать нечего, поэтому вместо звука в устройство
//! отправляется тишина ровно на длительность видео: картинка получает
//! нормальные часы и проигрывается, а по достижении конца срабатывает
//! обычный механизм завершения трека.
//!
//! Сэмплы нулевые, поэтому DSP-цепочка (тембр, лимитер, громкость) на них
//! не реагирует: VU-стрелки остаются в покое, как у немого видео и должно
//! быть.

use std::time::Duration;

use rodio::Source;
use rodio::source::SeekError;

/// Частота дискретизации «немого» трека. Совпадает с типичным выходом
/// устройства, чтобы на shared-пути ресемплер работал в режиме passthrough.
const RATE: u32 = 44_100;
/// Тишина всегда стерео: моно-источник потребовал бы дублирования канала.
const CHANNELS: u16 = 2;

/// Тишина фиксированной длительности.
pub(crate) struct SilenceSource {
    /// Сколько сэмплов (с учётом каналов) осталось отдать.
    remaining_samples: u64,
    /// Полная длительность в сэмплах — для `total_duration`.
    total_samples: u64,
}

impl SilenceSource {
    /// Создаёт тишину на `duration_secs` секунд.
    ///
    /// Неположительная или нечисловая длительность превращается в пустой
    /// источник: видео без известной длительности лучше показать первым
    /// кадром, чем крутить бесконечную тишину.
    pub(crate) fn new(duration_secs: f64) -> Self {
        let total_samples = if duration_secs.is_finite() && duration_secs > 0.0 {
            let frames = (duration_secs * RATE as f64).round() as u64;
            frames.saturating_mul(CHANNELS as u64)
        } else {
            0
        };
        Self {
            remaining_samples: total_samples,
            total_samples,
        }
    }
}

impl Iterator for SilenceSource {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if self.remaining_samples == 0 {
            return None;
        }
        self.remaining_samples -= 1;
        Some(0.0)
    }
}

impl Source for SilenceSource {
    fn current_frame_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> u16 {
        CHANNELS
    }

    fn sample_rate(&self) -> u32 {
        RATE
    }

    fn total_duration(&self) -> Option<Duration> {
        if self.total_samples == 0 {
            return None;
        }
        let seconds = self.total_samples as f64 / (RATE as f64 * CHANNELS as f64);
        Some(Duration::from_secs_f64(seconds))
    }

    fn try_seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        let frames = (pos.as_secs_f64() * RATE as f64).round() as u64;
        let samples = frames.saturating_mul(CHANNELS as u64);
        self.remaining_samples = self.total_samples.saturating_sub(samples);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_duration_and_ends() {
        let mut source = SilenceSource::new(2.0);
        assert_eq!(source.channels(), 2);
        assert_eq!(source.sample_rate(), RATE);
        let duration = source.total_duration().expect("duration");
        assert!((duration.as_secs_f64() - 2.0).abs() < 1e-3);
        // 2 секунды стерео = 2 * rate * channels сэмплов.
        let expected = 2 * RATE as usize * CHANNELS as usize;
        let samples = source.by_ref().take(expected + 10).count();
        assert_eq!(samples, expected);
        assert!(source.next().is_none());
    }

    #[test]
    fn seek_moves_to_requested_position() {
        let mut source = SilenceSource::new(10.0);
        source.try_seek(Duration::from_secs(7)).expect("seek");
        let remaining = source.by_ref().take(10 * RATE as usize * CHANNELS as usize);
        assert_eq!(remaining.count(), 3 * RATE as usize * CHANNELS as usize);
    }

    #[test]
    fn unknown_duration_is_empty() {
        for value in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            let mut source = SilenceSource::new(value);
            assert!(source.total_duration().is_none(), "duration {value}");
            assert!(source.next().is_none(), "duration {value}");
        }
    }
}
