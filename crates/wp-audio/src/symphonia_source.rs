//! Прямое декодирование файла через Symphonia.
//!
//! Зачем это нужно: `rodio::Decoder` оборачивает файл в `ReadSeekSource`,
//! у которого `byte_len()` всегда `None`. Демуксер MP4 (`isomp4`) при
//! инициализации пытается узнать длину файла и возвращает `SeekError`,
//! после чего rodio паникует (`unreachable!()`), убивая аудиопоток.
//! Поэтому M4A/MP4 декодируем сами: Symphonia получает настоящий
//! `std::fs::File` с известной длиной и корректно читает контейнер.
//!
//! Источник реализует `rodio::Source<Item = f32>` и полностью совместим
//! с DSP-цепочкой (`DspSource`), включая перемотку.

use std::fs::File;
use std::io;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use rodio::Source;
use rodio::source::SeekError;
use symphonia::core::audio::{AudioBufferRef, SampleBuffer};
use symphonia::core::codecs::{CODEC_TYPE_NULL, Decoder, DecoderOptions};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::units::Time;

/// Сколько подряд ошибок декодирования терпим, прежде чем считать трек концом.
///
/// Встречаются MP3, у которых несколько первых кадров не декодируются
/// («invalid main_data offset»: поток начинается посреди bit-reservoir),
/// а дальше идёт нормальный звук. При пороге в 3 кадра такой файл молча
/// открывался пустым и сразу заканчивался. 64 кадра (~1,7 с на 44,1 кГц)
/// с запасом перекрывают битые вступления, но всё ещё ограничивают обход
/// полностью испорченного файла.
const MAX_DECODE_RETRIES: usize = 64;

/// Источник PCM-сэмплов `f32` из файла, декодируемого Symphonia.
pub struct SymphoniaSource {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track_id: u32,
    /// Длительность трека в секундах, если контейнер её сообщает.
    total_duration: Option<Duration>,
    /// Временная база дорожки (нужна для точной перемотки).
    time_base: Option<symphonia::core::units::TimeBase>,

    /// Межканальные сэмплы текущего декодированного пакета.
    samples: Vec<f32>,
    /// Позиция чтения внутри `samples`.
    position: usize,

    channels: u16,
    sample_rate: u32,
    decode_errors: usize,
}

impl SymphoniaSource {
    /// Открывает файл и готовит декодер к чтению.
    pub fn open(path: &Path) -> Result<Self> {
        let file = File::open(path).with_context(|| format!("open {path:?}"))?;
        let stream = MediaSourceStream::new(Box::new(file), Default::default());

        let mut hint = Hint::new();
        if let Some(extension) = path.extension().and_then(|ext| ext.to_str()) {
            hint.with_extension(extension);
        }

        let format_opts = FormatOptions {
            enable_gapless: true,
            ..Default::default()
        };
        let metadata_opts = MetadataOptions::default();

        let probed = symphonia::default::get_probe()
            .format(&hint, stream, &format_opts, &metadata_opts)
            .with_context(|| format!("probe {path:?}"))?;

        let format = probed.format;

        // Берём первую дорожку, кодек которой умеет декодировать Symphonia:
        // в MP4 рядом со звуком иногда лежит видео/обложка.
        let mut selected = None;
        for track in format.tracks() {
            let params = track.codec_params.clone();
            if params.codec == CODEC_TYPE_NULL {
                log::debug!("Symphonia: track {} has no codec type", track.id);
                continue;
            }
            match symphonia::default::get_codecs().make(&params, &DecoderOptions { verify: true }) {
                Ok(decoder) => {
                    selected = Some((track.id, params, decoder));
                    break;
                }
                Err(error) => {
                    log::warn!(
                        "Symphonia: track {} codec {:?} is not supported: {error}",
                        track.id,
                        params.codec
                    );
                }
            }
        }
        let (track_id, codec_params, decoder) =
            selected.context("container has no decodable audio track")?;

        let time_base = codec_params.time_base;
        let total_duration =
            codec_params
                .time_base
                .zip(codec_params.n_frames)
                .map(|(base, frames)| {
                    let time = base.calc_time(frames);
                    Duration::from_secs_f64(time.seconds as f64 + time.frac)
                });

        let channels = codec_params
            .channels
            .map(|layout| layout.count())
            .unwrap_or(2);
        let sample_rate = codec_params.sample_rate.unwrap_or(44_100);

        let mut source = Self {
            format,
            decoder,
            track_id,
            total_duration,
            time_base,
            samples: Vec::new(),
            position: 0,
            channels: channels as u16,
            sample_rate,
            decode_errors: 0,
        };

        // Сразу декодируем первый пакет: так мы узнаём реальные параметры
        // потока (у AAC с SBR частота может отличаться от заявленной в
        // контейнере) и не отдаём первый callback пустой источник.
        // Если декодируемого звука нет совсем, это ошибка открытия, а не
        // успешно открытый пустой трек: вызывающая сторона попробует
        // Media Foundation или покажет сбой.
        if !source.fill() {
            anyhow::bail!("no decodable audio packets in {path:?}");
        }
        Ok(source)
    }

    /// Декодирует следующий пакет в `samples`. Возвращает `false`, если
    /// поток закончился или декодирование окончательно сломалось.
    fn fill(&mut self) -> bool {
        loop {
            let packet = match self.format.next_packet() {
                Ok(packet) => packet,
                Err(_) => return false, // EOF и любые ошибки чтения — конец трека.
            };

            // В MP4 кроме звуковой дорожки могут быть служебные (обложка и т.п.).
            if packet.track_id() != self.track_id {
                continue;
            }

            match self.decoder.decode(&packet) {
                Ok(decoded) => {
                    let (samples, channels, sample_rate) = interleave(decoded);
                    self.samples = samples;
                    self.channels = channels;
                    self.sample_rate = sample_rate;
                    self.position = 0;
                    self.decode_errors = 0;
                    return !self.samples.is_empty();
                }
                Err(SymphoniaError::DecodeError(_)) | Err(SymphoniaError::IoError(_)) => {
                    self.decode_errors += 1;
                    if self.decode_errors > MAX_DECODE_RETRIES {
                        log::warn!(
                            "Symphonia: more than {MAX_DECODE_RETRIES} decode errors in a row, stopping"
                        );
                        return false;
                    }
                }
                Err(SymphoniaError::ResetRequired) => {
                    // Декодер просит сбросить состояние — следующий пакет
                    // декодируем как обычно.
                    self.decode_errors = 0;
                }
                Err(error) => {
                    log::warn!("Symphonia: fatal decode error: {error}");
                    return false;
                }
            }
        }
    }

    /// Ошибка перемотки в терминах rodio.
    fn seek_error(message: impl Into<String>) -> SeekError {
        SeekError::Other(Box::new(io::Error::other(message.into())))
    }
}

/// Перекладывает декодированный буфер в межканальный `Vec<f32>`.
///
/// Возвращает сэмплы и фактические параметры потока — у AAC с SBR частота
/// и число каналов могут отличаться от заявленных в контейнере.
fn interleave(decoded: AudioBufferRef<'_>) -> (Vec<f32>, u16, u32) {
    let spec = *decoded.spec();
    let mut buffer = SampleBuffer::<f32>::new(decoded.capacity() as u64, spec);
    buffer.copy_interleaved_ref(decoded);
    (
        buffer.samples().to_vec(),
        spec.channels.count() as u16,
        spec.rate,
    )
}

impl Iterator for SymphoniaSource {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if self.position >= self.samples.len() && !self.fill() {
            return None;
        }
        let sample = self.samples.get(self.position).copied()?;
        self.position += 1;
        Some(sample)
    }
}

impl Source for SymphoniaSource {
    fn current_frame_len(&self) -> Option<usize> {
        // Параметры потока постоянны в пределах трека.
        None
    }

    fn channels(&self) -> u16 {
        self.channels
    }

    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn total_duration(&self) -> Option<Duration> {
        self.total_duration
    }

    fn try_seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        // В самый конец некоторые декодеры не умеют — просим чуть раньше.
        let target = match self.total_duration {
            Some(duration) if pos >= duration => {
                Duration::from_secs_f64((duration.as_secs_f64() - 0.05).max(0.0))
            }
            _ => pos,
        };

        let time: Time = target.as_secs_f64().into();
        let seeked = self
            .format
            .seek(
                SeekMode::Accurate,
                SeekTo::Time {
                    time,
                    track_id: Some(self.track_id),
                },
            )
            .map_err(|error| Self::seek_error(format!("seek {target:?}: {error}")))?;

        self.samples.clear();
        self.position = 0;
        self.decode_errors = 0;

        // Перемотка в контейнере точна до пакета: symphonia сообщает, на какой
        // момент она реально попала (`actual_ts`) и какой был запрошен
        // (`required_ts`). Отбрасываем разницу, чтобы позиция была точной.
        let frames_to_skip = seeked.required_ts.saturating_sub(seeked.actual_ts);
        if !self.fill() {
            return Ok(());
        }

        let skip_frames = self
            .time_base
            .map(|base| {
                let time = base.calc_time(frames_to_skip);
                ((time.seconds as f64 + time.frac) * self.sample_rate as f64).round() as usize
            })
            .filter(|frames| *frames > 0)
            .unwrap_or(frames_to_skip as usize);

        let samples_to_skip = skip_frames
            .saturating_mul(self.channels as usize)
            .min(self.samples.len());
        self.position = samples_to_skip;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Разбор реального M4A-файла. Тест включается вручную:
    /// `set WP_AUDIO_M4A=path\to\file.m4a && cargo test -p wp-audio`.
    #[test]
    fn decodes_and_seeks_m4a_if_provided() {
        let Ok(path) = std::env::var("WP_AUDIO_M4A") else {
            return;
        };
        let path = Path::new(&path);

        let mut source = SymphoniaSource::open(path).expect("open m4a");
        let channels = source.channels() as usize;
        let rate = source.sample_rate();
        assert!(channels > 0 && rate > 0);
        assert!(source.total_duration().is_some_and(|d| d.as_secs() > 0));

        let first: Vec<f32> = source.by_ref().take(rate as usize * channels).collect();
        assert_eq!(first.len(), rate as usize * channels);
        let peak = first.iter().fold(0.0f32, |acc, s| acc.max(s.abs()));
        assert!(peak > 0.0, "decoded audio is silent");

        source.try_seek(Duration::from_secs(30)).expect("seek");
        let after: Vec<f32> = source.by_ref().take(rate as usize * channels).collect();
        assert_eq!(after.len(), rate as usize * channels);
        let peak = after.iter().fold(0.0f32, |acc, s| acc.max(s.abs()));
        assert!(peak > 0.0, "no audio after seek");

        // Перемотка в конец не должна паниковать.
        let duration = source.total_duration().expect("duration");
        source.try_seek(duration).expect("seek to end");
    }

    #[test]
    fn rejects_non_audio_file() {
        let mut path = std::env::temp_dir();
        path.push(format!("wp_audio_source_test_{}.m4a", std::process::id()));
        std::fs::write(&path, b"not an audio file at all").expect("write");

        assert!(SymphoniaSource::open(&path).is_err());

        let _ = std::fs::remove_file(&path);
    }
}
