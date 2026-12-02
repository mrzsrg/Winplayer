//! Потоковый источник с тембром, громкостью и метром.

use super::filter::Tone;
use super::spectrum::{SampleRing, SpectrumWindow};
use super::*;

/// Потоковый источник: декодирование и тембр выполняются в отдельном потоке,
/// audio callback забирает готовые кадры из lock-free кольца и применяет
/// громкость/баланс (чтобы ручки реагировали мгновенно).
pub(crate) struct DspSource {
    pub(super) ring: Arc<SampleRing>,
    finished: Arc<AtomicBool>,
    seek: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    producer: Option<JoinHandle<()>>,
    /// Громкость и баланс читаются прямо в audio callback: правка ручки
    /// слышна сразу, без ожидания перезаписи кольцевого буфера.
    volume: Arc<AtomicU32>,
    balance: Arc<AtomicU32>,
    /// Уровни каналов (регуляторы «СПРОИЗВЕДЕНИЕ» магнитофона «Нота-202»).
    /// Это отдельная пара ручек поверх общей громкости: ею балансируют каналы
    /// записи, не трогая VOL главного окна.
    left_level: Arc<AtomicU32>,
    right_level: Arc<AtomicU32>,
    channels: u32,
    sample_rate: u32,
    total_duration: Option<Duration>,
    frame: Vec<f32>,
    frame_pos: usize,
    meter_l: Arc<AtomicU32>,
    meter_r: Arc<AtomicU32>,
    spectrum: Arc<SpectrumWindow>,
    meter_sum_l: f64,
    meter_sum_r: f64,
    meter_frames: usize,
    /// Сглаженные усиления каналов (см. [`VOLUME_RAMP_SEC`]).
    gain_l: f32,
    gain_r: f32,
    gain_coeff: f32,
}

/// Громкость, баланс и уровни каналов → независимые усиления левого и правого
/// канала.
///
/// Баланс сводит каналы к одному (как регулятор BALANCE главного окна), а
/// уровни каналов «Ноты» ослабляют каждый канал отдельно: 1.0 — полная
/// громкость, 0.0 — канал молчит.
pub(super) fn channel_gains(
    volume: f32,
    balance: f32,
    left_level: f32,
    right_level: f32,
) -> (f32, f32) {
    let volume = volume.clamp(0.0, 1.0);
    let balance = balance.clamp(-1.0, 1.0);
    let (left, right) = if balance < 0.0 {
        (volume, volume * (1.0 + balance))
    } else {
        (volume * (1.0 - balance), volume)
    };
    (
        left * left_level.clamp(0.0, 1.0),
        right * right_level.clamp(0.0, 1.0),
    )
}

fn take_seek(seek: &AtomicU64) -> Option<Duration> {
    let value = seek.swap(0, Ordering::AcqRel);
    (value != 0).then(|| Duration::from_millis(value - 1))
}

impl DspSource {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new<I: Source<Item = f32> + Send + 'static>(
        inner: I,
        tone: Arc<Mutex<Tone>>,
        spectrum: Arc<SpectrumWindow>,
        volume: Arc<AtomicU32>,
        balance: Arc<AtomicU32>,
        left_level: Arc<AtomicU32>,
        right_level: Arc<AtomicU32>,
        meter_l: Arc<AtomicU32>,
        meter_r: Arc<AtomicU32>,
    ) -> Self {
        let channels = inner.channels().max(1) as u32;
        let sample_rate = inner.sample_rate().max(1);

        {
            let mut tone = tone.lock_ok();
            tone.configure(sample_rate, channels);
            tone.reset();
        }

        let total_duration = inner.total_duration();
        let ring = Arc::new(SampleRing::new(
            ((sample_rate as f32 * STREAM_BUFFER_SECS) as usize).max(DECODE_BLOCK_FRAMES * 2),
            channels as usize,
        ));
        let finished = Arc::new(AtomicBool::new(false));
        let seek = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));

        let producer = {
            let producer_ring = Arc::clone(&ring);
            let producer_finished = Arc::clone(&finished);
            let producer_seek = Arc::clone(&seek);
            let producer_stop = Arc::clone(&stop);
            match thread::Builder::new()
                .name("wp-audio-stream".into())
                .spawn(move || {
                    produce(
                        inner,
                        tone,
                        producer_ring,
                        producer_finished,
                        producer_seek,
                        producer_stop,
                        channels,
                    );
                }) {
                Ok(handle) => Some(handle),
                Err(error) => {
                    log::error!("Failed to spawn audio producer thread: {error}");
                    finished.store(true, Ordering::Release);
                    None
                }
            }
        };

        let prefill =
            ((sample_rate as f32 * STREAM_PREFILL_SECS) as usize).min(ring.capacity_frames() / 2);
        let deadline = Instant::now() + Duration::from_millis(STREAM_PREFILL_TIMEOUT_MS);
        while ring.available_frames() < prefill
            && !finished.load(Ordering::Acquire)
            && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(1));
        }

        let gain_coeff = 1.0 - (-1.0 / (sample_rate as f32 * VOLUME_RAMP_SEC)).exp();

        Self {
            ring,
            finished,
            seek,
            stop,
            producer,
            volume,
            balance,
            left_level,
            right_level,
            channels,
            sample_rate,
            total_duration,
            frame: vec![0.0; channels as usize],
            frame_pos: channels as usize,
            meter_l,
            meter_r,
            spectrum,
            meter_sum_l: 0.0,
            meter_sum_r: 0.0,
            meter_frames: 0,
            gain_l: 0.0,
            gain_r: 0.0,
            gain_coeff,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn produce<I: Source<Item = f32>>(
    mut inner: I,
    tone: Arc<Mutex<Tone>>,
    ring: Arc<SampleRing>,
    finished: Arc<AtomicBool>,
    seek: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    channels: u32,
) {
    let ch = channels.max(1) as usize;
    let mut block = vec![0.0f32; DECODE_BLOCK_FRAMES * ch];
    let mut exhausted = false;

    while !stop.load(Ordering::Acquire) {
        if let Some(pos) = take_seek(&seek) {
            ring.flush();
            tone.lock_ok().reset();
            if let Err(error) = inner.try_seek(pos) {
                log::warn!("Seek to {pos:?} failed in producer: {error}");
            }
            finished.store(false, Ordering::Release);
            exhausted = false;
        }

        if exhausted {
            thread::sleep(Duration::from_millis(5));
            continue;
        }

        if ring.free_frames() < DECODE_BLOCK_FRAMES {
            thread::sleep(Duration::from_millis(2));
            continue;
        }

        let mut frames = 0usize;
        'decode: while frames < DECODE_BLOCK_FRAMES {
            let base = frames * ch;
            for i in 0..ch {
                match inner.next() {
                    Some(sample) => block[base + i] = sample,
                    None => break 'decode,
                }
            }
            frames += 1;
        }

        if frames == 0 {
            exhausted = true;
            finished.store(true, Ordering::Release);
            continue;
        }

        let samples = &mut block[..frames * ch];
        tone.lock_ok().process(samples, channels);

        let written = ring.write_frames(samples);
        debug_assert_eq!(written, frames, "ring space was reserved before decoding");
    }

    finished.store(true, Ordering::Release);
}

/// Постоянная времени атаки стрелки VU: почти мгновенно следует за пиком.
const METER_ATTACK_SECONDS: f32 = 0.03;
/// Постоянная времени спада стрелки VU: плавное возвращение к нулю.
const METER_RELEASE_SECONDS: f32 = 0.35;
/// Шумовой порог метра (−50 дБFS): тише — стрелка стоит в покое.
const METER_GATE_RMS: f32 = 0.003_162_3;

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

impl DspSource {
    /// Применяет громкость/баланс к только что прочитанному кадру.
    ///
    /// Раньше усиление применялось в потоке-продюсере, из-за чего изменение
    /// ручки ждало перезаписи кольцевого буфера (сотни миллисекунд). Теперь
    /// его делает audio callback: реакция на VOL/BALANCE — в пределах одного
    /// буфера звуковой карты (~10–20 мс). Усиление сглаживается по кадрам,
    /// чтобы шаг ручки не давал ступеньку (щелчок) в сигнале.
    fn apply_mix_frame(&mut self) {
        let volume = f32::from_bits(self.volume.load(Ordering::Relaxed));
        let balance = f32::from_bits(self.balance.load(Ordering::Relaxed));
        let left_level = f32::from_bits(self.left_level.load(Ordering::Relaxed));
        let right_level = f32::from_bits(self.right_level.load(Ordering::Relaxed));
        let (target_l, target_r) = channel_gains(volume, balance, left_level, right_level);
        self.gain_l += (target_l - self.gain_l) * self.gain_coeff;
        self.gain_r += (target_r - self.gain_r) * self.gain_coeff;
        if let Some(left) = self.frame.first_mut() {
            *left *= self.gain_l;
        }
        if self.channels > 1
            && let Some(right) = self.frame.get_mut(1)
        {
            *right *= self.gain_r;
        }
    }

    fn accumulate_meter(&mut self, sample: f32) {
        let channel = self.frame_pos - 1;
        let energy = (sample as f64) * (sample as f64);
        if self.channels > 1 {
            match channel {
                0 => self.meter_sum_l += energy,
                1 => self.meter_sum_r += energy,
                _ => {}
            }
            if channel + 1 == self.channels as usize {
                self.meter_frames += 1;
                self.push_spectrum();
            }
        } else {
            self.meter_sum_l += energy;
            self.meter_sum_r += energy;
            self.meter_frames += 1;
            self.push_spectrum();
        }

        if self.meter_frames >= DECODE_BLOCK_FRAMES {
            self.flush_meter();
        }
    }

    fn push_spectrum(&self) {
        if self.frame.is_empty() {
            return;
        }
        let sum: f32 = self.frame.iter().sum();
        self.spectrum.push(sum / self.frame.len() as f32);
    }

    fn flush_meter(&mut self) {
        let frames = self.meter_frames;
        if frames == 0 {
            return;
        }
        let dt = frames as f32 / self.sample_rate.max(1) as f32;
        let attack = (-dt / METER_ATTACK_SECONDS).exp();
        let release = (-dt / METER_RELEASE_SECONDS).exp();
        let rms_l = (self.meter_sum_l / frames as f64).sqrt() as f32;
        let rms_r = (self.meter_sum_r / frames as f64).sqrt() as f32;
        update_meter(&self.meter_l, rms_l, attack, release);
        update_meter(&self.meter_r, rms_r, attack, release);
        self.meter_sum_l = 0.0;
        self.meter_sum_r = 0.0;
        self.meter_frames = 0;
    }
}

impl Iterator for DspSource {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if self.frame_pos >= self.frame.len() {
            let got = self.ring.read_frame(&mut self.frame);
            if !got {
                if self.finished.load(Ordering::Acquire) {
                    return None;
                }
                self.frame.fill(0.0);
            }
            self.apply_mix_frame();
            self.frame_pos = 0;
        }
        let sample = self.frame[self.frame_pos];
        self.frame_pos += 1;
        self.accumulate_meter(sample);
        Some(sample)
    }
}

impl Source for DspSource {
    fn current_frame_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> u16 {
        self.channels as u16
    }

    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn total_duration(&self) -> Option<Duration> {
        self.total_duration
    }

    fn try_seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        let millis = pos.as_millis().min(u64::MAX as u128 - 1) as u64;
        self.seek.store(millis + 1, Ordering::Release);
        self.finished.store(false, Ordering::Release);
        self.ring.flush();
        self.frame.fill(0.0);
        self.frame_pos = self.frame.len();
        Ok(())
    }
}

impl Drop for DspSource {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.producer.take();
    }
}
