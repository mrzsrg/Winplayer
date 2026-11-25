//! Диагностика loopback-захвата: пишет в устройство синус и одновременно
//! читает то, что отдаёт WASAPI loopback — тот же путь, которым OBS пишет
//! «Desktop Audio» / «Audio Output Capture».
//!
//! Симптом, ради которого написан пробник: система играет (звук слышен), а
//! записи OBS получаются цифровой тишиной (−91 dB). Loopback при этом не
//! падает: поток открывается, пакеты приходят, но внутри ровные нули. Так
//! выглядит эндпоинт, до микшера которого звук не доходит (APO в RAW-режиме,
//! виртуальные устройства вроде Nahimic/SteelSeries Sonar, либо приложения
//! играют в устройство другой роли — OBS берёт «по умолчанию» для системы,
//! плеер — для мультимедиа).
//!
//! Пробник печатает:
//! * id устройства по умолчанию для ролей console/multimedia/communications —
//!   если они разные, запись и воспроизведение идут в разные выходы;
//! * формат микса устройства;
//! * сколько пакетов и кадров прочитал loopback и пик в них.
//!
//! Трактовка: пик > 0 при ненулевом числе кадров — loopback исправен, причину
//! тишины надо искать в программе записи; пик 0 при живых пакетах — глухой
//! loopback (звук идёт мимо микшера эндпоинта); кадров нет вовсе — поток
//! стоит и устройство ничего не отдаёт.
//!
//! Запуск: `cargo run -p wp-audio --example loopback_probe -- [секунды] [амплитуда]`
//! По умолчанию 2 с и 0.5 по шкале.

#![cfg(windows)]

use std::ffi::c_void;
use std::ptr;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, IAudioCaptureClient, IAudioClient,
    IAudioRenderClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX,
    WAVEFORMATEXTENSIBLE, eCommunications, eConsole, eMultimedia, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::core::GUID;

/// `WAVE_FORMAT_EXTENSIBLE` из mmreg.h.
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
/// `KSDATAFORMAT_SUBTYPE_PCM`.
const SUBTYPE_PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
/// `KSDATAFORMAT_SUBTYPE_IEEE_FLOAT`.
const SUBTYPE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

/// Длительность буфера обоих потоков: 200 мс — с запасом на планировщик, чтобы
/// проба не зависела от точности `sleep`.
const BUFFER_HNS: i64 = 200 * 10_000;

/// Частота тестового тона. 1 кГц слышно и легко отличить от сетевого гула.
const TONE_HZ: f32 = 1000.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sample {
    F32,
    I32,
    I24,
    I16,
}

impl Sample {
    /// Пишет отсчёт в буфер устройства (little-endian, как в WASAPI).
    fn write(self, base: *mut u8, index: usize, sample: f32) {
        let sample = sample.clamp(-1.0, 1.0);
        unsafe {
            match self {
                Self::F32 => ptr::write_unaligned(base.add(index * 4).cast::<f32>(), sample),
                Self::I16 => ptr::write_unaligned(
                    base.add(index * 2).cast::<i16>(),
                    (sample * 32_767.0) as i16,
                ),
                Self::I24 => {
                    let value = (sample * 8_388_607.0) as i32;
                    let bytes = value.to_le_bytes();
                    ptr::copy_nonoverlapping(bytes.as_ptr(), base.add(index * 3), 3);
                }
                Self::I32 => ptr::write_unaligned(
                    base.add(index * 4).cast::<i32>(),
                    (sample * 2_147_483_647.0) as i32,
                ),
            }
        }
    }

    /// Обратное преобразование — для измерения пика в захваченных данных.
    fn read(self, base: *const u8, index: usize) -> f32 {
        unsafe {
            match self {
                Self::F32 => ptr::read_unaligned(base.add(index * 4).cast::<f32>()),
                Self::I16 => {
                    ptr::read_unaligned(base.add(index * 2).cast::<i16>()) as f32 / 32_768.0
                }
                Self::I24 => {
                    let bytes = [
                        *base.add(index * 3),
                        *base.add(index * 3 + 1),
                        *base.add(index * 3 + 2),
                        0,
                    ];
                    i32::from_le_bytes(bytes) as f32 / 8_388_608.0
                }
                Self::I32 => {
                    ptr::read_unaligned(base.add(index * 4).cast::<i32>()) as f32 / 2_147_483_648.0
                }
            }
        }
    }
}

/// Разбирает формат микса: частота, каналы и представление отсчёта.
///
/// `GetMixFormat` у Realtek/NVIDIA — обычно `WAVE_FORMAT_EXTENSIBLE` float32;
/// 16/24/32-битные PCM встречаются у драйверов, отдающих «сырой» микс.
fn describe(format: *const WAVEFORMATEX) -> Result<(u32, u16, Sample)> {
    let base = unsafe { *format };
    let rate = base.nSamplesPerSec;
    let channels = base.nChannels;
    let bits = base.wBitsPerSample;

    let sample = if base.wFormatTag == WAVE_FORMAT_EXTENSIBLE {
        let ext = unsafe { *format.cast::<WAVEFORMATEXTENSIBLE>() };
        let sub = ext.SubFormat;
        if sub == SUBTYPE_FLOAT {
            Sample::F32
        } else if sub == SUBTYPE_PCM {
            match bits {
                16 => Sample::I16,
                24 => Sample::I24,
                32 => Sample::I32,
                other => return Err(anyhow!("PCM {other} bits is not supported")),
            }
        } else {
            return Err(anyhow!("unsupported subformat {sub:?}"));
        }
    } else {
        match (base.wFormatTag, bits) {
            (3, 32) => Sample::F32,
            (1, 16) => Sample::I16,
            (1, 24) => Sample::I24,
            (1, 32) => Sample::I32,
            (tag, bits) => return Err(anyhow!("unsupported format tag {tag} / {bits} bits")),
        }
    };

    Ok((rate, channels, sample))
}

fn main() -> Result<()> {
    let seconds: f32 = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(2.0);
    let amplitude: f32 = std::env::args()
        .nth(2)
        .and_then(|value| value.parse().ok())
        .unwrap_or(0.5);

    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let result = run(seconds, amplitude);
    unsafe {
        CoUninitialize();
    }
    result
}

fn run(seconds: f32, amplitude: f32) -> Result<()> {
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
            .context("create MMDeviceEnumerator")?;

    // Роли: OBS берёт устройство «по умолчанию» для системы, медиаплееры — для
    // мультимедиа. Если id различаются, запись и воспроизведение идут в разные
    // выходы, и loopback честно пишет тишину.
    println!("== Устройства вывода по ролям ==");
    for (name, role) in [
        ("console", eConsole),
        ("multimedia", eMultimedia),
        ("communications", eCommunications),
    ] {
        match unsafe { enumerator.GetDefaultAudioEndpoint(eRender, role) } {
            Ok(device) => println!("  {name:<15} {}", endpoint_id(&device)?),
            Err(error) => println!("  {name:<15} <{error}>"),
        }
    }

    let device = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }
        .context("default render endpoint (eConsole)")?;
    let id = endpoint_id(&device)?;
    println!("\n== Тест loopback на {id} ==");

    // Формат микса берём у эндпоинта: loopback обязан открываться ровно в нём.
    let probe: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
        .context("activate IAudioClient for mix format")?;
    let mix = unsafe { probe.GetMixFormat() }.context("GetMixFormat")?;
    let described = describe(mix);
    if described.is_err() {
        unsafe {
            CoTaskMemFree(Some(mix as *const c_void));
        }
    }
    let (rate, channels, sample) = described?;
    println!("  mix: {rate} Hz, {channels} ch, {sample:?}");

    let render_client: IAudioClient =
        unsafe { device.Activate(CLSCTX_ALL, None) }.context("activate render IAudioClient")?;
    let capture_client: IAudioClient =
        unsafe { device.Activate(CLSCTX_ALL, None) }.context("activate capture IAudioClient")?;

    unsafe { render_client.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, BUFFER_HNS, 0, mix, None) }
        .context("Initialize render (shared)")?;
    unsafe {
        capture_client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK,
            BUFFER_HNS,
            0,
            mix,
            None,
        )
    }
    .context("Initialize loopback capture")?;

    // Формат скопирован движком при Initialize — освобождаем память движка.
    unsafe {
        CoTaskMemFree(Some(mix as *const c_void));
    }

    let render_buffer = unsafe { render_client.GetBufferSize() }.context("render GetBufferSize")?;
    let capture_buffer =
        unsafe { capture_client.GetBufferSize() }.context("capture GetBufferSize")?;
    println!("  buffers: render {render_buffer} frames, loopback {capture_buffer} frames");

    let render: IAudioRenderClient =
        unsafe { render_client.GetService() }.context("IAudioRenderClient")?;
    let capture: IAudioCaptureClient =
        unsafe { capture_client.GetService() }.context("IAudioCaptureClient")?;

    unsafe {
        render_client.Start().context("render Start")?;
        capture_client.Start().context("capture Start")?;
    }

    let step = std::f32::consts::TAU * TONE_HZ / rate as f32;
    let mut phase = 0.0f32;
    let mut packets = 0u32;
    let mut frames_read = 0u64;
    let mut peak = 0.0f32;
    let mut idle_polls = 0u32;

    let deadline = Instant::now() + Duration::from_secs_f32(seconds.max(0.5) + 0.3);
    while Instant::now() < deadline {
        // Рендер: добиваем буфер до конца — иначе тон будет рваным.
        let padding = unsafe { render_client.GetCurrentPadding() }.context("GetCurrentPadding")?;
        let free = render_buffer.saturating_sub(padding);
        if free > 0 {
            let data = unsafe { render.GetBuffer(free) }.context("render GetBuffer")?;
            fill(sample, data, free, channels, amplitude, &mut phase, step);
            unsafe { render.ReleaseBuffer(free, 0) }.context("render ReleaseBuffer")?;
        }

        // Захват: вычитываем все готовые пакеты.
        let mut available = unsafe { capture.GetNextPacketSize() }.context("GetNextPacketSize")?;
        if available == 0 {
            idle_polls += 1;
        }
        while available > 0 {
            let mut data: *mut u8 = ptr::null_mut();
            let mut frames = 0u32;
            let mut flags = 0u32;
            unsafe {
                capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, None)
                    .context("capture GetBuffer")?
            };
            if !data.is_null() && frames > 0 {
                packets += 1;
                frames_read += frames as u64;
                peak = peak.max(peak_of(sample, data, frames, channels));
            }
            unsafe { capture.ReleaseBuffer(frames) }.context("capture ReleaseBuffer")?;
            available = unsafe { capture.GetNextPacketSize() }.context("GetNextPacketSize")?;
        }

        thread::sleep(Duration::from_millis(5));
    }

    unsafe {
        let _ = render_client.Stop();
        let _ = capture_client.Stop();
    }

    let peak_db = if peak > 0.0 {
        format!("{:.1} dBFS", 20.0 * peak.log10())
    } else {
        "тишина (-inf dBFS)".to_string()
    };
    println!("\n== Результат ==");
    println!(
        "  пакетов: {packets}, кадров: {frames_read}, пик: {peak_db}, пустых опросов: {idle_polls}"
    );

    if frames_read == 0 {
        println!("  ВЕРДИКТ: loopback ничего не отдал — поток стоит, устройство не микширует.");
    } else if peak == 0.0 {
        println!(
            "  ВЕРДИКТ: loopback глухой — пакеты идут, но в них нули (звук мимо микшера эндпоинта)."
        );
    } else {
        println!("  ВЕРДИКТ: loopback исправен — тон {TONE_HZ} Гц вернулся с уровнем {peak_db}.");
    }
    Ok(())
}

fn endpoint_id(device: &IMMDevice) -> Result<String> {
    let id = unsafe { device.GetId() }.context("IMMDevice::GetId")?;
    Ok(String::from_utf16_lossy(unsafe { id.as_wide() }))
}

/// Заполняет `frames` кадров синусом; фаза переносится между вызовами, чтобы
/// на стыке буферов не было щелчка.
fn fill(
    sample: Sample,
    data: *mut u8,
    frames: u32,
    channels: u16,
    amplitude: f32,
    phase: &mut f32,
    step: f32,
) {
    let channels = channels.max(1) as usize;
    for frame in 0..frames as usize {
        let value = amplitude * phase.sin();
        *phase = (*phase + step) % std::f32::consts::TAU;
        for channel in 0..channels {
            sample.write(data, frame * channels + channel, value);
        }
    }
}

/// Максимальный модуль отсчёта во всём пакете.
fn peak_of(sample: Sample, data: *const u8, frames: u32, channels: u16) -> f32 {
    let samples = frames as usize * channels.max(1) as usize;
    let mut peak = 0.0f32;
    for index in 0..samples {
        peak = peak.max(sample.read(data, index).abs());
    }
    peak
}
