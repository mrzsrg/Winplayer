//! Звук скретча «винила»: отдельный голос с переменной скоростью руки.
//!
//! На iPhone скретч ведёт буферный источник `AudioBufferSourceNode`: рука
//! меняет его `playbackRate` (включая отрицательный — назад), а сам источник
//! не перезапускается seek'ами. Здесь то же самое: трек заранее декодируется
//! в [`ScratchBuffer`], а [`ScratchVoice`] читает его с дробной позиции с
//! линейно-кубической интерполяцией и знаковой скоростью.
//!
//! Голос подмешивается в выходной микшер ([`crate::effects::EffectMixer`])
//! независимо от основного sink: на время скретча основной вывод стоит на
//! паузе, поэтому поток `DspSource` и его кольцо не дают задержки и не режут
//! реверс. У краёв трека скорость плавно душится (как `SCRATCH_EDGE_*` в
//! мобильном движке), чтобы голос не вылетел за буфер.

use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use anyhow::{Context, Result, bail};
use rodio::Source;

use crate::tone::channel_gains;

/// Максимальная длительность трека, который держим в памяти для скретча.
///
/// Паритет с `BUFFER_MAX_SECONDS` в `mobile/nota/src/audio.ts`: длинные
/// треки (лекции, концерты) не стоит раздувать в PCM на сотни мегабайт —
/// для них остаётся прежний путь скретча через seek.
pub(crate) const MAX_SCRATCH_SECONDS: f64 = 10.0 * 60.0;

/// Сглаживание `playbackRate` внутри голоса, с (паритет:
/// `SCRATCH_RATE_SMOOTHING` в `mobile/nota/src/audio.ts`).
const SCRATCH_RATE_SMOOTHING: f32 = 0.012;

/// Запас от края трека, у которого скорость руки сводится к нулю, с.
const SCRATCH_EDGE_MARGIN: f64 = 0.005;

/// Горизонт, на котором скорость у края душится до нуля, с.
const SCRATCH_EDGE_HORIZON: f64 = 0.03;

/// Предел скорости руки относительно 1× (паритет:
/// `VINYL_SCRATCH_RATE_MAX` в `mobile/nota/src/vinyl.ts`).
const SCRATCH_RATE_MAX: f32 = 8.0;

/// Постоянная времени сглаживания громкости при входе/выходе из скретча.
const SCRATCH_GAIN_RAMP_SEC: f32 = 0.003;

/// Ключ подготовленного буфера скретча: путь трека и выбранный стем.
///
/// `stems = None` — исходный микс; `Some(bits)` — режим стемов (`StemMode`).
/// Смена ключа отменяет прежнюю фоновую декодировку и запускает новую.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ScratchKey {
    pub(crate) path: PathBuf,
    pub(crate) stems: Option<u8>,
}

/// Кэш фоновой подготовки буфера скретча текущего трека.
///
/// `requested` — ключ, который уже заказан (или готов): повторный заказ того
/// же ключа не перезапускает декодирование. `ready` заполняет поток-декодер,
/// только если его `generation` ещё актуален (трек/режим не сменился).
pub(crate) struct ScratchCache {
    pub(crate) requested: Option<ScratchKey>,
    pub(crate) ready: Option<(ScratchKey, Arc<ScratchBuffer>)>,
    pub(crate) generation: u64,
}

impl ScratchCache {
    pub(crate) fn new() -> Self {
        Self {
            requested: None,
            ready: None,
            generation: 0,
        }
    }
}

/// Декодированный трек в памяти для скретча (interleaved `f32`).
pub(crate) struct ScratchBuffer {
    samples: Vec<f32>,
    pub(crate) channels: usize,
    pub(crate) sample_rate: u32,
    frames: usize,
}

impl ScratchBuffer {
    pub(crate) fn from_samples(samples: Vec<f32>, channels: usize, sample_rate: u32) -> Self {
        let channels = channels.max(1);
        let frames = samples.len() / channels;
        Self {
            samples,
            channels,
            sample_rate: sample_rate.max(1),
            frames,
        }
    }

    pub(crate) fn duration_secs(&self) -> f64 {
        self.frames as f64 / self.sample_rate as f64
    }

    fn sample(&self, frame: isize, channel: usize) -> f32 {
        if frame < 0 || frame as usize >= self.frames {
            return 0.0;
        }
        let channel = if self.channels == 1 {
            0
        } else {
            channel.min(self.channels - 1)
        };
        self.samples[frame as usize * self.channels + channel]
    }

    /// Кубическая интерполяция (Catmull-Rom) в дробном кадре `position`.
    ///
    /// Линейная интерполяция на переменной скорости заметно «песочит» и
    /// гасит ВЧ; кубика даёт гладкий звук при реверсе и быстром движении.
    fn interpolate(&self, position: f64, channel: usize) -> f32 {
        let base = position.floor() as isize;
        let t = (position - base as f64) as f32;
        let p0 = self.sample(base - 1, channel);
        let p1 = self.sample(base, channel);
        let p2 = self.sample(base + 1, channel);
        let p3 = self.sample(base + 2, channel);
        let a = -0.5 * p0 + 1.5 * p1 - 1.5 * p2 + 0.5 * p3;
        let b = p0 - 2.5 * p1 + 2.0 * p2 - 0.5 * p3;
        let c = -0.5 * p0 + 0.5 * p2;
        ((a * t + b) * t + c) * t + p1
    }
}

/// Декодирует весь источник в буфер для скретча с проверкой отмены по ходу
/// декодирования: смена трека/режима стемов не должна дочитывать старый файл
/// до конца.
///
/// Слишком длинные треки отклоняются: для них скретч остаётся на старом
/// пути через seek. Ошибка/пустой трек тоже отклоняются — вызывающий
/// оставит `scratch_ready = false`, и UI использует fallback.
pub(crate) fn decode_buffer_cancellable(
    mut source: Box<dyn Source<Item = f32> + Send>,
    cancelled: impl Fn() -> bool,
) -> Result<Arc<ScratchBuffer>> {
    let channels = source.channels().max(1) as usize;
    let sample_rate = source.sample_rate().max(1);
    if let Some(duration) = source.total_duration()
        && duration.as_secs_f64() > MAX_SCRATCH_SECONDS
    {
        bail!(
            "track is {:.1} s long (limit {:.0} s)",
            duration.as_secs_f64(),
            MAX_SCRATCH_SECONDS
        );
    }
    let max_frames = (sample_rate as f64 * MAX_SCRATCH_SECONDS).ceil() as usize;
    let estimated_frames = source
        .total_duration()
        .map(|duration| (duration.as_secs_f64() * sample_rate as f64) as usize)
        .unwrap_or(0)
        .min(max_frames);
    let mut samples: Vec<f32> = Vec::with_capacity(estimated_frames.saturating_mul(channels));
    let mut frames = 0usize;
    let mut eof = false;
    while frames < max_frames && !eof {
        if frames.is_multiple_of(4096) && cancelled() {
            bail!("cancelled");
        }
        for _ in 0..channels {
            match source.next() {
                Some(sample) => samples.push(sample),
                None => {
                    eof = true;
                    break;
                }
            }
        }
        if !eof {
            frames += 1;
        }
    }
    if frames == 0 {
        bail!("empty audio stream");
    }
    if frames >= max_frames && !eof {
        bail!("track is longer than {:.0} s", MAX_SCRATCH_SECONDS);
    }
    Ok(Arc::new(ScratchBuffer::from_samples(
        samples,
        channels,
        sample_rate,
    )))
}

/// Быстрое декодирование WAV напрямую через `hound` для буфера скретча.
///
/// `rodio::Decoder` на WAV идёт по общему медленному пути (трёхминутный файл
/// декодировался ~18 с — дольше, чем пользователь успевает взяться за
/// пластинку), из-за чего скретч стартовал в запасном режиме без звука.
/// Прямое чтение сэмплов укладывается в доли секунды.
///
/// Возвращает `Ok(None)`, если файл не WAV или формат не поддерживается:
/// тогда вызывающий откатывается на общий `open_source`. Слишком длинный
/// трек отклоняется ошибкой (как и в [`decode_buffer_cancellable`]).
pub(crate) fn decode_wav_cancellable(
    path: &Path,
    cancelled: impl Fn() -> bool,
) -> Result<Option<Arc<ScratchBuffer>>> {
    let is_wav = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("wav") || ext.eq_ignore_ascii_case("wave"));
    if !is_wav {
        return Ok(None);
    }
    let file = File::open(path).with_context(|| format!("открытие {}", path.display()))?;
    let reader = match hound::WavReader::new(BufReader::with_capacity(1 << 20, file)) {
        Ok(reader) => reader,
        // Нестандартный WAV (например, с незнакомым кодеком) пробуем открыть
        // общим декодером.
        Err(_) => return Ok(None),
    };
    let spec = reader.spec();
    let supported = matches!(
        (spec.sample_format, spec.bits_per_sample),
        (hound::SampleFormat::Float, 32) | (hound::SampleFormat::Int, 8 | 16 | 24 | 32)
    );
    if spec.sample_rate == 0 || !supported || !(1..=2).contains(&spec.channels) {
        return Ok(None);
    }
    let max_frames = (spec.sample_rate as f64 * MAX_SCRATCH_SECONDS).ceil() as usize;
    let hint = reader.duration() as usize;
    if hint > max_frames {
        bail!(
            "track is {:.1} s long (limit {:.0} s)",
            hint as f64 / spec.sample_rate as f64,
            MAX_SCRATCH_SECONDS
        );
    }
    let channels = spec.channels as usize;
    let sample_rate = spec.sample_rate;
    let build = |samples: Vec<f32>, frames: usize| -> Result<Arc<ScratchBuffer>> {
        if frames == 0 {
            bail!("empty audio stream");
        }
        Ok(Arc::new(ScratchBuffer::from_samples(
            samples,
            channels,
            sample_rate,
        )))
    };
    match (spec.sample_format, spec.bits_per_sample) {
        (hound::SampleFormat::Float, 32) => read_wav_scratch(
            reader,
            channels,
            max_frames,
            &cancelled,
            |sample: f32| sample,
            build,
        ),
        (hound::SampleFormat::Int, 8) => read_wav_scratch(
            reader,
            channels,
            max_frames,
            &cancelled,
            |sample: i8| f32::from(sample) / 128.0,
            build,
        ),
        (hound::SampleFormat::Int, 16) => read_wav_scratch(
            reader,
            channels,
            max_frames,
            &cancelled,
            |sample: i16| f32::from(sample) / 32_768.0,
            build,
        ),
        (hound::SampleFormat::Int, 24) => read_wav_scratch(
            reader,
            channels,
            max_frames,
            &cancelled,
            |sample: i32| sample as f32 / 8_388_608.0,
            build,
        ),
        (hound::SampleFormat::Int, 32) => read_wav_scratch(
            reader,
            channels,
            max_frames,
            &cancelled,
            |sample: i32| sample as f32 / 2_147_483_648.0,
            build,
        ),
        _ => Ok(None),
    }
}

/// Читает сэмплы WAV в interleaved-буфер скретча с проверкой отмены и лимита.
fn read_wav_scratch<S, F, B>(
    reader: hound::WavReader<BufReader<File>>,
    channels: usize,
    max_frames: usize,
    cancelled: &impl Fn() -> bool,
    convert: F,
    build: B,
) -> Result<Option<Arc<ScratchBuffer>>>
where
    S: hound::Sample,
    F: Fn(S) -> f32,
    B: FnOnce(Vec<f32>, usize) -> Result<Arc<ScratchBuffer>>,
{
    let mut samples = Vec::with_capacity(
        reader
            .duration()
            .min(max_frames as u32)
            .saturating_mul(channels as u32) as usize,
    );
    let mut iter = reader.into_samples::<S>();
    let mut frames = 0usize;
    loop {
        if frames.is_multiple_of(65_536) && cancelled() {
            bail!("cancelled");
        }
        let mut frame = [0.0f32; 2];
        let mut got = 0usize;
        while got < channels {
            match iter.next() {
                Some(Ok(sample)) => {
                    frame[got] = convert(sample);
                    got += 1;
                }
                Some(Err(error)) => bail!("чтение WAV: {error}"),
                None => break,
            }
        }
        if got < channels {
            break;
        }
        if frames >= max_frames {
            bail!("track is longer than {:.0} s", MAX_SCRATCH_SECONDS);
        }
        for value in &frame[..channels] {
            samples.push(*value);
        }
        frames += 1;
    }
    build(samples, frames).map(Some)
}

/// Голос скретча: читает [`ScratchBuffer`] со знаковой скоростью руки.
pub(crate) struct ScratchVoice {
    buffer: Option<Arc<ScratchBuffer>>,
    /// Голос активен: рука держит пластинку, позиция движется.
    active: bool,
    /// Голос отпущен и коротко затухает (чтобы не щёлкнуть при возврате к
    /// основному треку).
    releasing: bool,
    /// Позиция в секундах трека.
    position: f64,
    /// Целевая скорость руки (секунд трека за секунду, знак — направление).
    target_rate: f32,
    /// Текущая сглаженная скорость голоса.
    rate: f32,
    volume_bits: Arc<AtomicU32>,
    balance_bits: Arc<AtomicU32>,
    left_level_bits: Arc<AtomicU32>,
    right_level_bits: Arc<AtomicU32>,
    gain_l: f32,
    gain_r: f32,
    cached_rate: u32,
    rate_alpha: f32,
    gain_alpha: f32,
}

impl Default for ScratchVoice {
    fn default() -> Self {
        Self::new()
    }
}

impl ScratchVoice {
    pub(crate) fn new() -> Self {
        Self {
            buffer: None,
            active: false,
            releasing: false,
            position: 0.0,
            target_rate: 0.0,
            rate: 0.0,
            volume_bits: Arc::new(AtomicU32::new(0.7f32.to_bits())),
            balance_bits: Arc::new(AtomicU32::new(0.0f32.to_bits())),
            left_level_bits: Arc::new(AtomicU32::new(1.0f32.to_bits())),
            right_level_bits: Arc::new(AtomicU32::new(1.0f32.to_bits())),
            gain_l: 0.0,
            gain_r: 0.0,
            cached_rate: 0,
            rate_alpha: 0.0,
            gain_alpha: 0.0,
        }
    }

    /// Подключает общие регуляторы громкости/баланса/каналов.
    pub(crate) fn bind_controls(
        &mut self,
        volume: Arc<AtomicU32>,
        balance: Arc<AtomicU32>,
        left_level: Arc<AtomicU32>,
        right_level: Arc<AtomicU32>,
    ) {
        self.volume_bits = volume;
        self.balance_bits = balance;
        self.left_level_bits = left_level;
        self.right_level_bits = right_level;
    }

    /// Запускает голос с `position` и начальной скоростью `rate`.
    pub(crate) fn start(&mut self, buffer: Arc<ScratchBuffer>, position: f64, rate: f32) {
        let duration = buffer.duration_secs();
        let end = (duration - 0.001).max(0.0);
        self.position = if position.is_finite() {
            position.clamp(0.0, end)
        } else {
            0.0
        };
        self.buffer = Some(buffer);
        self.active = true;
        self.releasing = false;
        self.target_rate = clamp_rate(rate);
        self.rate = self.target_rate;
        // Плавный вход без щелчка на ненулевом уровне сигнала.
        self.gain_l = 0.0;
        self.gain_r = 0.0;
    }

    pub(crate) fn set_rate(&mut self, rate: f32) {
        if self.active {
            self.target_rate = clamp_rate(rate);
        }
    }

    /// Отпускает голос: короткое затухание, позиция фиксируется.
    pub(crate) fn stop(&mut self) {
        if self.active || self.releasing {
            self.active = false;
            self.releasing = true;
            self.target_rate = 0.0;
        }
    }

    /// Полностью сбрасывает голос (новый трек, стоп, выгрузка).
    pub(crate) fn clear(&mut self) {
        self.active = false;
        self.releasing = false;
        self.buffer = None;
        self.position = 0.0;
        self.target_rate = 0.0;
        self.rate = 0.0;
        self.gain_l = 0.0;
        self.gain_r = 0.0;
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active
    }

    pub(crate) fn is_rendering(&self) -> bool {
        self.active || self.releasing
    }

    pub(crate) fn position_secs(&self) -> f64 {
        self.position
    }

    /// Подмешивает один стерео-кадр выхода (`out_rate` — частота устройства).
    pub(crate) fn mix(&mut self, out_rate: u32, left: &mut f32, right: &mut f32) {
        if !self.active && !self.releasing {
            return;
        }
        let out_rate = out_rate.max(1);
        if self.cached_rate != out_rate {
            self.cached_rate = out_rate;
            self.rate_alpha = 1.0 - (-(1.0 / (out_rate as f32 * SCRATCH_RATE_SMOOTHING))).exp();
            self.gain_alpha = 1.0 - (-(1.0 / (out_rate as f32 * SCRATCH_GAIN_RAMP_SEC))).exp();
        }

        let Some(buffer) = self.buffer.as_ref() else {
            self.active = false;
            self.releasing = false;
            return;
        };
        let duration = buffer.duration_secs();
        if duration <= 0.0 {
            self.active = false;
            self.releasing = false;
            return;
        }

        let dt = 1.0 / out_rate as f32;
        let mut target = if self.active { self.target_rate } else { 0.0 };
        // У кромок трека скорость душится: у самого края она нулевая, поэтому
        // голос не уезжает за буфер и не обрывается на скретче.
        let start_room = self.position - SCRATCH_EDGE_MARGIN;
        let end_room = duration - SCRATCH_EDGE_MARGIN - self.position;
        if target > 0.0 {
            target = target.min((end_room.max(0.0) / SCRATCH_EDGE_HORIZON) as f32);
        } else if target < 0.0 {
            target = target.max(-((start_room.max(0.0) / SCRATCH_EDGE_HORIZON) as f32));
        }
        self.rate += (target - self.rate) * self.rate_alpha;
        if self.rate.abs() < 1e-5 && target == 0.0 {
            self.rate = 0.0;
        }
        // В самый последний кадр не заезжаем: интерполяция за пределами
        // буфера дала бы нулевой «хвост» и щелчок на кромке.
        let max_position = (duration - 1.0 / buffer.sample_rate as f64).max(0.0);
        self.position = (self.position + self.rate as f64 * dt as f64).clamp(0.0, max_position);

        let frame_pos = self.position * buffer.sample_rate as f64;
        let (sample_l, sample_r) = if buffer.channels == 1 {
            let value = buffer.interpolate(frame_pos, 0);
            (value, value)
        } else {
            (
                buffer.interpolate(frame_pos, 0),
                buffer.interpolate(frame_pos, 1),
            )
        };

        let (target_l, target_r) = if self.active && !self.releasing {
            let volume = f32::from_bits(self.volume_bits.load(Ordering::Relaxed));
            let balance = f32::from_bits(self.balance_bits.load(Ordering::Relaxed));
            let left_level = f32::from_bits(self.left_level_bits.load(Ordering::Relaxed));
            let right_level = f32::from_bits(self.right_level_bits.load(Ordering::Relaxed));
            let (gl, gr) = channel_gains(volume, balance, left_level, right_level);
            // Замершая под рукой пластинка не должна выдавать постоянный
            // отсчёт (DC) из одной точки трека: громкость трения
            // пропорциональна скорости руки: замершая пластинка молчит.
            let speed_gain = self.rate.abs().min(1.0);
            (gl * speed_gain, gr * speed_gain)
        } else {
            (0.0, 0.0)
        };
        self.gain_l += (target_l - self.gain_l) * self.gain_alpha;
        self.gain_r += (target_r - self.gain_r) * self.gain_alpha;
        if self.releasing && self.gain_l.abs() < 1e-4 && self.gain_r.abs() < 1e-4 {
            self.releasing = false;
            self.gain_l = 0.0;
            self.gain_r = 0.0;
        }

        if self.active || self.releasing {
            *left += sample_l * self.gain_l;
            *right += sample_r * self.gain_r;
        }
    }
}

fn clamp_rate(rate: f32) -> f32 {
    if !rate.is_finite() {
        return 0.0;
    }
    rate.clamp(-SCRATCH_RATE_MAX, SCRATCH_RATE_MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ramp_buffer(frames: usize, channels: usize, rate: u32) -> Arc<ScratchBuffer> {
        // Кадр i имеет значение i по всем каналам — удобно проверять позицию.
        let mut samples = Vec::with_capacity(frames * channels);
        for frame in 0..frames {
            for _ in 0..channels {
                samples.push(frame as f32);
            }
        }
        Arc::new(ScratchBuffer::from_samples(samples, channels, rate))
    }

    /// Голос читает буфер с переменной скоростью: при 2× позиция уходит
    /// вдвое быстрее, при отрицательной — назад.
    #[test]
    fn scratch_voice_moves_forward_and_reverse() {
        let rate = 1000;
        let buffer = ramp_buffer(10_000, 2, rate);
        let mut voice = ScratchVoice::new();
        voice.bind_controls(
            Arc::new(AtomicU32::new(1.0f32.to_bits())),
            Arc::new(AtomicU32::new(0.0f32.to_bits())),
            Arc::new(AtomicU32::new(1.0f32.to_bits())),
            Arc::new(AtomicU32::new(1.0f32.to_bits())),
        );
        voice.start(Arc::clone(&buffer), 1.0, 2.0);
        for _ in 0..100 {
            let (mut l, mut r) = (0.0, 0.0);
            voice.mix(rate, &mut l, &mut r);
        }
        // 100 кадров при 2× = 0.2 с трека.
        assert!((voice.position_secs() - 1.2).abs() < 1e-3);

        voice.set_rate(-2.0);
        for _ in 0..200 {
            let (mut l, mut r) = (0.0, 0.0);
            voice.mix(rate, &mut l, &mut r);
        }
        // Сглаживание скорости занимает ~12 мс; направление точно назад.
        assert!(
            voice.position_secs() < 1.2,
            "reverse scratch must move back, got {}",
            voice.position_secs()
        );
    }

    /// У края трека скорость душится: позиция не вылетает за буфер.
    #[test]
    fn scratch_voice_clamps_at_track_edges() {
        let rate = 1000;
        let buffer = ramp_buffer(1_000, 1, rate); // 1 с
        let mut voice = ScratchVoice::new();
        voice.start(buffer, 0.995, 4.0);
        for _ in 0..2_000 {
            let (mut l, mut r) = (0.0, 0.0);
            voice.mix(rate, &mut l, &mut r);
        }
        assert!(voice.position_secs() <= 1.0);
        assert!(
            voice.position_secs() >= 0.99,
            "edge limiting stopped the voice too early: {}",
            voice.position_secs()
        );

        // Начало трека: назад тоже не выходим за ноль.
        let buffer = ramp_buffer(1_000, 1, rate);
        let mut voice = ScratchVoice::new();
        voice.start(buffer, 0.002, -4.0);
        for _ in 0..2_000 {
            let (mut l, mut r) = (0.0, 0.0);
            voice.mix(rate, &mut l, &mut r);
        }
        assert!(voice.position_secs() >= 0.0);
        assert!(voice.position_secs() < 0.02);
    }

    /// Отпущенный голос коротко затухает и снимается сам.
    #[test]
    fn scratch_voice_stops_after_release() {
        let rate = 1000;
        let buffer = ramp_buffer(5_000, 2, rate);
        let mut voice = ScratchVoice::new();
        voice.start(buffer, 1.0, 1.0);
        for _ in 0..100 {
            let (mut l, mut r) = (0.0, 0.0);
            voice.mix(rate, &mut l, &mut r);
        }
        voice.stop();
        for _ in 0..200 {
            let (mut l, mut r) = (0.0, 0.0);
            voice.mix(rate, &mut l, &mut r);
        }
        assert!(!voice.is_active());
        assert!(!voice.is_rendering());
    }

    /// Быстрый WAV-путь читает PCM в буфер скретча, уважает отмену и
    /// отдаёт не-WAV общему декодеру (`None`).
    #[test]
    fn direct_wav_decode_builds_scratch_buffer() {
        let dir = std::env::temp_dir();
        let stereo = dir.join(format!("wp_scratch_{}_stereo.wav", std::process::id()));
        let mono = dir.join(format!("wp_scratch_{}_mono.wav", std::process::id()));
        {
            let spec = hound::WavSpec {
                channels: 2,
                sample_rate: 1000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            };
            let mut writer = hound::WavWriter::create(&stereo, spec).unwrap();
            for frame in 0..10i16 {
                writer.write_sample(frame).unwrap();
                writer.write_sample(-frame).unwrap();
            }
            writer.finalize().unwrap();
        }
        {
            let spec = hound::WavSpec {
                channels: 1,
                sample_rate: 2000,
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            };
            let mut writer = hound::WavWriter::create(&mono, spec).unwrap();
            for _ in 0..4 {
                writer.write_sample(0.25f32).unwrap();
            }
            writer.finalize().unwrap();
        }
        let buffer = decode_wav_cancellable(&stereo, || false)
            .unwrap()
            .expect("stereo wav must decode directly");
        assert_eq!(buffer.channels, 2);
        assert_eq!(buffer.sample_rate, 1000);
        assert!((buffer.duration_secs() - 0.01).abs() < 1e-9);
        assert!((buffer.sample(3, 0) - 3.0 / 32_768.0).abs() < 1e-6);
        assert!((buffer.sample(3, 1) + 3.0 / 32_768.0).abs() < 1e-6);

        let buffer = decode_wav_cancellable(&mono, || false)
            .unwrap()
            .expect("mono float wav must decode directly");
        assert_eq!(buffer.channels, 1);
        assert_eq!(buffer.sample_rate, 2000);
        assert!((buffer.sample(0, 0) - 0.25).abs() < 1e-6);

        assert!(decode_wav_cancellable(&stereo, || true).is_err());
        let not_wav = dir.join("wp_scratch_not_wav.mp3");
        assert!(
            decode_wav_cancellable(&not_wav, || false)
                .unwrap()
                .is_none()
        );
        let _ = std::fs::remove_file(stereo);
        let _ = std::fs::remove_file(mono);
    }

    #[test]
    fn scratch_buffer_interpolates_between_frames() {
        let buffer = ScratchBuffer::from_samples(vec![0.0, 1.0, 2.0, 3.0], 1, 1000);
        // Сегмент между кадрами 1 и 2 в середине даёт 1.5 (для линейного
        // роста кубическая Catmull-Rom совпадает с линейной).
        let mid = buffer.interpolate(1.5, 0);
        assert!((mid - 1.5).abs() < 1e-4, "mid = {mid}");
    }
}
