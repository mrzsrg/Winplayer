//! Приведение формата источника к формату устройства вывода.
//!
//! rodio умеет пересчитывать частоту дискретизации сам, но в 0.18 делает это
//! линейной интерполяцией (`SampleRateConverter`). На 44,1 → 48 кГц это даёт
//! спад АЧХ до −6 дБ на 20 кГц и паразитные составляющие почти уровня сигнала
//! на 10 кГц (измеренный SNR 15 дБ). Поэтому частоту меняем сами — sinc-фильтром
//! из `rubato` (256 тапов, окно Blackman-Harris, кубическая интерполяция), —
//! а rodio получает уже готовую частоту устройства и ничего не пересчитывает
//! (`SampleRateConverter` при равных частотах работает как passthrough).
//!
//! Ресемплер живёт в потоке-продюсере (`DspSource`), а не в audio callback,
//! поэтому его стоимость не влияет на задержку вывода.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use rodio::Source;
use rodio::source::SeekError;
use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Adjustable, Async, FixedAsync, Indexing, Resampler, SincInterpolationParameters};

/// Кадров на один вызов ресемплера. 512 при 44,1 кГц — это ~12 мс:
/// накладные расходы на вызов ещё незаметны, а хвост тишины в конце
/// трека (последний блок всегда полный) — около 10 мс.
const CHUNK_FRAMES: usize = 512;

/// Длина sinc-фильтра в тапах. 256 даёт подавление зеркальных частот
/// порядка −100 дБ и полку АЧХ до ~0,9 Найквиста.
const SINC_LEN: usize = 256;

/// Допустимый темп протяжки. Ниже 0.25 и выше 4.0 ресемплер теряет смысл:
/// у «Ноты» скорости всего две (9,53 и 19,05 см/с, то есть 0.5x и 1.0x).
pub(crate) const MIN_SPEED: f32 = 0.25;
pub(crate) const MAX_SPEED: f32 = 4.0;

/// Насколько коэффициент ресемплера может отличаться от исходного.
///
/// Запас нужен для живой ручки строуба «винила»: темп меняется в пределах
/// ±8 %, но коэффициент `output / (input × speed)` меняется на ~17 % между
/// крайними положениями. `Async::set_resample_ratio_relative` допускает
/// изменения только в этих пределах; буферы выхода считаются по тому же
/// коэффициенту, поэтому запас закладывается при создании.
const MAX_RATIO_RELATIVE: f64 = 1.3;

/// Живой регулятор темпа для уже построенного ресемплера.
///
/// Пока ручка строуба «винила» в руке, `AudioPlayer::set_speed` не
/// переоткрывает трек: он пишет новый темп в общий атомик, а ресемплер
/// подхватывает его на следующем блоке (`ResamplingSource::apply_live_speed`).
/// Это даёт плавное изменение высоты тона без пауз и щелчков.
pub(crate) struct LiveSpeed {
    /// Текущий темп, который читает ресемплер.
    pub(crate) speed_bits: Arc<AtomicU32>,
    /// Темп, под который построен исходный коэффициент ресемплера.
    pub(crate) initial_speed: f32,
}

impl LiveSpeed {
    /// Пытается перевести ресемплер на темп `speed`.
    ///
    /// Возвращает `false`, если новый коэффициент вышел за допустимые
    /// пределы (например, переключение ленты 0.5× ↔ 1.0×): тогда вызывающий
    /// откатывается на полное переоткрытие источника с сохранением позиции.
    pub(crate) fn try_set(&self, speed: f32) -> bool {
        if !speed.is_finite() {
            return false;
        }
        let speed = speed.clamp(MIN_SPEED, MAX_SPEED);
        let relative = self.initial_speed as f64 / speed as f64;
        if !(1.0 / MAX_RATIO_RELATIVE..=MAX_RATIO_RELATIVE).contains(&relative) {
            return false;
        }
        self.speed_bits.store(speed.to_bits(), Ordering::Relaxed);
        true
    }
}

/// Создаёт sinc-ресемплер и считает размеры буферов.
///
/// `speed` — темп протяжки: 1.0 — как в записи, 0.5 — вдвое медленнее
/// (лента 9,53 см/с против 19,05). Скорость меняет соотношение
/// вход/выход, поэтому замедление — это обычный ресемплинг с другим
/// коэффициентом, а не повторная сборка фильтра.
///
/// Возвращает `(ресемплер, ёмкость выходного блока, блоков на выталкивание хвоста)`.
fn make_resampler(
    input_rate: u32,
    output_rate: u32,
    channels: usize,
    speed: f32,
) -> Option<(Async<f32>, usize, usize)> {
    let ratio = output_rate as f64 / (input_rate as f64 * speed as f64);
    let params = SincInterpolationParameters {
        sinc_len: SINC_LEN,
        ..Default::default()
    };
    let resampler = match Async::<f32>::new_sinc(
        ratio,
        MAX_RATIO_RELATIVE,
        &params,
        CHUNK_FRAMES,
        channels,
        FixedAsync::Input,
    ) {
        Ok(resampler) => resampler,
        Err(error) => {
            log::warn!("Resampler init failed ({error}); falling back to rodio");
            return None;
        }
    };
    let output_capacity = resampler.output_frames_max();
    let per_chunk = ((CHUNK_FRAMES as f64 * ratio).ceil() as usize).max(1);
    // Один блок тишины гарантированно выталкивает задержку фильтра (≈3 мс).
    let flush_chunks = resampler.output_delay() / per_chunk + 1;
    Some((resampler, output_capacity, flush_chunks))
}

/// Обёртка источника, пересчитывающая частоту дискретизации в частоту устройства.
///
/// `Source` реализован как поток: снаружи видны кадры уже в `output_rate`,
/// внутри источник читается блоками по [`CHUNK_FRAMES`] кадров.
pub(crate) struct ResamplingSource<S> {
    inner: S,
    resampler: Async<f32>,
    channels: usize,
    output_rate: u32,
    /// Входной блок: `CHUNK_FRAMES` кадров, interleaved.
    input: Vec<f32>,
    /// Выходной блок: `output_capacity` кадров, interleaved.
    output: Vec<f32>,
    output_capacity: usize,
    /// Сколько сэмплов готово в `output` и сколько из них уже отдано.
    out_samples: usize,
    out_pos: usize,
    /// Сколько блоков тишины осталось прогнать, чтобы вытолкнуть хвост
    /// из задержки фильтра (≈3 мс).
    flush_left: usize,
    flush_chunks: usize,
    /// Источник закончился: осталось только дочитать хвост.
    flushed: bool,
    done: bool,
    /// Живой регулятор темпа: общий атомик и исходная скорость. `None` —
    /// коэффициент ресемплера фиксирован (обычный трек или лента «Ноты»).
    live: Option<Arc<LiveSpeed>>,
    /// Темп, который сейчас задан ресемплеру.
    applied_speed: f32,
}

impl<S> ResamplingSource<S>
where
    S: Source<Item = f32>,
{
    /// Создаёт обёртку. При ошибке возвращает источник обратно, чтобы
    /// вызывающая сторона могла играть через штатный путь rodio.
    fn new(inner: S, output_rate: u32, speed: f32) -> Result<Self, S> {
        Self::new_with_live(inner, output_rate, speed, None)
    }

    /// Создаёт обёртку с живым регулятором темпа (см. [`LiveSpeed`]).
    fn new_with_live(
        inner: S,
        output_rate: u32,
        speed: f32,
        live: Option<Arc<LiveSpeed>>,
    ) -> Result<Self, S> {
        let channels = inner.channels().max(1) as usize;
        let input_rate = inner.sample_rate().max(1);
        let speed = if speed.is_finite() {
            speed.clamp(MIN_SPEED, MAX_SPEED)
        } else {
            1.0
        };
        let ratio = output_rate as f64 / (input_rate as f64 * speed as f64);
        if output_rate == 0 || !ratio.is_finite() || (ratio - 1.0).abs() < 1e-6 {
            return Err(inner);
        }
        let Some((resampler, output_capacity, flush_chunks)) =
            make_resampler(input_rate, output_rate, channels, speed)
        else {
            return Err(inner);
        };
        if (speed - 1.0).abs() < 1e-6 {
            log::info!(
                "Resampling {input_rate} Hz -> {output_rate} Hz (rubato sinc, {SINC_LEN} taps)"
            );
        } else {
            log::info!(
                "Resampling {input_rate} Hz -> {output_rate} Hz at {speed:.2}x (rubato sinc, {SINC_LEN} taps)"
            );
        }
        Ok(Self {
            inner,
            resampler,
            channels,
            output_rate,
            input: vec![0.0; CHUNK_FRAMES * channels],
            output: vec![0.0; output_capacity * channels],
            output_capacity,
            out_samples: 0,
            out_pos: 0,
            flush_left: 0,
            flush_chunks,
            flushed: false,
            done: false,
            live,
            applied_speed: speed,
        })
    }

    /// Подхватывает новый темп из общего атомика, не переоткрывая источник.
    ///
    /// Сравнение с `applied_speed` убирает лишние вызовы: ручка строуба
    /// пишет темп на каждое движение мыши, а блок ресемплера — один раз в
    /// ~12 мс. `ramp = true` сглаживает переход между блоками.
    fn apply_live_speed(&mut self) {
        let Some(live) = self.live.clone() else {
            return;
        };
        let speed = f32::from_bits(live.speed_bits.load(Ordering::Relaxed));
        if !speed.is_finite() {
            return;
        }
        let speed = speed.clamp(MIN_SPEED, MAX_SPEED);
        if (speed - self.applied_speed).abs() <= 1e-4 {
            return;
        }
        let relative = live.initial_speed as f64 / speed as f64;
        if self
            .resampler
            .set_resample_ratio_relative(relative, true)
            .is_ok()
        {
            self.applied_speed = speed;
        }
    }

    /// Читает и пересчитывает один блок. `false` — данных больше нет.
    fn refill(&mut self) -> bool {
        if self.done {
            return false;
        }
        self.apply_live_speed();
        let ch = self.channels;

        let indexing = if self.flush_left > 0 {
            self.flush_left -= 1;
            if self.flush_left == 0 {
                self.done = true;
            }
            // Хвост фильтра: блок чистой тишины.
            Indexing::new().partial_len(0)
        } else if self.flushed {
            self.done = true;
            return false;
        } else {
            let mut frames = 0usize;
            let mut eof = false;
            'fill: while frames < CHUNK_FRAMES {
                let base = frames * ch;
                for channel in 0..ch {
                    match self.inner.next() {
                        Some(sample) => self.input[base + channel] = sample,
                        None => {
                            eof = true;
                            break 'fill;
                        }
                    }
                }
                frames += 1;
            }
            // Хвост блока — нули: ресемплер читает его как тишину
            // (при `partial_len` — явно, иначе просто не смотрит).
            self.input[frames * ch..].fill(0.0);

            if frames == 0 {
                // Источник кончился ровно на границе блока.
                self.flushed = true;
                self.flush_left = self.flush_chunks;
                if self.flush_left == 0 {
                    self.done = true;
                    return false;
                }
                return self.refill();
            }
            if eof {
                // Последний блок короче `CHUNK_FRAMES`: `partial_len` уже
                // дополняет его тишиной и выталкивает задержку фильтра,
                // отдельный блок тишины не нужен.
                self.flushed = true;
                Indexing::new().partial_len(frames)
            } else {
                Indexing::new()
            }
        };

        let input_adapter = InterleavedSlice::new(&self.input, ch, CHUNK_FRAMES)
            .expect("input buffer is sized for exactly one chunk");
        let mut output_adapter =
            InterleavedSlice::new_mut(&mut self.output, ch, self.output_capacity)
                .expect("output buffer is sized for the maximum chunk");

        let written = match self.resampler.process_into_buffer(
            &input_adapter,
            &mut output_adapter,
            Some(&indexing),
        ) {
            Ok((_read, written)) => written,
            Err(error) => {
                log::warn!("Resampler failed ({error}); stopping playback");
                self.done = true;
                return false;
            }
        };
        if written == 0 {
            self.done = true;
            return false;
        }
        self.out_samples = written * ch;
        self.out_pos = 0;
        true
    }
}

impl<S> Iterator for ResamplingSource<S>
where
    S: Source<Item = f32>,
{
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if self.out_pos >= self.out_samples && !self.refill() {
            return None;
        }
        let sample = self.output[self.out_pos];
        self.out_pos += 1;
        Some(sample)
    }
}

impl<S> Source for ResamplingSource<S>
where
    S: Source<Item = f32>,
{
    fn current_frame_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> u16 {
        self.channels as u16
    }

    fn sample_rate(&self) -> u32 {
        self.output_rate
    }

    fn total_duration(&self) -> Option<Duration> {
        self.inner.total_duration()
    }

    fn try_seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        self.inner.try_seek(pos)?;
        // Фильтр не должен тянуть историю через точку перемотки.
        self.resampler.reset();
        self.applied_speed = self
            .live
            .as_ref()
            .map_or(self.applied_speed, |live| live.initial_speed);
        self.out_samples = 0;
        self.out_pos = 0;
        self.flush_left = 0;
        self.flushed = false;
        self.done = false;
        Ok(())
    }
}

/// Оборачивает источник ресемплером, если частота устройства отличается
/// от частоты файла. Возвращает исходный источник, если пересчёт не нужен
/// или ресемплер не удалось создать.
pub(crate) fn adapt(
    source: Box<dyn Source<Item = f32> + Send>,
    output_rate: Option<u32>,
) -> Box<dyn Source<Item = f32> + Send> {
    let Some(output_rate) = output_rate else {
        return source;
    };
    match ResamplingSource::new(source, output_rate, 1.0) {
        Ok(resampled) => Box::new(resampled),
        Err(source) => source,
    }
}

/// Обёртывает источник ресемплером с живым регулятором темпа.
///
/// Возвращает источник и, если ресемплер построен, общий регулятор для
/// [`AudioPlayer::set_speed`](crate::AudioPlayer::set_speed): дальнейшие
/// изменения темпа пишутся в атомик и подхватываются без переоткрытия.
/// При `speed == 1.0` обёртки нет (bit-perfect путь), поэтому живой
/// регулятор появится только после первой смены темпа.
pub(crate) fn with_speed_live(
    source: Box<dyn Source<Item = f32> + Send>,
    speed: f32,
    speed_bits: Arc<AtomicU32>,
) -> (Box<dyn Source<Item = f32> + Send>, Option<Arc<LiveSpeed>>) {
    if (speed - 1.0).abs() < 1e-6 {
        return (source, None);
    }
    let speed = if speed.is_finite() {
        speed.clamp(MIN_SPEED, MAX_SPEED)
    } else {
        return (source, None);
    };
    let rate = source.sample_rate().max(1);
    let live = Arc::new(LiveSpeed {
        speed_bits,
        initial_speed: speed,
    });
    match ResamplingSource::new_with_live(source, rate, speed, Some(Arc::clone(&live))) {
        Ok(resampled) => (Box::new(resampled), Some(live)),
        Err(source) => {
            log::warn!("Playback speed {speed:.2}x unavailable; playing at 1.0x");
            (source, None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;

    struct Sine {
        phase: f64,
        step: f64,
        left: usize,
        channels: u16,
        rate: u32,
    }

    impl Sine {
        fn new(freq: f64, rate: u32, channels: u16, frames: usize) -> Self {
            Self {
                phase: 0.0,
                step: 2.0 * PI as f64 * freq / rate as f64,
                left: frames,
                channels,
                rate,
            }
        }
    }

    impl Iterator for Sine {
        type Item = f32;

        fn next(&mut self) -> Option<f32> {
            if self.left == 0 {
                return None;
            }
            let value = (self.phase.sin() * 0.5) as f32;
            self.phase += self.step;
            self.left -= 1;
            Some(value)
        }
    }

    impl Source for Sine {
        fn current_frame_len(&self) -> Option<usize> {
            None
        }

        fn channels(&self) -> u16 {
            self.channels
        }

        fn sample_rate(&self) -> u32 {
            self.rate
        }

        fn total_duration(&self) -> Option<Duration> {
            None
        }
    }

    fn resample(freq: f64) -> Vec<f32> {
        let source = Sine::new(freq, 44_100, 1, 44_100);
        let resampled = match ResamplingSource::new(source, 48_000, 1.0) {
            Ok(resampled) => resampled,
            Err(_) => panic!("resampler construction failed"),
        };
        resampled.collect()
    }

    #[test]
    fn resampled_length_matches_ratio() {
        let out = resample(1_000.0);
        let expected = 48_000.0;
        // Последний блок ресемплера всегда полный, поэтому в конце
        // допустим хвост тишины размером меньше одного блока.
        let max_extra = (CHUNK_FRAMES as f64 * 48_000.0 / 44_100.0).ceil();
        assert!(
            out.len() as f64 >= expected && out.len() as f64 <= expected + max_extra,
            "resampled length {} is outside {expected}..{}",
            out.len(),
            expected + max_extra
        );
    }

    /// SNR синуса после ресемплинга: остаток после МНК-подгонки амплитуды
    /// и фазы основной гармоники. Окно — целое число периодов (0,2 с при
    /// 48 кГц), поэтому утечки нет, а в остаток попадают зеркальные
    /// составляющие и интермодуляция.
    fn measure_snr(out: &[f32], freq: f64) -> f64 {
        let start = 4_000;
        let frames = 9_600;
        let omega = 2.0 * std::f64::consts::PI * freq / 48_000.0;

        let (mut cc, mut ss, mut cs) = (0.0f64, 0.0f64, 0.0f64);
        let (mut xc, mut xs) = (0.0f64, 0.0f64);
        for i in 0..frames {
            let x = out[start + i] as f64;
            let c = (omega * i as f64).cos();
            let s = (omega * i as f64).sin();
            cc += c * c;
            ss += s * s;
            cs += c * s;
            xc += x * c;
            xs += x * s;
        }
        let det = cc * ss - cs * cs;
        let a = (xc * ss - xs * cs) / det;
        let b = (xs * cc - xc * cs) / det;

        let (mut err, mut sig) = (0.0f64, 0.0f64);
        for i in 0..frames {
            let c = (omega * i as f64).cos();
            let s = (omega * i as f64).sin();
            let fit = a * c + b * s;
            let e = out[start + i] as f64 - fit;
            err += e * e;
            sig += fit * fit;
        }
        10.0 * (sig / err).log10()
    }

    /// Главная проверка качества: на 5 кГц линейная интерполяция rodio даёт
    /// SNR ≈ 27 дБ, sinc-ресемплер должен дать заметно больше 80 дБ.
    #[test]
    fn sinc_resampler_keeps_signal_clean() {
        let snr = measure_snr(&resample(5_000.0), 5_000.0);
        assert!(snr > 80.0, "resampler SNR is only {snr:.1} dB");
    }

    /// Верхние частоты — главный пострадавший участок у линейной
    /// интерполяции: на 10 кГц её SNR 15 дБ, на 20 кГц — 4 дБ. Sinc-фильтр
    /// должен держать весь диапазон с большим запасом.
    #[test]
    fn sinc_resampler_keeps_high_frequencies_clean() {
        for freq in [10_000.0, 15_000.0, 20_000.0] {
            let snr = measure_snr(&resample(freq), freq);
            assert!(snr > 70.0, "{freq} Hz: resampler SNR is only {snr:.1} dB");
        }
    }

    /// Лента на 9,53 см/с: тот же вход растягивается вдвое, а тон синуса
    /// опускается на октаву. Проверяется и плотность сэмплов, и частота.
    #[test]
    fn half_speed_doubles_length_and_halves_pitch() {
        let source = Sine::new(1_000.0, 44_100, 1, 44_100);
        let half = match ResamplingSource::new(source, 44_100, 0.5) {
            Ok(resampled) => resampled,
            Err(_) => panic!("half-speed resampler construction failed"),
        };
        let out: Vec<f32> = half.collect();
        let expected = 88_200.0;
        let max_extra = (CHUNK_FRAMES as f64 * 2.0).ceil();
        assert!(
            out.len() as f64 >= expected && out.len() as f64 <= expected + max_extra,
            "half-speed length {} is outside {expected}..{}",
            out.len(),
            expected + max_extra
        );

        // Частота измеряется нулевыми пересечениями: на 500 Гц при 44,1 кГц
        // период — 88,2 сэмпла, и разрешение получается лучше герца.
        let start = 4_000;
        let frames = 44_100;
        let window = &out[start..start + frames];
        let mut crossings = 0usize;
        for pair in window.windows(2) {
            if pair[0] <= 0.0 && pair[1] > 0.0 {
                crossings += 1;
            }
        }
        let measured = crossings as f64 * 44_100.0 / frames as f64;
        assert!(
            (measured - 500.0).abs() < 2.0,
            "half speed should drop 1 kHz to 500 Hz, measured {measured:.1} Hz"
        );
    }

    /// «Ленточная» перемотка на 2x: тот же вход сжимается вдвое, а тон
    /// поднимается на октаву. Зеркало half-speed теста — здесь ratio
    /// ресемплера меньше единицы.
    #[test]
    fn double_speed_halves_length_and_doubles_pitch() {
        let source = Sine::new(1_000.0, 44_100, 1, 44_100);
        let dbl = match ResamplingSource::new(source, 44_100, 2.0) {
            Ok(resampled) => resampled,
            Err(_) => panic!("double-speed resampler construction failed"),
        };
        let out: Vec<f32> = dbl.collect();
        let expected = 22_050.0;
        let max_extra = CHUNK_FRAMES as f64;
        assert!(
            out.len() as f64 >= expected - 64.0 && out.len() as f64 <= expected + max_extra,
            "double-speed length {} is outside {expected}..{}",
            out.len() as f64,
            expected + max_extra
        );

        // Частота 2 кГц при 44,1 кГц — период 22,05 сэмпла; нулевые
        // пересечения на окне 20k сэмплов дают точность лучше 20 Гц.
        let start = 2_000;
        let frames = 20_000;
        let window = &out[start..start + frames];
        let mut crossings = 0usize;
        for pair in window.windows(2) {
            if pair[0] <= 0.0 && pair[1] > 0.0 {
                crossings += 1;
            }
        }
        let measured = crossings as f64 * 44_100.0 / frames as f64;
        assert!(
            (measured - 2_000.0).abs() < 20.0,
            "double speed should raise 1 kHz to 2 kHz, measured {measured:.1} Hz"
        );
    }

    /// Единичный темп не должен создавать обёртку: bit-perfect путь остаётся
    /// без ресемплера.
    #[test]
    fn unity_speed_bypasses_the_resampler() {
        let source = Sine::new(1_000.0, 44_100, 1, 441);
        assert!(
            ResamplingSource::new(source, 44_100, 1.0).is_err(),
            "speed 1.0 at the native rate must not resample"
        );
    }

    /// Живой регулятор меняет коэффициент уже построенного ресемплера:
    /// тот же вход при 1.08× даёт заметно меньше выходных сэмплов, чем при
    /// 0.92×, без пересборки источника. Это путь ручки строуба «винила».
    #[test]
    fn live_speed_updates_ratio_without_rebuilding() {
        let slow_bits = Arc::new(AtomicU32::new(0.92f32.to_bits()));
        let (slow, live) = with_speed_live(
            Box::new(Sine::new(1_000.0, 44_100, 1, 44_100)),
            0.92,
            slow_bits,
        );
        assert!(live.is_some(), "0.92x must build a resampler");
        let slow_len = slow.collect::<Vec<f32>>().len();

        let fast_bits = Arc::new(AtomicU32::new(0.92f32.to_bits()));
        let (fast, live) = with_speed_live(
            Box::new(Sine::new(1_000.0, 44_100, 1, 44_100)),
            0.92,
            fast_bits,
        );
        let live = live.expect("0.92x must build a resampler");
        assert!(live.try_set(1.08), "±8 % must stay inside the ratio bounds");
        let fast_len = fast.collect::<Vec<f32>>().len();

        assert!(
            fast_len < slow_len,
            "live speed-up did not shorten the output: {fast_len} >= {slow_len}"
        );
        let ratio = slow_len as f64 / fast_len as f64;
        assert!(
            (ratio - 1.08 / 0.92).abs() < 0.05,
            "live ratio {ratio:.3} != 1.08/0.92"
        );
    }

    /// Большая смена темпа (лента 0.5× ↔ 1.0×) не влезает в допустимый
    /// коэффициент живого ресемплера: `try_set` её отклоняет, и плеер
    /// переоткрывает источник, как раньше.
    #[test]
    fn live_speed_rejects_out_of_bounds_changes() {
        let bits = Arc::new(AtomicU32::new(0.5f32.to_bits()));
        let live = LiveSpeed {
            speed_bits: Arc::clone(&bits),
            initial_speed: 0.5,
        };
        assert!(!live.try_set(1.0), "0.5x -> 1.0x must be rebuilt");
        assert_eq!(f32::from_bits(bits.load(Ordering::Relaxed)), 0.5);
        // Небольшая подстройка вокруг исходной скорости допустима.
        assert!(live.try_set(0.52));
        assert_eq!(f32::from_bits(bits.load(Ordering::Relaxed)), 0.52);
    }
}
