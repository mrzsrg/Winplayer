//! Аудиоплеер на базе rodio (декодирование + вывод).
//! Поддерживаемые форматы: MP3, FLAC, WAV, OGG Vorbis, MPEG-4 Audio
//! (`.m4a`/`.mp4`, AAC/ALAC) и другие, которые умеют декодировать
//! rodio/symphonia. MPEG-4 декодируется напрямую через Symphonia, потому
//! что rodio не умеет открывать этот контейнер из файла без паники
//! (см. модуль `symphonia_source`).
//!
//! Поведение транспорта повторяет классический референсный плеер:
//! * `stop` сбрасывает позицию, а следующий `play` заново открывает трек;
//! * `pause` — пауза с сохранением позиции, повторный `play` продолжает;
//! * `seek` действительно перематывает декодер (через `Sink::try_seek`);
//! * громкость и баланс применяются в DSP-цепочке, а не только в UI;
//! * VU считается по RMS после тембра (bass/treble) и громкости: тишина/
//!   нулевая громкость — стрелка в покое.

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(windows)]
mod capture;
mod convert;
mod driver;
mod effects;
#[cfg(windows)]
mod exclusive;
pub mod latency;
#[cfg(windows)]
mod mf_source;
mod player;
mod playlist;
mod recorder;
mod scratch;
mod silence;
mod state;
mod stem;
mod symphonia_source;
mod tone;

use effects::{EffectData, EffectMixer, EffectsSource};
use scratch::{
    ScratchBuffer, ScratchCache, ScratchKey, decode_buffer_cancellable, decode_wav_cancellable,
};
pub use tone::{
    BASS_FREQ_HZ, Biquad, NOISE_MAX_DB, NOISE_SHELF_HZ, SpectrumWindow, TONE_MAX_DB,
    TREBLE_FREQ_HZ, Tone, ToneParams,
};

use anyhow::{Context, Result};
use lofty::{Accessor, AudioFile};
use log::info;
#[cfg(windows)]
use mf_source::MfAudioSource;
use rodio::{Decoder, OutputStream, OutputStreamHandle, Sink, Source};
use silence::SilenceSource;
use symphonia_source::SymphoniaSource;
use wp_core::LockExt;

pub use driver::{AudioCmd, AudioDriver};
pub use player::AudioPlayer;
pub use playlist::{AudioPlaylist, PlaylistEntry, RepeatMode};
pub use recorder::RecordingResult;
pub(crate) use state::PlayerSink;
pub use state::{AudioReader, AudioState};
pub use stem::{StemExportResult, StemMode, StemStatus};

/// Расширения файлов, которые плеер умеет открыть (звук, видео или картинка).
///
/// Единый список для плейлиста, диалогов и обхода папок: UI не должен
/// показывать файл, который затем не откроется. Маршрут декодирования
/// (Symphonia, rodio, Media Foundation или крейт `image` в wp-video)
/// выбирается внутри `open_source` и воркера видео.
pub const MEDIA_EXTENSIONS: &[&str] = &[
    // Аудио.
    "mp3", "flac", "wav", "ogg", "oga", "opus", "m4a", "m4b", "m4r", "aac", "wma", "aiff", "aif",
    "mka", // MPEG-4 / QuickTime.
    "mp4", "m4v", "mov", "qt", "3gp", "3g2", // Matroska / WebM.
    "mkv",
    "webm", // Прочие контейнеры, которые открывает Media Foundation.
    "avi", "wmv", "asf", "mpg", "mpeg", "m2ts", "mts", "ts", "vob", "divx", "flv",
    // Изображения: неподвижный кадр в видеополе (декодирует wp-video).
    // Дублирует `wp_video::IMAGE_EXTENSIONS`; пересечение проверяет тест
    // в wp-app.
    "jpg", "jpeg", "png", "gif", "webp", "bmp", "tif", "tiff", "ico", "avif",
];

/// Контейнеры, которые открываются напрямую, минуя `rodio::Decoder`.
///
/// Для MP4/QuickTime и Matroska/WebM это нужно из-за источника без известной
/// длины, а для AVI/WMV/ASF/MPEG-TS/FLV — чтобы сразу попробовать Symphonia
/// или Media Foundation (rodio их не демультиплексирует).
fn is_direct_container(extension: &str) -> bool {
    matches!(
        extension,
        "m4a"
            | "m4b"
            | "m4r"
            | "m4v"
            | "mp4"
            | "mov"
            | "qt"
            | "3gp"
            | "3g2"
            | "aac"
            | "mkv"
            | "webm"
            | "mka"
            | "avi"
            | "wmv"
            | "wma"
            | "asf"
            | "mpg"
            | "mpeg"
            | "m2ts"
            | "mts"
            | "ts"
            | "flv"
            | "vob"
            | "divx"
    )
}

/// Состояние воспроизведения.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaybackState {
    Stopped,
    Playing,
    Paused,
}

/// Нижняя граница шкалы VU (дБ): тихие фрагменты начинают отклонять стрелку.
/// Переводит пиковый уровень канала в положение стрелки VU (0.0..1.0).
fn vu_level(peak: f32) -> f32 {
    if peak <= 1e-5 {
        return 0.0;
    }
    let db = 20.0 * peak.log10();
    ((db - VU_DB_FLOOR) / (VU_DB_CEIL - VU_DB_FLOOR)).clamp(0.0, 1.0)
}

const VU_DB_FLOOR: f32 = -45.0;
/// Верхняя граница шкалы VU (дБ): выше — стрелка у правого упора.
const VU_DB_CEIL: f32 = 3.0;
/// Размер окна спектра (моно-сэмплы): UI берёт последние 2048.
const SPECTRUM_WINDOW_SAMPLES: usize = 8192;
/// Минимальная длительность фейд-аута перед паузой/остановкой, мс.
///
/// Усиление сглаживается с τ ≈ 3 мс, поэтому 20 мс хватает, чтобы уйти
/// ниже −55 дБ. Для WASAPI exclusive дополнительно выжидается реальная
/// длительность буфера устройства (около 45 мс): иначе Stop срезал бы ещё
/// не затухший звук. См. `with_fade_out`.
const FADE_OUT_MS: u64 = 20;

/// Сколько раз пробовать открыть shared-выход для эффектов.
///
/// Exclusive-поток отпускает `IAudioClient` и только потом гасит флаг жизни,
/// поэтому первый щелчок после сбоя exclusive может прийти на ещё занятое
/// устройство. Три попытки с паузой покрывают эту гонку.
const EFFECT_OUTPUT_ATTEMPTS: u32 = 3;
/// Пауза между попытками открыть shared-выход для эффектов, мс.
const EFFECT_OUTPUT_RETRY_MS: u64 = 15;

/// Частота дискретизации, с которой cpal/rodio откроют устройство вывода.
///
/// В shared-режиме WASAPI это частота микшера Windows (обычно 48 кГц):
/// открыть поток с другой частотой нельзя, поэтому источники приходится
/// ресемплировать — см. модуль [`convert`].
fn default_output_rate() -> Option<u32> {
    // Тесты не выводят звук, а на CI-раннере без аудиоустройства опрос
    // WASAPI ронял процесс тестов (STATUS_ACCESS_VIOLATION): cpal 0.15
    // кэширует enumerator как process-wide static, а COM-инициализация
    // thread-local, и повторный/межпоточный опрос попадает в COM-объект
    // без живого апеллятамента. Частота выхода на результаты тестов не
    // влияет (используется только при открытии потока), поэтому в тестах
    // опрос пропускается. В продакшене переменная не выставляется.
    if std::env::var_os("WP_AUDIO_SKIP_PROBE").is_some() {
        return None;
    }
    use cpal::traits::{DeviceTrait, HostTrait};

    let host = cpal::default_host();
    let device = host.default_output_device()?;
    let config = device.default_output_config().ok()?;
    Some(config.sample_rate().0)
}

/// Метаданные трека.
#[derive(Clone, Debug, Default)]
pub struct TrackInfo {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub duration_secs: f64,
    pub bitrate_kbps: u16,
    pub sample_rate_hz: u32,
    pub channels: u16,
    /// Расширение файла в нижнем регистре (`mp3`, `flac`, `wav`, ...).
    pub format: String,
}

impl TrackInfo {
    /// Строка для бегущей строки/плейлиста: `Исполнитель - Название`.
    pub fn display_title(&self) -> String {
        match (&self.artist, &self.title) {
            (Some(artist), Some(title)) if !artist.is_empty() => format!("{artist} - {title}"),
            (_, Some(title)) if !title.is_empty() => title.clone(),
            _ => String::from("unknown"),
        }
    }
}

#[cfg(test)]
mod tests;
