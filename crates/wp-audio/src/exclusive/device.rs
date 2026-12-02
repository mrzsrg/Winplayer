//! Открытие WASAPI-устройства и поток рендера.

use super::render::render_loop;
use super::sink::{AliveGuard, Msg, Opened, SampleFormat, Shared};
use super::*;

/// Тело рендер-потока: COM, открытие устройства, ожидание источника, рендер.
pub(super) fn wasapi_thread(
    rate: u32,
    source_channels: u16,
    shared: Arc<Shared>,
    rx: Receiver<Msg>,
    ready: Sender<Result<Opened, String>>,
) {
    let com = ComGuard::new();

    // Флаг жизни поднимается до открытия устройства: `Prepared::start` ждёт
    // ответа из этого потока, поэтому к моменту появления `ExclusiveSink`
    // `alive` уже `true` и `empty()` не примет новый sink за завершённый.
    // Объявлен раньше `client`/`render`, значит гаснет уже после того, как
    // интерфейсы отпущены: shared-выводу для эффектов не приходится ждать
    // освобождения устройства (`AUDCLNT_E_DEVICE_IN_USE`).
    let _alive = AliveGuard::new(Arc::clone(&shared));

    let opened = open_device(rate, source_channels);
    let (client, render, info) = match opened {
        Ok(value) => value,
        Err(error) => {
            let _ = ready.send(Err(format!("{error:#}")));
            return;
        }
    };
    if ready.send(Ok(info)).is_err() {
        return;
    }

    let source = match rx.recv() {
        Ok(Msg::Source(source)) => source,
        _ => return,
    };

    info!(
        "WASAPI exclusive: {} Hz, {} ch, {}-bit, buffer {} frames ({:.1} ms)",
        info.rate,
        info.channels,
        info.format.bits(),
        info.buffer_frames,
        info.buffer_frames as f64 * 1000.0 / info.rate as f64,
    );

    render_loop(&client, &render, &info, &shared, source);

    drop(com);
}

/// Инициализирует COM (MTA) на текущем потоке и снимает инициализацию в Drop.
struct ComGuard {
    initialized: bool,
}

impl ComGuard {
    fn new() -> Self {
        // S_FALSE (уже инициализирован в MTA) — тоже успех. RPC_E_CHANGED_MODE
        // означает чужой апартамент: тогда CoUninitialize вызывать нельзя.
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

/// Порядок перебора форматов: от лучшего к худшему.
///
/// Устройство получает лучший формат, который реально принимает. Раньше I16
/// шёл раньше I32, и драйвер, берущий оба, открывался в 16 битах.
pub(super) const FORMAT_PRIORITY: [SampleFormat; 4] = [
    SampleFormat::F32,
    SampleFormat::I32,
    SampleFormat::I24,
    SampleFormat::I16,
];

/// Перебирает форматы и каналы, пока устройство не согласится открыться.
fn open_device(
    rate: u32,
    source_channels: u16,
) -> Result<(IAudioClient, IAudioRenderClient, Opened)> {
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
            .context("create MMDeviceEnumerator")?;
    // Для медиаплеера нужна роль eMultimedia, а не eConsole: если у системы
    // разные «устройства по умолчанию» для системы и мультимедиа, это разные
    // выходы.
    let device = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia) }
        .context("default render endpoint")?;

    let mut errors = Vec::new();

    for channels in candidate_channels(source_channels) {
        for format in FORMAT_PRIORITY {
            // После неудачного Initialize клиент непригоден — берём новый.
            let client: IAudioClient = match unsafe { device.Activate(CLSCTX_ALL, None) } {
                Ok(client) => client,
                Err(error) => return Err(anyhow!("activate IAudioClient: {error}")),
            };

            let wfx = format_buffer(format, rate, channels);
            let hns = buffer_duration(rate, format, channels);
            // `WAVEFORMATEXTENSIBLE::Format` лежит по смещению 0; берём
            // указатель от всей структуры, чтобы не создавать ссылку на
            // поле packed-структуры.
            let fmt_ptr = (&wfx as *const WAVEFORMATEXTENSIBLE).cast::<WAVEFORMATEX>();

            if let Err(error) =
                unsafe { client.Initialize(AUDCLNT_SHAREMODE_EXCLUSIVE, 0, hns, 0, fmt_ptr, None) }
            {
                errors.push(format!("{format:?}/{channels}ch: {error}"));
                continue;
            }

            let buffer_frames = unsafe { client.GetBufferSize() }.context("GetBufferSize")?;
            let render: IAudioRenderClient =
                unsafe { client.GetService() }.context("IAudioRenderClient")?;

            return Ok((
                client,
                render,
                Opened {
                    rate,
                    channels,
                    format,
                    buffer_frames,
                },
            ));
        }
    }

    Err(anyhow!(
        "device rejected all exclusive formats ({}): {}",
        errors.len(),
        errors.join("; ")
    ))
}

/// Каналы устройства-кандидаты: для моно сначала 1, затем 2 (дублирование).
fn candidate_channels(source_channels: u16) -> Vec<u16> {
    let mut channels = vec![source_channels];
    if source_channels == 1 {
        channels.push(2);
    }
    channels
}

/// Собирает `WAVEFORMATEXTENSIBLE` (40 байт) для exclusive-режима.
fn format_buffer(format: SampleFormat, rate: u32, channels: u16) -> WAVEFORMATEXTENSIBLE {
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
        dwChannelMask: channel_mask(channels),
        SubFormat: format.subformat(),
    }
}

/// Маска каналов по умолчанию (стандартные раскладки).
fn channel_mask(channels: u16) -> u32 {
    match channels {
        1 => 0x4,   // FC
        2 => 0x3,   // FL | FR
        3 => 0x7,   // FL | FR | FC
        4 => 0x33,  // FL | FR | BL | BR
        5 => 0x37,  // FL | FR | FC | BL | BR
        6 => 0x3F,  // 5.1
        7 => 0x13F, // 6.1
        8 => 0x63F, // 7.1
        _ => 0,
    }
}

/// Длительность буфера в единицах 100 нс.
///
/// Целевые ~50 мс, но число кадров увеличивается до тех пор, пока размер
/// буфера в байтах не станет кратен 128 (требование части драйверов).
fn buffer_duration(rate: u32, format: SampleFormat, channels: u16) -> i64 {
    let frame_bytes = (format.bytes() * channels as usize).max(1) as u64;
    let mut frames = ((rate as u64 * BUFFER_MS as u64) / 1000).max(1);
    while !(frames * frame_bytes).is_multiple_of(128) {
        frames += 1;
    }
    (frames * 10_000_000 / rate as u64) as i64
}
