//! Запасное декодирование звука через Windows Media Foundation.
//!
//! Symphonia закрывает почти все музыкальные форматы, но не все: ALAC в
//! QuickTime/MOV (кодек лежит внутри `wave`-атома), AC-3, WMA, Opus в WebM,
//! звук в AVI/ASF и т.п. Для них используется тот же Media Foundation, что и
//! для видео: Windows сама подбирает декодер и конвертирует поток в PCM.
//!
//! `IMFSourceReader` живёт в отдельном потоке (COM `MTA` + `MFStartup`), а
//! [`MfAudioSource`] отдаёт UI/аудиопотоку уже готовые `f32`-сэмплы из
//! небольшого буфера. Так декодирование не блокирует рендер, а перемотка
//! просто переставляет SourceReader и очищает буфер.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use rodio::Source;
use rodio::source::SeekError;

use wp_core::LockExt;

use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFMediaType, IMFSourceReader, MF_MT_AUDIO_BITS_PER_SAMPLE,
    MF_MT_AUDIO_BLOCK_ALIGNMENT, MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND,
    MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_PD_DURATION, MF_SOURCE_READER_ALL_STREAMS,
    MF_SOURCE_READER_FIRST_AUDIO_STREAM, MF_SOURCE_READER_MEDIASOURCE,
    MF_SOURCE_READERF_ENDOFSTREAM, MF_VERSION, MFAudioFormat_Float, MFAudioFormat_PCM,
    MFCreateAttributes, MFCreateMediaType, MFCreateSourceReaderFromURL, MFMediaType_Audio,
    MFSTARTUP_LITE, MFShutdown, MFStartup,
};
use windows::Win32::System::Com::{
    COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize, StructuredStorage::PROPVARIANT,
};
use windows::Win32::System::Variant::{VT_I8, VT_UI8};
use windows::core::{GUID, Interface, PCWSTR};

/// Сколько секунд звука держим декодированным впереди.
const BUFFER_SECS: f64 = 1.0;
/// Как часто воркер просыпается, когда буфер полон или поток закончился.
const IDLE_WAIT: Duration = Duration::from_millis(20);
/// Сколько ждём открытия SourceReader в конструкторе.
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
/// Сколько `next()` готов ждать данных, прежде чем отдать тишину.
const STARVE_WAIT: Duration = Duration::from_millis(100);

/// PCM-сэмплы из Media Foundation в формате, который умеет читать воркер.
#[derive(Clone, Copy, Debug)]
enum SampleFormat {
    F32,
    S32,
    S24,
    S16,
    U8,
}

/// Источник `f32` для rodio поверх Media Foundation.
pub struct MfAudioSource {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    channels: u16,
    sample_rate: u32,
    total_duration: Option<Duration>,
}

impl MfAudioSource {
    /// Открывает первый аудиопоток файла. Возвращает ошибку, если звука в
    /// контейнере нет или Windows не нашла для него декодер.
    pub fn open(path: &Path) -> Result<Self> {
        let shared = Arc::new(Shared::default());
        let worker_shared = Arc::clone(&shared);
        let worker_path = path.to_path_buf();
        let (ready_tx, ready_rx) = mpsc::channel();

        let thread = thread::Builder::new()
            .name("wp-audio-mf".to_owned())
            .spawn(move || Worker::run(worker_shared, &worker_path, ready_tx))
            .context("spawn Media Foundation audio worker")?;

        let meta = match ready_rx.recv_timeout(OPEN_TIMEOUT) {
            Ok(Ok(meta)) => meta,
            Ok(Err(error)) => {
                shared.stop();
                let _ = thread.join();
                return Err(error);
            }
            Err(_) => {
                shared.stop();
                let _ = thread.join();
                return Err(anyhow!(
                    "Media Foundation did not open {} within {} s",
                    path.display(),
                    OPEN_TIMEOUT.as_secs()
                ));
            }
        };

        Ok(Self {
            shared,
            thread: Some(thread),
            channels: meta.channels,
            sample_rate: meta.sample_rate,
            total_duration: meta.total_duration,
        })
    }
}

impl Iterator for MfAudioSource {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        let deadline = Instant::now() + STARVE_WAIT;
        loop {
            let mut state = self.shared.state.lock_ok();
            if let Some(sample) = state.samples.pop_front() {
                return Some(sample);
            }
            if state.ended || state.error.is_some() {
                return None;
            }
            let now = Instant::now();
            if now >= deadline {
                // Воркер почему-то не успевает: лучше короткая тишина, чем
                // заблокированный аудиопоток.
                return Some(0.0);
            }
            let (guard, _) = self
                .shared
                .wake
                .wait_timeout(state, deadline - now)
                .unwrap_or_else(|error| error.into_inner());
            state = guard;
        }
    }
}

impl Source for MfAudioSource {
    fn current_frame_len(&self) -> Option<usize> {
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
        let target = self
            .total_duration
            .map(|duration| pos.min(duration))
            .unwrap_or(pos);

        let mut state = self.shared.state.lock_ok();
        state.samples.clear();
        state.ended = false;
        state.error = None;
        state.seek = Some(target.as_secs_f64());
        state.seek_epoch = state.seek_epoch.wrapping_add(1);
        let epoch = state.seek_epoch;
        self.shared.wake.notify_all();

        // Ждём, пока воркер действительно переставит SourceReader. Иначе
        // первые сэмплы после перемотки пришли бы из старой позиции.
        let deadline = Instant::now() + Duration::from_secs(2);
        while state.seek_done < epoch && !state.ended && state.error.is_none() {
            let now = Instant::now();
            if now >= deadline {
                return Err(seek_deadline(target));
            }
            let (guard, _) = self
                .shared
                .wake
                .wait_timeout(state, deadline - now)
                .unwrap_or_else(|error| error.into_inner());
            state = guard;
        }
        if let Some(error) = &state.error {
            return Err(SeekError::Other(Box::new(std::io::Error::other(
                error.clone(),
            ))));
        }
        Ok(())
    }
}

impl Drop for MfAudioSource {
    fn drop(&mut self) {
        self.shared.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn seek_deadline(target: Duration) -> SeekError {
    SeekError::Other(Box::new(std::io::Error::other(format!(
        "Media Foundation seek to {target:?} timed out"
    ))))
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    quit: AtomicBool,
}

impl Shared {
    fn stop(&self) {
        self.quit.store(true, Ordering::Relaxed);
        self.wake.notify_all();
    }
}

#[derive(Default)]
struct State {
    samples: VecDeque<f32>,
    ended: bool,
    error: Option<String>,
    /// Запрошенная перемотка, ещё не применённая воркером, секунды.
    seek: Option<f64>,
    /// Номер последнего запроса перемотки и номер применённого.
    seek_epoch: u64,
    seek_done: u64,
}

struct MfMeta {
    channels: u16,
    sample_rate: u32,
    total_duration: Option<Duration>,
}

struct Worker {
    shared: Arc<Shared>,
    reader: Reader,
}

impl Worker {
    fn run(shared: Arc<Shared>, path: &Path, ready: Sender<Result<MfMeta>>) {
        let _com = ComGuard::init();
        let _mf = match MfGuard::new() {
            Ok(guard) => guard,
            Err(error) => {
                let _ = ready.send(Err(error));
                return;
            }
        };
        let reader = match Reader::open(path) {
            Ok(reader) => reader,
            Err(error) => {
                let _ = ready.send(Err(error));
                return;
            }
        };
        let meta = MfMeta {
            channels: reader.channels as u16,
            sample_rate: reader.rate,
            total_duration: reader.total_duration,
        };
        if ready.send(Ok(meta)).is_err() {
            return;
        }

        let mut worker = Self { shared, reader };
        worker.main();
    }

    fn main(&mut self) {
        loop {
            if self.shared.quit.load(Ordering::Relaxed) {
                break;
            }

            let seek = {
                let mut state = self.shared.state.lock_ok();
                state.seek.take()
            };
            if let Some(secs) = seek {
                self.reader.seek(secs);
                let mut state = self.shared.state.lock_ok();
                state.samples.clear();
                state.ended = false;
                state.error = None;
                state.seek_done = state.seek_epoch;
                drop(state);
                self.shared.wake.notify_all();
                continue;
            }

            let (buffered, finished) = {
                let state = self.shared.state.lock_ok();
                (state.samples.len(), state.ended || state.error.is_some())
            };
            if finished {
                self.wait(IDLE_WAIT);
                continue;
            }

            let max_samples = (self.reader.rate as usize)
                .saturating_mul(self.reader.channels as usize)
                .saturating_mul(BUFFER_SECS as usize)
                .max(1);
            if buffered >= max_samples {
                self.wait(IDLE_WAIT);
                continue;
            }

            let epoch = self.shared.state.lock_ok().seek_epoch;
            match self.reader.next_chunk() {
                Ok(Some(samples)) => {
                    if samples.is_empty() {
                        self.wait(Duration::from_millis(2));
                        continue;
                    }
                    let mut state = self.shared.state.lock_ok();
                    // Перемотка могла прийти, пока пакет декодировался.
                    if state.seek_epoch == epoch && state.seek.is_none() {
                        state.samples.extend(samples);
                        drop(state);
                        self.shared.wake.notify_all();
                    }
                }
                Ok(None) => {
                    let mut state = self.shared.state.lock_ok();
                    state.ended = true;
                    drop(state);
                    self.shared.wake.notify_all();
                }
                Err(error) => {
                    log::warn!("Media Foundation audio decode error: {error}");
                    let mut state = self.shared.state.lock_ok();
                    state.error = Some(format!("{error}"));
                    state.ended = true;
                    drop(state);
                    self.shared.wake.notify_all();
                }
            }
        }
    }

    fn wait(&self, timeout: Duration) {
        let guard = self.shared.state.lock_ok();
        let _ = self.shared.wake.wait_timeout(guard, timeout);
    }
}

/// `MFStartup`/`MFShutdown`, парные на поток-воркер.
pub(crate) struct MfGuard;

impl MfGuard {
    pub(crate) fn new() -> Result<Self> {
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) }.context("MFStartup")?;
        Ok(Self)
    }
}

impl Drop for MfGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
        }
    }
}

/// Инициализация COM (MTA) на поток-воркер.
pub(crate) struct ComGuard {
    initialized: bool,
}

impl ComGuard {
    pub(crate) fn init() -> Self {
        // S_FALSE (уже MTA) — тоже успех; при RPC_E_CHANGED_MODE поток уже
        // принадлежит другому апартаменту, и CoUninitialize вызывать нельзя.
        let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
        Self { initialized }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.initialized {
            unsafe { CoUninitialize() };
        }
    }
}

struct Reader {
    reader: IMFSourceReader,
    stream: u32,
    rate: u32,
    channels: u32,
    format: SampleFormat,
    total_duration: Option<Duration>,
}

impl Reader {
    fn open(path: &Path) -> Result<Self> {
        use std::os::windows::ffi::OsStrExt;
        // Media Foundation ждёт URL/абсолютный путь: относительный аргумент
        // командной строки иначе может не открыться. `canonicalize` не
        // используем — префикс `\\?\` MF не понимает.
        let path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .map(|cwd| cwd.join(path))
                .unwrap_or_else(|_| path.to_path_buf())
        };
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        let mut attribute_store = None;
        unsafe { MFCreateAttributes(&mut attribute_store, 1) }
            .context("MFCreateAttributes for audio reader")?;
        let attribute_store =
            attribute_store.context("MFCreateAttributes returned no attribute store")?;

        let reader: IMFSourceReader =
            unsafe { MFCreateSourceReaderFromURL(PCWSTR(wide.as_ptr()), &attribute_store) }
                .with_context(|| format!("open {} through Media Foundation", path.display()))?;

        let stream = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
        let all = MF_SOURCE_READER_ALL_STREAMS.0 as u32;

        let native = unsafe {
            reader.SetStreamSelection(all, false)?;
            if reader.SetStreamSelection(stream, true).is_err() {
                return Err(anyhow!("no audio stream in {}", path.display()));
            }
            reader
                .GetNativeMediaType(stream, 0)
                .with_context(|| format!("no audio stream in {}", path.display()))?
        };
        let native_attrs: IMFAttributes = native.cast()?;
        let (native_rate, native_channels, native_bits) = unsafe {
            (
                native_attrs
                    .GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)
                    .unwrap_or(48_000),
                native_attrs
                    .GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)
                    .unwrap_or(2),
                native_attrs
                    .GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE)
                    .unwrap_or(16),
            )
        };

        configure_output(&reader, stream, native_rate, native_channels, native_bits)?;

        let current = unsafe { reader.GetCurrentMediaType(stream)? };
        let attrs: IMFAttributes = current.cast()?;
        let (rate, channels, bits, subtype) = unsafe {
            (
                attrs
                    .GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)
                    .unwrap_or(native_rate),
                attrs
                    .GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)
                    .unwrap_or(native_channels),
                attrs
                    .GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE)
                    .unwrap_or(native_bits),
                attrs.GetGUID(&MF_MT_SUBTYPE)?,
            )
        };
        let format = if subtype == MFAudioFormat_Float {
            SampleFormat::F32
        } else if subtype == MFAudioFormat_PCM {
            match bits {
                8 => SampleFormat::U8,
                24 => SampleFormat::S24,
                32 => SampleFormat::S32,
                _ => SampleFormat::S16,
            }
        } else {
            return Err(anyhow!(
                "Media Foundation returned unsupported audio format {subtype:?}"
            ));
        };
        if rate == 0 || channels == 0 {
            return Err(anyhow!("Media Foundation returned empty audio format"));
        }

        let total_duration = unsafe {
            reader
                .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
                .ok()
                .and_then(|value| prop_duration(&value))
        };

        log::info!(
            "Media Foundation audio: {rate} Hz, {channels} ch, {bits}-bit, {:?}, {:.3} s",
            format,
            total_duration.map(|d| d.as_secs_f64()).unwrap_or(0.0)
        );

        Ok(Self {
            reader,
            stream,
            rate,
            channels,
            format,
            total_duration,
        })
    }

    fn seek(&mut self, secs: f64) {
        let mut value = PROPVARIANT::default();
        unsafe {
            let inner = &mut value.Anonymous.Anonymous;
            inner.vt = VT_I8;
            inner.Anonymous.hVal = (secs.max(0.0) * 10_000_000.0).round() as i64;
            if let Err(error) = self.reader.SetCurrentPosition(&GUID::zeroed(), &value) {
                log::warn!("Media Foundation audio: seek to {secs:.3}s failed: {error}");
            }
        }
    }

    fn next_chunk(&mut self) -> windows::core::Result<Option<Vec<f32>>> {
        let mut flags = 0u32;
        let mut timestamp = 0i64;
        let mut sample = None;
        unsafe {
            self.reader.ReadSample(
                self.stream,
                0,
                None,
                Some(&mut flags),
                Some(&mut timestamp),
                Some(&mut sample),
            )?;
        }
        let _ = timestamp;
        if flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
            return Ok(None);
        }
        let Some(sample) = sample else {
            return Ok(Some(Vec::new()));
        };

        let buffer = unsafe { sample.ConvertToContiguousBuffer()? };
        let mut ptr: *mut u8 = std::ptr::null_mut();
        let mut length = 0u32;
        unsafe { buffer.Lock(&mut ptr, None, Some(&mut length))? };
        if length == 0 {
            length = unsafe { buffer.GetCurrentLength().unwrap_or(0) };
        }
        let samples = if ptr.is_null() || length == 0 {
            Vec::new()
        } else {
            let data = unsafe { std::slice::from_raw_parts(ptr, length as usize) };
            convert(data, self.format)
        };
        let _ = unsafe { buffer.Unlock() };
        Ok(Some(samples))
    }
}

/// Подбирает выходной формат SourceReader. Сначала просим PCM в нативной
/// частоте/каналах, затем — более простые варианты: разные декодеры
/// (ALAC, Opus, AC-3) принимают разные наборы атрибутов.
fn configure_output(
    reader: &IMFSourceReader,
    stream: u32,
    rate: u32,
    channels: u32,
    bits: u32,
) -> Result<()> {
    let attempts = [
        (MFAudioFormat_PCM, Some((rate, channels, bits))),
        (MFAudioFormat_PCM, Some((rate, channels, 16))),
        (MFAudioFormat_PCM, Some((rate, channels, 0))),
        (MFAudioFormat_Float, Some((rate, channels, 32))),
        (MFAudioFormat_PCM, None),
        (MFAudioFormat_Float, None),
    ];

    let mut last_error = None;
    for (subtype, params) in attempts {
        match build_output_type(&subtype, params) {
            Ok(output) => match unsafe { reader.SetCurrentMediaType(stream, None, &output) } {
                Ok(()) => return Ok(()),
                Err(error) => last_error = Some(error),
            },
            Err(error) => last_error = Some(error),
        }
    }
    Err(anyhow!(
        "Media Foundation cannot convert audio to PCM: {}",
        last_error
            .map(|error| error.to_string())
            .unwrap_or_else(|| "unknown error".to_owned())
    ))
}

fn build_output_type(
    subtype: &GUID,
    params: Option<(u32, u32, u32)>,
) -> windows::core::Result<IMFMediaType> {
    let output = unsafe { MFCreateMediaType()? };
    unsafe {
        output.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        output.SetGUID(&MF_MT_SUBTYPE, subtype)?;
    }
    if let Some((rate, channels, bits)) = params {
        if rate > 0 {
            unsafe { output.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate)? };
        }
        if channels > 0 {
            unsafe { output.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels)? };
        }
        if bits > 0 {
            unsafe {
                output.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, bits)?;
                output.SetUINT32(
                    &MF_MT_AUDIO_BLOCK_ALIGNMENT,
                    channels.saturating_mul(bits / 8).max(1),
                )?;
            }
        }
    }
    Ok(output)
}

fn prop_duration(value: &PROPVARIANT) -> Option<Duration> {
    unsafe {
        let inner = &value.Anonymous.Anonymous;
        let ticks = match inner.vt {
            VT_UI8 => inner.Anonymous.uhVal,
            VT_I8 if inner.Anonymous.hVal > 0 => inner.Anonymous.hVal as u64,
            _ => return None,
        };
        if ticks == 0 {
            None
        } else {
            Some(Duration::from_secs_f64(ticks as f64 / 10_000_000.0))
        }
    }
}

fn convert(data: &[u8], format: SampleFormat) -> Vec<f32> {
    match format {
        SampleFormat::F32 => data
            .as_chunks::<4>()
            .0
            .iter()
            .map(|bytes| f32::from_le_bytes(*bytes))
            .collect(),
        SampleFormat::S32 => data
            .as_chunks::<4>()
            .0
            .iter()
            .map(|bytes| i32::from_le_bytes(*bytes) as f32 / 2_147_483_648.0)
            .collect(),
        SampleFormat::S24 => data
            .as_chunks::<3>()
            .0
            .iter()
            .map(|bytes| {
                (i32::from_le_bytes([0, bytes[0], bytes[1], bytes[2]]) >> 8) as f32 / 8_388_608.0
            })
            .collect(),
        SampleFormat::S16 => data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|bytes| i16::from_le_bytes(*bytes) as f32 / 32_768.0)
            .collect(),
        SampleFormat::U8 => data
            .iter()
            .map(|&byte| (byte as f32 - 128.0) / 128.0)
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Реальный файл с кодеком, который умеет только Media Foundation.
    ///
    /// Сначала берётся `WP_AUDIO_MF`, затем тестовый `HXKY2003.MOV`
    /// (H.264 + ALAC) из корня проекта. Если файла нет (чистый checkout/CI),
    /// тест пропускается — как и видео-тест в `wp-video`.
    fn sample_path() -> Option<std::path::PathBuf> {
        if let Some(path) = std::env::var_os("WP_AUDIO_MF") {
            return Some(std::path::PathBuf::from(path));
        }
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let candidate = root.join("HXKY2003.MOV");
        candidate.is_file().then_some(candidate)
    }

    #[test]
    fn decodes_and_seeks_real_file_if_available() {
        let Some(path) = sample_path() else {
            eprintln!("skip: set WP_AUDIO_MF or put HXKY2003.MOV in the project root");
            return;
        };
        let mut source = MfAudioSource::open(&path).expect("open through Media Foundation");
        let rate = source.sample_rate() as usize;
        let channels = source.channels() as usize;
        assert!(rate > 0 && channels > 0);

        let first: Vec<f32> = source.by_ref().take(rate * channels / 2).collect();
        assert_eq!(first.len(), rate * channels / 2);
        let peak = first
            .iter()
            .fold(0.0f32, |acc, sample| acc.max(sample.abs()));
        assert!(peak > 0.0, "decoded audio is silent");

        source
            .try_seek(Duration::from_secs(2))
            .expect("seek through Media Foundation");
        let after: Vec<f32> = source.by_ref().take(rate * channels / 2).collect();
        assert_eq!(after.len(), rate * channels / 2);
        let peak = after
            .iter()
            .fold(0.0f32, |acc, sample| acc.max(sample.abs()));
        assert!(peak > 0.0, "no audio after seek");
    }
}
