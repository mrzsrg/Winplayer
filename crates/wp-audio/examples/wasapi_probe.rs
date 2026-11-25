//! Диагностика WASAPI exclusive: какие форматы устройство реально играет.
//!
//! Симптом, ради которого написан пробник: поток «успешно» открывается и
//! `Start()` возвращает `Ok`, но `GetCurrentPadding` навсегда остаётся равен
//! размеру буфера — движок ничего не снимает, снаружи это выглядит как
//! «секунды идут, а звука нет».
//!
//! Для каждой пары (частота, формат) пробник открывает устройство, пишет в
//! буфер синус ~250 мс, затем молчит ещё 250 мс и смотрит, опустел ли буфер.
//! Опустевший буфер — поток действительно играл; полный — драйвер принял
//! формат, но не запустил поток.
//!
//! Запуск: `cargo run -p wp-audio --example wasapi_probe`

#![cfg(windows)]

use std::f32::consts::TAU;
use std::mem::size_of;
use std::ptr;
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_EXCLUSIVE, AUDCLNT_SHAREMODE_SHARED, DEVICE_STATE_ACTIVE, IAudioClient,
    IAudioRenderClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX,
    WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0, eConsole, eRender,
};
use windows::Win32::Media::KernelStreaming::{
    IKsFormatSupport, KSDATAFORMAT, KSDATAFORMAT_0, KSDATAFORMAT_SPECIFIER_WAVEFORMATEX,
    KSDATAFORMAT_TYPE_AUDIO,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::core::GUID;

const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
const SUBTYPE_PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
const SUBTYPE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

#[derive(Clone, Copy, Debug)]
enum Fmt {
    F32,
    I24,
    I16,
    I32,
}

impl Fmt {
    fn bytes(self) -> usize {
        match self {
            Self::F32 | Self::I32 => 4,
            Self::I24 => 3,
            Self::I16 => 2,
        }
    }

    fn bits(self) -> u16 {
        self.bytes() as u16 * 8
    }

    fn subformat(self) -> GUID {
        match self {
            Self::F32 => SUBTYPE_FLOAT,
            _ => SUBTYPE_PCM,
        }
    }

    fn write(self, base: *mut u8, index: usize, sample: f32) {
        let sample = sample.clamp(-1.0, 1.0);
        unsafe {
            match self {
                Self::F32 => ptr::write_unaligned(base.add(index * 4).cast::<f32>(), sample),
                Self::I16 => ptr::write_unaligned(
                    base.add(index * 2).cast::<i16>(),
                    (sample * 32_768.0) as i16,
                ),
                Self::I24 => {
                    let value = (sample * 8_388_608.0) as i32;
                    let bytes = value.to_le_bytes();
                    ptr::copy_nonoverlapping(bytes.as_ptr(), base.add(index * 3), 3);
                }
                Self::I32 => ptr::write_unaligned(
                    base.add(index * 4).cast::<i32>(),
                    (sample * 2_147_483_648.0) as i32,
                ),
            }
        }
    }
}

fn format_buffer(format: Fmt, rate: u32, channels: u16) -> WAVEFORMATEXTENSIBLE {
    let block_align = channels * format.bytes() as u16;
    WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE,
            nChannels: channels,
            nSamplesPerSec: rate,
            nAvgBytesPerSec: rate * block_align as u32,
            nBlockAlign: block_align,
            wBitsPerSample: format.bits(),
            cbSize: 22,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 {
            wValidBitsPerSample: format.bits(),
        },
        dwChannelMask: 0x3,
        SubFormat: format.subformat(),
    }
}

/// `KSDATAFORMAT_WAVEFORMATEXTENSIBLE`: KS-заголовок, сразу за ним WFX — именно
/// в таком виде формат передаётся в `IKsFormatSupport::IsFormatSupported`.
#[repr(C)]
#[derive(Clone, Copy)]
struct KsFormat {
    header: KSDATAFORMAT_0,
    wfx: WAVEFORMATEXTENSIBLE,
}

fn ks_format(format: Fmt, rate: u32, channels: u16) -> KsFormat {
    let wfx = format_buffer(format, rate, channels);
    KsFormat {
        header: KSDATAFORMAT_0 {
            FormatSize: size_of::<KsFormat>() as u32,
            Flags: 0,
            SampleSize: wfx.Format.nBlockAlign as u32,
            Reserved: 0,
            MajorFormat: KSDATAFORMAT_TYPE_AUDIO,
            SubFormat: format.subformat(),
            Specifier: KSDATAFORMAT_SPECIFIER_WAVEFORMATEX,
        },
        wfx,
    }
}

/// ~50 мс, округлённые так, чтобы размер в байтах был кратен 128.
fn buffer_duration(rate: u32, format: Fmt, channels: u16) -> i64 {
    let frame_bytes = (format.bytes() * channels as usize).max(1) as u64;
    let mut frames = ((rate as u64 * 50) / 1000).max(1);
    while !(frames * frame_bytes).is_multiple_of(128) {
        frames += 1;
    }
    (frames * 10_000_000 / rate as u64) as i64
}

/// Печатает поля `WAVEFORMATEX`/`WAVEFORMATEXTENSIBLE` — чтобы сравнивать
/// формат, который отдаёт движок, с тем, что собираем мы.
fn dump_wfx(label: &str, format: *const WAVEFORMATEX) {
    let base = unsafe { *format };
    let tag = base.wFormatTag;
    let channels = base.nChannels;
    let rate = base.nSamplesPerSec;
    let avg = base.nAvgBytesPerSec;
    let block = base.nBlockAlign;
    let bits = base.wBitsPerSample;
    let extra = base.cbSize;
    println!(
        "  {label}: tag=0x{tag:04X} ch={channels} rate={rate} avg={avg} block={block} bits={bits} cbSize={extra}"
    );
    if tag == WAVE_FORMAT_EXTENSIBLE {
        let ext = unsafe { *format.cast::<WAVEFORMATEXTENSIBLE>() };
        let valid = unsafe { ext.Samples.wValidBitsPerSample };
        let mask = ext.dwChannelMask;
        let sub = ext.SubFormat;
        println!("  {label}: valid={valid} mask=0x{mask:X} sub={sub:?}");
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    /// Устройство приняло формат, но поток не снимал данные.
    Stalled,
    /// Буфер опустел — поток реально играл.
    Played,
}

struct Probe {
    enu: IMMDeviceEnumerator,
}

impl Probe {
    fn new() -> windows::core::Result<Self> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let enu: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            Ok(Self { enu })
        }
    }

    fn device(&self) -> windows::core::Result<IMMDevice> {
        unsafe { self.enu.GetDefaultAudioEndpoint(eRender, eConsole) }
    }

    /// Все активные устройства вывода, чтобы понять, отдаёт ли exclusive хоть
    /// один KS-пин в системе.
    fn active_devices(&self) -> Vec<(String, IMMDevice)> {
        let mut devices = Vec::new();
        let collection = match unsafe { self.enu.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) }
        {
            Ok(collection) => collection,
            Err(error) => {
                println!("enumerate endpoints: {error}");
                return devices;
            }
        };
        let count = unsafe { collection.GetCount() }.unwrap_or(0);
        for index in 0..count {
            let device = match unsafe { collection.Item(index) } {
                Ok(device) => device,
                Err(error) => {
                    println!("  item {index}: {error}");
                    continue;
                }
            };
            let id = match unsafe { device.GetId() } {
                Ok(id) => String::from_utf16_lossy(unsafe { id.as_wide() }),
                Err(_) => "<no id>".to_string(),
            };
            devices.push((id, device));
        }
        devices
    }

    /// Частота, в которой микширует Windows (shared-формат устройства).
    fn mix_rate_of(device: &IMMDevice) -> Option<(u32, u16, u16)> {
        let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }.ok()?;
        let ptr = unsafe { client.GetMixFormat() }.ok()?;
        let format = unsafe { *ptr };
        Some((
            format.nSamplesPerSec,
            format.nChannels,
            format.wBitsPerSample,
        ))
    }

    /// Форматы, которые отдаёт KS-пин эндпоинта: `IKsFormatSupport` спрашивает
    /// дата-диапазоны драйвера напрямую, без звукового движка и его APO. Так
    /// видно, отказывает ли драйвер (`supported = false`) или движок — уже на
    /// этапе создания потока (`ENDPOINT_CREATE_FAILED` на любом формате).
    fn ks_formats(device: &IMMDevice) {
        println!("\n== KS: дата-диапазоны пина (в обход движка) ==");
        let support: IKsFormatSupport = match unsafe { device.Activate(CLSCTX_ALL, None) } {
            Ok(support) => support,
            Err(error) => {
                println!("  activate IKsFormatSupport: {error}");
                return;
            }
        };
        match unsafe { support.GetDevicePreferredFormat() } {
            Ok(ptr) if !ptr.is_null() => {
                let header = unsafe { *ptr.cast::<KSDATAFORMAT_0>() };
                println!(
                    "  preferred: size={} sample={} sub={:?}",
                    header.FormatSize, header.SampleSize, header.SubFormat
                );
                // WFX лежит сразу за KS-заголовком.
                let wfx = unsafe {
                    ptr.cast::<u8>()
                        .add(size_of::<KSDATAFORMAT_0>())
                        .cast::<WAVEFORMATEX>()
                };
                dump_wfx("preferred", wfx);
            }
            Ok(_) => println!("  preferred: <null>"),
            Err(error) => println!("  GetDevicePreferredFormat: {error}"),
        }

        for (rate, format) in [
            (44_100u32, Fmt::I16),
            (48_000, Fmt::I16),
            (48_000, Fmt::F32),
            (96_000, Fmt::I24),
        ] {
            let ks = ks_format(format, rate, 2);
            let mut supported = windows::core::BOOL(0);
            let verdict = match unsafe {
                support.IsFormatSupported(
                    (&ks as *const KsFormat).cast_mut().cast::<KSDATAFORMAT>(),
                    size_of::<KsFormat>() as u32,
                    &mut supported,
                )
            } {
                Ok(()) => format!("supported = {}", supported.as_bool()),
                Err(error) => format!("error: {error}"),
            };
            println!("  ks {rate:>6} Hz 2 ch {format:>4?}: {verdict}");
        }
    }

    /// Сравнивает shared-формат движка с нашим собственным буфером и пробует
    /// `Initialize` в shared-режиме обоими: так видно, расходится ли формат
    /// (и виноват ли наш конструктор, а не драйвер).
    fn compare_mix(device: &IMMDevice) {
        println!("\n== shared: формат движка vs наш ==");
        let client: IAudioClient = match unsafe { device.Activate(CLSCTX_ALL, None) } {
            Ok(client) => client,
            Err(error) => {
                println!("  activate: {error}");
                return;
            }
        };
        // Указатель живёт до CoUninitialize: процесс пробника короткий, поэтому
        // CoTaskMemFree не вызываем.
        let mix_ptr = match unsafe { client.GetMixFormat() } {
            Ok(ptr) => ptr,
            Err(error) => {
                println!("  GetMixFormat: {error}");
                return;
            }
        };
        dump_wfx("engine", mix_ptr);
        let ours = format_buffer(Fmt::F32, 48_000, 2);
        dump_wfx("ours  ", (&ours as *const WAVEFORMATEXTENSIBLE).cast());

        let engine = unsafe { client.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 0, 0, mix_ptr, None) };
        println!("  Initialize(shared, engine fmt, hns=0): {engine:?}");

        let (own_client, _, _) = match Self::try_open(device, 48_000, 2, Fmt::F32, false) {
            Ok(parts) => parts,
            Err(error) => {
                println!("  Initialize(shared, our fmt, hns=50ms): {error}");
                return;
            }
        };
        println!("  Initialize(shared, our fmt, hns=50ms): ok");
        drop(own_client);
    }

    fn try_open(
        device: &IMMDevice,
        rate: u32,
        channels: u16,
        format: Fmt,
        exclusive: bool,
    ) -> Result<(IAudioClient, IAudioRenderClient, u32), String> {
        let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
            .map_err(|error| format!("activate: {error}"))?;
        let wfx = format_buffer(format, rate, channels);
        let fmt_ptr = (&wfx as *const WAVEFORMATEXTENSIBLE).cast::<WAVEFORMATEX>();
        let hns = buffer_duration(rate, format, channels);
        let mode = if exclusive {
            AUDCLNT_SHAREMODE_EXCLUSIVE
        } else {
            AUDCLNT_SHAREMODE_SHARED
        };
        unsafe { client.Initialize(mode, 0, hns, 0, fmt_ptr, None) }
            .map_err(|error| format!("initialize: {error}"))?;
        let size = unsafe { client.GetBufferSize() }.map_err(|error| format!("size: {error}"))?;
        let render: IAudioRenderClient =
            unsafe { client.GetService() }.map_err(|error| format!("service: {error}"))?;
        Ok((client, render, size))
    }

    /// Открывает поток, пишет синус в свободное место 250 мс, затем молчит
    /// 250 мс и смотрит, сняло ли устройство данные из буфера.
    fn run(
        device: &IMMDevice,
        rate: u32,
        channels: u16,
        format: Fmt,
        exclusive: bool,
    ) -> Result<Verdict, String> {
        let (client, render, size) = Self::try_open(device, rate, channels, format, exclusive)?;
        let mut phase = 0.0f32;
        let mut written = 0u64;

        unsafe {
            let _ = client.Reset();
            client.Start().map_err(|error| format!("start: {error}"))?;
        }

        let deadline = Instant::now() + Duration::from_millis(250);
        while Instant::now() < deadline {
            let padding = unsafe { client.GetCurrentPadding() }.unwrap_or(size);
            let free = size.saturating_sub(padding);
            if free == 0 {
                thread::sleep(Duration::from_millis(1));
                continue;
            }
            let data = match unsafe { render.GetBuffer(free) } {
                Ok(data) => data,
                Err(error) => {
                    unsafe {
                        let _ = client.Stop();
                    }
                    return Err(format!("getbuffer: {error}"));
                }
            };
            // 440 Гц — слышимый признак того, что поток живой.
            for frame in 0..free as usize {
                for channel in 0..channels as usize {
                    let sample = (phase * TAU).sin() * 0.2;
                    format.write(data, frame * channels as usize + channel, sample);
                }
                phase += 440.0 / rate as f32;
                if phase >= 1.0 {
                    phase -= 1.0;
                }
            }
            if let Err(error) = unsafe { render.ReleaseBuffer(free, 0) } {
                unsafe {
                    let _ = client.Stop();
                }
                return Err(format!("release: {error:?}"));
            }
            written += free as u64;
        }

        // Молчим: если устройство играет, буфер опустеет.
        thread::sleep(Duration::from_millis(250));
        let padding = unsafe { client.GetCurrentPadding() }.unwrap_or(size);
        unsafe {
            let _ = client.Stop();
            let _ = client.Reset();
        }

        let verdict = if padding < size / 4 {
            Verdict::Played
        } else {
            Verdict::Stalled
        };
        println!(
            "  {rate:>6} Hz {channels} ch {format:>4?} : written {written}, size {size}, padding after {padding} -> {verdict:?}"
        );
        Ok(verdict)
    }

    /// Перебирает все активные устройства вывода и печатает результат
    /// `Initialize` в exclusive-режиме: так видно, отдаёт ли KS-пин форматы
    /// вообще и на каких устройствах системы exclusive жив.
    fn sweep(&self) {
        let devices = self.active_devices();
        println!("\n== active render endpoints: {} ==", devices.len());
        for (index, (id, device)) in devices.iter().enumerate() {
            println!("  [{index}] {id}");
            match Self::mix_rate_of(device) {
                Some((rate, channels, bits)) => {
                    println!("      mix: {rate} Hz, {channels} ch, {bits}-bit");
                }
                None => println!("      mix: unknown"),
            }
            for (rate, format) in [
                (44_100u32, Fmt::I16),
                (48_000, Fmt::I16),
                (48_000, Fmt::F32),
                (96_000, Fmt::I24),
            ] {
                let verdict = match Self::try_open(device, rate, 2, format, true) {
                    Ok(_) => "initialize: ok".to_string(),
                    Err(error) => error,
                };
                println!("      exclusive {rate:>6} Hz 2 ch {format:>4?}: {verdict}");
            }
        }
    }
}

fn main() {
    let probe = match Probe::new() {
        Ok(probe) => probe,
        Err(error) => {
            println!("COM/enumerator failed: {error}");
            return;
        }
    };

    let default = match probe.device() {
        Ok(device) => device,
        Err(error) => {
            println!("default device: {error}");
            probe.sweep();
            unsafe { CoUninitialize() };
            return;
        }
    };

    match Probe::mix_rate_of(&default) {
        Some((rate, channels, bits)) => {
            println!("device mix format: {rate} Hz, {channels} ch, {bits}-bit")
        }
        None => println!("device mix format: unknown"),
    }

    Probe::ks_formats(&default);

    let rates = [44_100u32, 48_000, 96_000];
    let formats = [Fmt::F32, Fmt::I24, Fmt::I16, Fmt::I32];

    println!("\n== exclusive ==");
    for rate in rates {
        for format in formats {
            if let Err(error) = Probe::run(&default, rate, 2, format, true) {
                println!("  {rate:>6} Hz 2 ch {format:>4?} : {error}");
            }
        }
    }

    println!("\n== shared (для сравнения) ==");
    if let Err(error) = Probe::run(&default, 48_000, 2, Fmt::F32, false) {
        println!("  48000 Hz 2 ch  F32 : {error}");
    }

    Probe::compare_mix(&default);

    probe.sweep();

    unsafe { CoUninitialize() };
}
