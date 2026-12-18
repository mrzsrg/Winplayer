//! Запись с микрофона для кнопки «ЗАПИСЬ» магнитофона «Нота».
//!
//! Захват идёт в отдельном потоке через `cpal` (вход по умолчанию), поэтому
//! не блокирует воспроизведение и UI. Уровни регуляторов «ЗАПИСЬ» каналов
//! I/II применяются к входному сигналу в реальном времени; по тому же сигналу
//! после регуляторов считается VU записи. PCM16 стерео кодируется в AAC-LC
//! (`.m4a`) через Windows Media Foundation; если настроить AAC не удалось,
//! запись сохраняется как WAV PCM16.

use std::fs::{self, File};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, SizedSample, Stream, StreamConfig};

use super::*;

/// Итог завершённой записи: путь к готовому файлу и длительность либо ошибка.
#[derive(Clone, Debug)]
pub struct RecordingResult {
    pub path: Option<PathBuf>,
    pub duration_secs: f64,
    pub error: Option<String>,
}

/// Управление фоновым потоком записи, которым владеет `AudioPlayer`.
pub(crate) struct RecorderHandle {
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl RecorderHandle {
    /// Запускает поток записи в `dir`.
    pub(crate) fn start(state: Arc<AudioState>, dir: PathBuf) -> std::io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let join = thread::Builder::new()
            .name("wp-recorder".to_owned())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run_recording(&state, &dir, &thread_stop)
                }))
                .unwrap_or_else(|_| RecordingResult {
                    path: None,
                    duration_secs: 0.0,
                    error: Some("Запись прервана внутренней ошибкой".to_owned()),
                });
                state.finish_recording(result);
            })?;
        Ok(Self {
            stop,
            join: Some(join),
        })
    }

    pub(crate) fn stop(&self) {
        self.stop.store(true, Ordering::Release);
    }

    pub(crate) fn is_finished(&self) -> bool {
        self.join.as_ref().is_none_or(JoinHandle::is_finished)
    }

    pub(crate) fn join(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for RecorderHandle {
    fn drop(&mut self) {
        self.join();
    }
}

/// Постоянные времени стрелки VU — те же, что у метра воспроизведения.
const METER_ATTACK_SECONDS: f32 = 0.03;
const METER_RELEASE_SECONDS: f32 = 0.35;
/// Шумовой порог метра (−50 дБFS): тише — стрелка стоит в покое.
const METER_GATE_RMS: f32 = 0.003_162_3;
/// Постоянная времени сглаживания регуляторов записи.
const GAIN_RAMP_SECONDS: f32 = 0.003;

/// Порог Media Foundation AAC: битрейт 128 кбит/с, PCM16.
const AAC_BYTES_PER_SECOND: u32 = 16_000;
/// Сколько стерео-кадров PCM копим перед одной выборкой `WriteSample`.
const AAC_CHUNK_FRAMES: usize = 4096;

fn timestamp_stamp() -> String {
    #[cfg(windows)]
    {
        let time = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        format!(
            "{:04}-{:02}-{:02}_{:02}-{:02}-{:02}",
            time.wYear, time.wMonth, time.wDay, time.wHour, time.wMinute, time.wSecond
        )
    }
    #[cfg(not(windows))]
    {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        format!("{secs}")
    }
}

/// Уникальная основа имени файла записи в `dir`.
fn choose_stem(dir: &Path) -> PathBuf {
    let stamp = timestamp_stamp();
    for index in 0..10_000u32 {
        let name = if index == 0 {
            format!("Запись_{stamp}")
        } else {
            format!("Запись_{stamp}_{}", index + 1)
        };
        let stem = dir.join(name);
        if !stem.with_extension("m4a").exists() && !stem.with_extension("wav").exists() {
            return stem;
        }
    }
    dir.join("Запись")
}

fn part_path(final_path: &Path) -> PathBuf {
    let mut name = final_path.as_os_str().to_os_string();
    name.push(".part");
    PathBuf::from(name)
}

enum Encoder {
    #[cfg(windows)]
    Aac(AacWriter),
    Wav(WavWriter),
}

impl Encoder {
    fn write_pcm(&mut self, pcm: &[i16]) -> Result<(), String> {
        match self {
            #[cfg(windows)]
            Self::Aac(writer) => writer.write_pcm(pcm),
            Self::Wav(writer) => writer.write_pcm(pcm),
        }
    }

    fn frames(&self) -> u64 {
        match self {
            #[cfg(windows)]
            Self::Aac(writer) => writer.frames_written,
            Self::Wav(writer) => writer.frames_written,
        }
    }

    fn finish(self) -> Result<(), String> {
        match self {
            #[cfg(windows)]
            Self::Aac(writer) => writer.finish(),
            Self::Wav(writer) => writer.finish(),
        }
    }
}

/// WAV PCM16 стерео: простой запасной путь, если AAC недоступен.
struct WavWriter {
    file: File,
    sample_rate: u32,
    frames_written: u64,
}

impl WavWriter {
    fn create(path: &Path, sample_rate: u32) -> Result<Self, String> {
        let mut file =
            File::create(path).map_err(|error| format!("не удалось создать файл записи: {error}"))?;
        file.write_all(&wav_header(sample_rate, 0))
            .map_err(|error| format!("не удалось записать заголовок WAV: {error}"))?;
        Ok(Self {
            file,
            sample_rate,
            frames_written: 0,
        })
    }

    fn write_pcm(&mut self, pcm: &[i16]) -> Result<(), String> {
        let mut bytes = Vec::with_capacity(pcm.len() * 2);
        for sample in pcm {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        self.file
            .write_all(&bytes)
            .map_err(|error| format!("ошибка записи WAV: {error}"))?;
        self.frames_written += (pcm.len() / 2) as u64;
        Ok(())
    }

    fn finish(mut self) -> Result<(), String> {
        let data_bytes = self.frames_written.saturating_mul(4);
        if data_bytes > u32::MAX as u64 {
            return Err("запись слишком длинная для WAV (больше 4 ГБ)".to_owned());
        }
        let header = wav_header(self.sample_rate, data_bytes as u32);
        self.file
            .seek(SeekFrom::Start(0))
            .map_err(|error| format!("ошибка финализации WAV: {error}"))?;
        self.file
            .write_all(&header)
            .map_err(|error| format!("ошибка финализации WAV: {error}"))?;
        self.file
            .flush()
            .map_err(|error| format!("ошибка финализации WAV: {error}"))?;
        Ok(())
    }
}

fn wav_header(sample_rate: u32, data_bytes: u32) -> [u8; 44] {
    let mut header = [0u8; 44];
    header[0..4].copy_from_slice(b"RIFF");
    header[4..8].copy_from_slice(&(36u32.saturating_add(data_bytes)).to_le_bytes());
    header[8..12].copy_from_slice(b"WAVE");
    header[12..16].copy_from_slice(b"fmt ");
    header[16..20].copy_from_slice(&16u32.to_le_bytes());
    header[20..22].copy_from_slice(&1u16.to_le_bytes()); // PCM
    header[22..24].copy_from_slice(&2u16.to_le_bytes()); // stereo
    header[24..28].copy_from_slice(&sample_rate.to_le_bytes());
    header[28..32].copy_from_slice(&sample_rate.saturating_mul(4).to_le_bytes());
    header[32..34].copy_from_slice(&4u16.to_le_bytes()); // block align
    header[34..36].copy_from_slice(&16u16.to_le_bytes()); // bits per sample
    header[36..40].copy_from_slice(b"data");
    header[40..44].copy_from_slice(&data_bytes.to_le_bytes());
    header
}

#[cfg(windows)]
struct AacWriter {
    writer: windows::Win32::Media::MediaFoundation::IMFSinkWriter,
    stream_index: u32,
    sample_rate: u32,
    frames_written: u64,
    pending: Vec<i16>,
}

#[cfg(windows)]
impl AacWriter {
    fn create(path: &Path, sample_rate: u32) -> Result<Self, String> {
        use windows::Win32::Media::MediaFoundation::{
            IMFAttributes, IMFByteStream, MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, MF_MT_AAC_PAYLOAD_TYPE,
            MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE,
            MF_MT_AUDIO_BLOCK_ALIGNMENT, MF_MT_AUDIO_CHANNEL_MASK, MF_MT_AUDIO_NUM_CHANNELS,
            MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MFAudioFormat_AAC,
            MFAudioFormat_PCM, MFMediaType_Audio, MFCreateMediaType, MFCreateSinkWriterFromURL,
        };
        use windows::core::PCWSTR;

        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let writer = unsafe {
            MFCreateSinkWriterFromURL(
                PCWSTR(wide.as_ptr()),
                None::<&IMFByteStream>,
                None::<&IMFAttributes>,
            )
        }
        .map_err(|error| format!("MFCreateSinkWriterFromURL: {error}"))?;

        let output_type =
            unsafe { MFCreateMediaType() }.map_err(|error| format!("MFCreateMediaType: {error}"))?;
        unsafe {
            output_type
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)
                .and_then(|_| output_type.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC))
                .and_then(|_| output_type.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16))
                .and_then(|_| output_type.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, sample_rate))
                .and_then(|_| output_type.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2))
                .and_then(|_| output_type.SetUINT32(&MF_MT_AUDIO_CHANNEL_MASK, 3))
                .and_then(|_| {
                    output_type.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, AAC_BYTES_PER_SECOND)
                })
                .and_then(|_| output_type.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0))
                .and_then(|_| {
                    output_type.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29)
                })
        }
        .map_err(|error| format!("настройка типа AAC: {error}"))?;

        let stream_index = unsafe { writer.AddStream(&output_type) }
            .map_err(|error| format!("AddStream AAC: {error}"))?;

        let input_type =
            unsafe { MFCreateMediaType() }.map_err(|error| format!("MFCreateMediaType: {error}"))?;
        unsafe {
            input_type
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)
                .and_then(|_| input_type.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM))
                .and_then(|_| input_type.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16))
                .and_then(|_| input_type.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, sample_rate))
                .and_then(|_| input_type.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2))
                .and_then(|_| input_type.SetUINT32(&MF_MT_AUDIO_CHANNEL_MASK, 3))
                .and_then(|_| input_type.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4))
                .and_then(|_| {
                    input_type
                        .SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, sample_rate.saturating_mul(4))
                })
        }
        .map_err(|error| format!("настройка типа PCM: {error}"))?;

        unsafe {
            writer.SetInputMediaType(stream_index, &input_type, None::<&IMFAttributes>)
        }
        .map_err(|error| format!("SetInputMediaType AAC: {error}"))?;
        unsafe { writer.BeginWriting() }
            .map_err(|error| format!("BeginWriting AAC: {error}"))?;

        Ok(Self {
            writer,
            stream_index,
            sample_rate,
            frames_written: 0,
            pending: Vec::with_capacity(AAC_CHUNK_FRAMES * 2),
        })
    }

    fn write_pcm(&mut self, pcm: &[i16]) -> Result<(), String> {
        self.pending.extend_from_slice(pcm);
        while self.pending.len() >= AAC_CHUNK_FRAMES * 2 {
            let chunk: Vec<i16> = self.pending.drain(..AAC_CHUNK_FRAMES * 2).collect();
            self.write_sample(&chunk)?;
        }
        Ok(())
    }

    fn write_sample(&mut self, pcm: &[i16]) -> Result<(), String> {
        use windows::Win32::Media::MediaFoundation::{
            MFCreateMemoryBuffer, MFCreateSample,
        };
        let frames = (pcm.len() / 2) as u64;
        let bytes: usize = pcm.len() * 2;
        let buffer = unsafe { MFCreateMemoryBuffer(bytes as u32) }
            .map_err(|error| format!("MFCreateMemoryBuffer: {error}"))?;
        let mut ptr: *mut u8 = std::ptr::null_mut();
        unsafe {
            buffer
                .Lock(&mut ptr, None, None)
                .map_err(|error| format!("Lock: {error}"))?;
            std::ptr::copy_nonoverlapping(pcm.as_ptr() as *const u8, ptr, bytes);
            buffer.Unlock().map_err(|error| format!("Unlock: {error}"))?;
            buffer
                .SetCurrentLength(bytes as u32)
                .map_err(|error| format!("SetCurrentLength: {error}"))?;
        }
        let sample = unsafe { MFCreateSample() }.map_err(|error| format!("MFCreateSample: {error}"))?;
        unsafe {
            sample
                .AddBuffer(&buffer)
                .map_err(|error| format!("AddBuffer: {error}"))?;
        }
        let start_100ns = self.ticks(self.frames_written);
        let end_100ns = self.ticks(self.frames_written + frames);
        let duration_100ns = (end_100ns - start_100ns).max(1);
        unsafe {
            sample
                .SetSampleTime(start_100ns)
                .and_then(|_| sample.SetSampleDuration(duration_100ns))
                .and_then(|_| self.writer.WriteSample(self.stream_index, &sample))
        }
        .map_err(|error| format!("WriteSample AAC: {error}"))?;
        self.frames_written += frames;
        Ok(())
    }

    fn ticks(&self, frames: u64) -> i64 {
        ((frames as u128 * 10_000_000) / self.sample_rate.max(1) as u128) as i64
    }

    fn finish(mut self) -> Result<(), String> {
        if !self.pending.is_empty() {
            let chunk = std::mem::take(&mut self.pending);
            self.write_sample(&chunk)?;
        }
        unsafe { self.writer.Finalize() }.map_err(|error| format!("Finalize AAC: {error}"))?;
        Ok(())
    }
}

#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;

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

fn run_recording(state: &Arc<AudioState>, dir: &Path, stop: &Arc<AtomicBool>) -> RecordingResult {
    match try_record(state, dir, stop) {
        Ok(result) => {
            log::info!(
                "Recording finished: {} ({:.2}s)",
                result
                    .path
                    .as_deref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| "no file".to_owned()),
                result.duration_secs
            );
            result
        }
        Err(error) => {
            log::error!("Recording failed: {error}");
            RecordingResult {
                path: None,
                duration_secs: 0.0,
                error: Some(error),
            }
        }
    }
}

fn try_record(
    state: &Arc<AudioState>,
    dir: &Path,
    stop: &Arc<AtomicBool>,
) -> Result<RecordingResult, String> {
    #[cfg(not(windows))]
    {
        let _ = (state, dir, stop);
        return Err("Запись с микрофона поддерживается только в Windows".to_owned());
    }

    #[cfg(windows)]
    {
        let _com = mf_source::ComGuard::init();
        let _mf = mf_source::MfGuard::new().map_err(|error| format!("Media Foundation: {error}"))?;

        fs::create_dir_all(dir)
            .map_err(|error| format!("не удалось создать папку записей: {error}"))?;

        let host = cpal::default_host();
        let device = host
            .default_input_device()
            .ok_or_else(|| "микрофон не найден".to_owned())?;
        let supported = device
            .default_input_config()
            .map_err(|error| format!("не удалось получить настройки микрофона: {error}"))?;
        let sample_rate = supported.sample_rate().0.max(1);
        let input_channels = supported.channels() as usize;
        let sample_format = supported.sample_format();
        let config: StreamConfig = supported.config();

        let stem = choose_stem(dir);
        let m4a_final = stem.with_extension("m4a");
        let m4a_part = part_path(&m4a_final);
        let (mut encoder, final_path, part_path, format_name) =
            match AacWriter::create(&m4a_part, sample_rate) {
                Ok(writer) => (
                    Encoder::Aac(writer),
                    m4a_final,
                    m4a_part,
                    "M4A/AAC",
                ),
                Err(aac_error) => {
                    log::warn!("AAC unavailable ({aac_error}); falling back to WAV");
                    let _ = fs::remove_file(&m4a_part);
                    let wav_final = stem.with_extension("wav");
                    let wav_part = part_path(&wav_final);
                    let writer = WavWriter::create(&wav_part, sample_rate)?;
                    (Encoder::Wav(writer), wav_final, wav_part, "WAV")
                }
            };

        let (chunk_tx, chunk_rx) = mpsc::channel::<Vec<i16>>();
        let stream_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let callback_state = Arc::clone(state);
        let callback_error = Arc::clone(&stream_error);
        let callback_stop = Arc::clone(stop);
        let stream_result = match sample_format {
            SampleFormat::F32 => build_input_stream::<f32>(
                &device,
                &config,
                sample_rate,
                input_channels,
                callback_state,
                chunk_tx,
                callback_error,
                callback_stop,
            ),
            SampleFormat::I16 => build_input_stream::<i16>(
                &device,
                &config,
                sample_rate,
                input_channels,
                callback_state,
                chunk_tx,
                callback_error,
                callback_stop,
            ),
            SampleFormat::U16 => build_input_stream::<u16>(
                &device,
                &config,
                sample_rate,
                input_channels,
                callback_state,
                chunk_tx,
                callback_error,
                callback_stop,
            ),
            other => Err(format!("формат микрофона {other} не поддерживается")),
        };
        let stream = match stream_result {
            Ok(stream) => stream,
            Err(error) => {
                drop(encoder);
                let _ = fs::remove_file(&part_path);
                return Err(error);
            }
        };
        if let Err(error) = stream.play() {
            drop(stream);
            drop(encoder);
            let _ = fs::remove_file(&part_path);
            return Err(format!("не удалось запустить захват микрофона: {error}"));
        }
        log::info!(
            "Recording started: {format_name}, {sample_rate} Hz, input {} ch ({sample_format}) -> {}",
            input_channels,
            final_path.display()
        );

        let mut write_error: Option<String> = None;
        while !stop.load(Ordering::Acquire) {
            match chunk_rx.recv_timeout(Duration::from_millis(20)) {
                Ok(pcm) => {
                    if let Err(error) = encoder.write_pcm(&pcm) {
                        write_error = Some(error);
                        break;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }

        // Сначала останавливаем поток ввода, затем дописываем то, что
        // успело прийти в канал до его остановки.
        drop(stream);
        state.record_meter_l.store(0, Ordering::Relaxed);
        state.record_meter_r.store(0, Ordering::Relaxed);
        if write_error.is_none() {
            while let Ok(pcm) = chunk_rx.try_recv() {
                if let Err(error) = encoder.write_pcm(&pcm) {
                    write_error = Some(error);
                    break;
                }
            }
        }

        if let Some(error) = write_error {
            drop(encoder);
            let _ = fs::remove_file(&part_path);
            return Err(error);
        }
        if let Some(error) = stream_error.lock().unwrap_or_else(|e| e.into_inner()).take() {
            drop(encoder);
            let _ = fs::remove_file(&part_path);
            return Err(error);
        }

        let frames = encoder.frames();
        if let Err(error) = encoder.finish() {
            let _ = fs::remove_file(&part_path);
            return Err(error);
        }
        fs::rename(&part_path, &final_path)
            .map_err(|error| format!("не удалось сохранить запись: {error}"))?;
        Ok(RecordingResult {
            path: Some(final_path),
            duration_secs: frames as f64 / sample_rate as f64,
            error: None,
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn build_input_stream<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    sample_rate: u32,
    input_channels: usize,
    state: Arc<AudioState>,
    chunk_tx: mpsc::Sender<Vec<i16>>,
    stream_error: Arc<Mutex<Option<String>>>,
    stop: Arc<AtomicBool>,
) -> Result<Stream, String>
where
    T: SizedSample,
    f32: cpal::FromSample<T>,
{
    let channels = input_channels.max(1);
    let gain_coeff = 1.0 - (-1.0 / (sample_rate as f32 * GAIN_RAMP_SECONDS)).exp();
    let mut gain_l = f32::from_bits(state.record_left_bits.load(Ordering::Relaxed)).clamp(0.0, 1.0);
    let mut gain_r =
        f32::from_bits(state.record_right_bits.load(Ordering::Relaxed)).clamp(0.0, 1.0);
    let error_state = Arc::clone(&stream_error);
    let error_stop = Arc::clone(&stop);

    device
        .build_input_stream::<T, _, _>(
            config,
            move |data: &[T], _| {
                let frames = data.len() / channels;
                if frames == 0 {
                    return;
                }
                let target_l =
                    f32::from_bits(state.record_left_bits.load(Ordering::Relaxed)).clamp(0.0, 1.0);
                let target_r =
                    f32::from_bits(state.record_right_bits.load(Ordering::Relaxed)).clamp(0.0, 1.0);
                let mut pcm = Vec::with_capacity(frames * 2);
                let mut energy_l = 0.0f64;
                let mut energy_r = 0.0f64;
                for frame in data.chunks_exact(channels) {
                    let left_in = frame[0].to_sample::<f32>();
                    let right_in = if channels > 1 {
                        frame[1].to_sample::<f32>()
                    } else {
                        left_in
                    };
                    gain_l += (target_l - gain_l) * gain_coeff;
                    gain_r += (target_r - gain_r) * gain_coeff;
                    let left = (left_in * gain_l).clamp(-1.0, 1.0);
                    let right = (right_in * gain_r).clamp(-1.0, 1.0);
                    energy_l += (left as f64) * (left as f64);
                    energy_r += (right as f64) * (right as f64);
                    pcm.push((left * 32_767.0).round() as i16);
                    pcm.push((right * 32_767.0).round() as i16);
                }
                let dt = frames as f32 / sample_rate as f32;
                let attack = (-dt / METER_ATTACK_SECONDS).exp();
                let release = (-dt / METER_RELEASE_SECONDS).exp();
                let rms_l = (energy_l / frames as f64).sqrt() as f32;
                let rms_r = (energy_r / frames as f64).sqrt() as f32;
                update_meter(&state.record_meter_l, rms_l, attack, release);
                update_meter(&state.record_meter_r, rms_r, attack, release);
                let _ = chunk_tx.send(pcm);
            },
            move |error| {
                log::error!("Microphone input stream error: {error}");
                let mut slot = error_state.lock().unwrap_or_else(|e| e.into_inner());
                if slot.is_none() {
                    *slot = Some(format!("ошибка микрофона: {error}"));
                }
                error_stop.store(true, Ordering::Release);
            },
            None,
        )
        .map_err(|error| format!("не удалось открыть микрофон: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_header_describes_pcm16_stereo() {
        let header = wav_header(48_000, 400);
        assert_eq!(&header[0..4], b"RIFF");
        assert_eq!(
            u32::from_le_bytes(header[4..8].try_into().unwrap()),
            36 + 400
        );
        assert_eq!(&header[8..12], b"WAVE");
        assert_eq!(&header[12..16], b"fmt ");
        assert_eq!(u32::from_le_bytes(header[16..20].try_into().unwrap()), 16);
        assert_eq!(u16::from_le_bytes(header[20..22].try_into().unwrap()), 1);
        assert_eq!(u16::from_le_bytes(header[22..24].try_into().unwrap()), 2);
        assert_eq!(
            u32::from_le_bytes(header[24..28].try_into().unwrap()),
            48_000
        );
        assert_eq!(
            u32::from_le_bytes(header[28..32].try_into().unwrap()),
            192_000
        );
        assert_eq!(u16::from_le_bytes(header[32..34].try_into().unwrap()), 4);
        assert_eq!(u16::from_le_bytes(header[34..36].try_into().unwrap()), 16);
        assert_eq!(&header[36..40], b"data");
        assert_eq!(
            u32::from_le_bytes(header[40..44].try_into().unwrap()),
            400
        );
    }

    #[test]
    fn part_path_appends_part_after_extension() {
        let path = part_path(Path::new("C:/Recordings/Запись_2026.m4a"));
        assert_eq!(
            path.file_name().unwrap().to_string_lossy(),
            "Запись_2026.m4a.part"
        );
    }

    #[test]
    fn wav_writer_finalizes_data_size() {
        let dir = std::env::temp_dir().join(format!(
            "winplayer-recorder-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("record.wav");
        let mut writer = WavWriter::create(&path, 8000).expect("create wav");
        writer
            .write_pcm(&[1000, -1000, 2000, -2000])
            .expect("write pcm");
        let frames = writer.frames_written;
        writer.finish().expect("finish wav");
        let bytes = fs::read(&path).expect("read wav");
        assert_eq!(frames, 2);
        assert_eq!(bytes.len(), 44 + 8);
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(bytes[40..44].try_into().unwrap()), 8);
        assert_eq!(i16::from_le_bytes(bytes[44..46].try_into().unwrap()), 1000);
        assert_eq!(
            i16::from_le_bytes(bytes[46..48].try_into().unwrap()),
            -1000
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
