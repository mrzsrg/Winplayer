use super::dsp::channel_gains;
use super::spectrum::SampleRing;
use super::*;

use std::f32::consts::PI;

#[test]
fn flat_tone_is_passthrough() {
    let mut tone = Tone::new(44100, 1);
    let input = [0.99f32, -0.99, 1.0, -1.0, 0.93, 0.5, -0.25];
    let mut buf = input;
    tone.process(&mut buf, 1);
    for (before, after) in input.iter().zip(buf.iter()) {
        assert!(
            (before - after).abs() < 1e-6,
            "flat tone changed sample: {before} -> {after}"
        );
    }
}

/// `magnitude_at` должен совпадать с номиналом полки: +12 дБ — это ×3.98
/// на плато, −12 дБ — ×0.251, а тождественный фильтр — ровно 1.0.
#[test]
fn biquad_magnitude_matches_shelf_response() {
    let identity = Biquad::new().magnitude_at(1000.0, 44100);
    assert!((identity - 1.0).abs() < 1e-6, "identity = {identity}");

    let mut shelf = Biquad::new();
    shelf.set_low_shelf(BASS_FREQ_HZ, 44100, 12.0);
    let boost = shelf.magnitude_at(20.0, 44100);
    assert!((boost - 3.98).abs() < 0.1, "boost = {boost}");

    shelf.set_low_shelf(BASS_FREQ_HZ, 44100, -12.0);
    let cut = shelf.magnitude_at(20.0, 44100);
    assert!((cut - 0.251).abs() < 0.02, "cut = {cut}");

    // Высокочастотная полка: плато на верхнем краю.
    shelf.set_high_shelf(TREBLE_FREQ_HZ, 44100, 12.0);
    let treble = shelf.magnitude_at(19_000.0, 44100);
    assert!((treble - 3.98).abs() < 0.2, "treble = {treble}");
}

/// Отрицательный тембр только ослабляет сигнал в полосе, поэтому
/// pre-gain не нужен и обязан остаться единицей.
#[test]
fn pre_gain_is_unity_for_cuts() {
    let mut tone = Tone::new(44100, 2);
    tone.params().set_bass(-12.0);
    tone.params().set_treble(-12.0);
    let mut buf = [0.0f32; 8];
    tone.process(&mut buf, 2);
    assert!(
        (tone.pre_gain - 1.0).abs() < 1e-6,
        "pre_gain = {}",
        tone.pre_gain
    );
}

/// +12 дБ буста — это ×3.98; pre-gain с запасом 0.5 дБ должен быть около
/// 0.237, то есть чуть меньше 1/3.98.
#[test]
fn pre_gain_compensates_max_boost() {
    let mut tone = Tone::new(44100, 2);
    tone.params().set_bass(12.0);
    let mut buf = [0.0f32; 8];
    tone.process(&mut buf, 2);
    assert!(
        tone.pre_gain > 0.2 && tone.pre_gain < 0.25,
        "pre_gain = {}",
        tone.pre_gain
    );
}

/// Главное свойство замены лимитера: синус полной шкалы с максимальным
/// бустом обеих полок не выходит за 1.0, и это достигается линейно.
#[test]
fn full_scale_sine_with_max_boost_does_not_clip() {
    let mut tone = Tone::new(44100, 1);
    tone.params().set_bass(12.0);
    tone.params().set_treble(12.0);

    let n = 44100usize;
    let mut buf: Vec<f32> = (0..n)
        .map(|i| (2.0 * PI * 40.0 * i as f32 / 44100.0).sin())
        .collect();
    tone.process(&mut buf, 1);

    let peak = buf[n / 2..].iter().fold(0.0f32, |acc, s| acc.max(s.abs()));
    assert!(peak <= 1.0, "peak {peak} exceeds full scale");
    assert!(
        peak > 0.5,
        "pre-gain must not silence the signal: peak {peak}"
    );
}

#[test]
fn tone_params_clamp_to_max() {
    let params = ToneParams::new();
    params.set_bass(99.0);
    params.set_treble(-99.0);
    assert!((params.bass_db() - TONE_MAX_DB).abs() < 1e-6);
    assert!((params.treble_db() + TONE_MAX_DB).abs() < 1e-6);
}

#[test]
fn noise_reduction_cuts_highs_only() {
    let sample_rate = 44_100;
    let frames = 8192usize;
    // RMS установившейся части синуса: начало пропускаем, чтобы переходный
    // процесс биквада не попал в измерение.
    fn rms_of(tone: &mut Tone, freq: f32, sample_rate: u32, frames: usize) -> f32 {
        let mut buf: Vec<f32> = (0..frames)
            .map(|i| 0.5 * (2.0 * PI * freq * i as f32 / sample_rate as f32).sin())
            .collect();
        tone.process(&mut buf, 1);
        let tail = &buf[frames / 2..];
        (tail.iter().map(|s| s * s).sum::<f32>() / tail.len() as f32).sqrt()
    }

    let mut tone = Tone::new(sample_rate, 1);
    let flat_low = rms_of(&mut tone, 1_000.0, sample_rate, frames);
    let flat_high = rms_of(&mut tone, 10_000.0, sample_rate, frames);

    // СШП включена на полную: 1 кГц почти не трогаем (≈ −2 дБ), 10 кГц
    // режем по кривой декодера Dolby B (≈ −10 дБ).
    tone.params().set_noise(true, 1.0);
    tone.reset();
    let cut_low = rms_of(&mut tone, 1_000.0, sample_rate, frames);
    tone.reset();
    let cut_high = rms_of(&mut tone, 10_000.0, sample_rate, frames);
    let low_db = 20.0 * (cut_low / flat_low).log10();
    let high_db = 20.0 * (cut_high / flat_high).log10();
    assert!(low_db > -3.0 && low_db < -0.5, "1 kHz: {low_db:.1} dB");
    assert!(high_db < -8.0, "10 kHz ослаблен слабо: {high_db:.1} dB");
    assert!(
        high_db > -11.0,
        "10 kHz ослаблен слишком сильно: {high_db:.1} dB"
    );

    // Глубина регулятора масштабирует ослабление: половина хода — половина
    // дБ-ослабления.
    tone.params().set_noise(true, 0.5);
    tone.reset();
    let half = rms_of(&mut tone, 10_000.0, sample_rate, frames);
    let half_db = 20.0 * (half / flat_high).log10();
    assert!(
        (half_db - high_db * 0.5).abs() < 1.0,
        "половина глубины: {half_db:.1} dB при полной {high_db:.1} dB"
    );

    // Отжатая клавиша возвращает прозрачный тракт.
    tone.params().set_noise(false, 1.0);
    tone.reset();
    let off = rms_of(&mut tone, 10_000.0, sample_rate, frames);
    assert!(
        (off - flat_high).abs() / flat_high < 0.02,
        "выключенная СШП меняет сигнал: {off} vs {flat_high}"
    );
}

#[test]
fn sample_ring_roundtrip_and_flush() {
    let ring = SampleRing::new(8, 2);
    let frames = [1.0, -1.0, 2.0, -2.0, 3.0, -3.0];
    assert_eq!(ring.write_frames(&frames), 3);
    assert_eq!(ring.available_frames(), 3);

    let mut out = [0.0f32; 2];
    assert!(ring.read_frame(&mut out));
    assert_eq!(out, [1.0, -1.0]);

    ring.flush();
    assert_eq!(ring.available_frames(), 0);
    assert!(!ring.read_frame(&mut out));
}

/// Ждёт, пока продюсер декодирует весь клип в кольцевой буфер.
///
/// Тестовый клип короче кольца, поэтому продюсер заполняет буфер целиком.
/// Флаг `finished` при этом ещё не выставлен: продюсер узнаёт о конце
/// клипа только на следующей попытке декодирования, а до неё он ждёт
/// свободного места в кольце. Без ожидания «жаждущий» потребитель
/// (`collect`) вычитывает буфер быстрее, чем продюсер его наполняет,
/// и получает лишние нули вместо данных — тест становится плавающим.
fn wait_for_clip(source: &DspSource, frames: usize) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while source.ring.available_frames() < frames && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn dsp_source_streams_samples_from_producer_thread() {
    let frames = 4000usize;
    let data: Vec<f32> = (0..frames * 2)
        .map(|i| 0.1 * ((i / 2) as f32 * 0.01).sin())
        .collect();
    let inner = rodio::buffer::SamplesBuffer::new(2, 44100, data.clone());
    let tone = Arc::new(Mutex::new(Tone::new(44100, 2)));
    let spectrum = Arc::new(SpectrumWindow::new(1024));
    let volume = Arc::new(AtomicU32::new(0.5f32.to_bits()));
    let balance = Arc::new(AtomicU32::new(0.0f32.to_bits()));
    let left_level = Arc::new(AtomicU32::new(1.0f32.to_bits()));
    let right_level = Arc::new(AtomicU32::new(1.0f32.to_bits()));
    let meter_l = Arc::new(AtomicU32::new(0));
    let meter_r = Arc::new(AtomicU32::new(0));

    let mut source = DspSource::new(
        inner,
        tone,
        Arc::clone(&spectrum),
        volume,
        balance,
        left_level,
        right_level,
        meter_l,
        meter_r,
    );
    wait_for_clip(&source, frames);
    // Читаем ровно длину клипа: `finished` продюсер выставит только после
    // того, как освободится место в кольце, поэтому `collect()` до конца
    // итератора добавил бы «тишину» underrun'а.
    let output: Vec<f32> = source.by_ref().take(data.len()).collect();
    assert_eq!(output.len(), data.len());
    // Первые ~15 мс — плавный фейд-ин (защита от щелчка на старте),
    // поэтому сравниваем установившийся участок.
    let skip_samples = 2_000 * 2;
    for (before, after) in data.iter().zip(output.iter()).skip(skip_samples) {
        assert!(
            (after - before * 0.5).abs() < 1e-6,
            "volume must be applied to the output frame: {before} -> {after}"
        );
    }
    assert!(spectrum.latest(256).iter().any(|s| *s != 0.0));
}

fn meter_after_playback(amplitude: f32, volume: f32) -> f32 {
    let sample_rate = 44100;
    let frames = 4000usize;
    let data: Vec<f32> = (0..frames * 2)
        .map(|i| amplitude * (i as f32 * 0.1).sin())
        .collect();
    let inner = rodio::buffer::SamplesBuffer::new(2, sample_rate, data);
    let tone = Arc::new(Mutex::new(Tone::new(sample_rate, 2)));
    let spectrum = Arc::new(SpectrumWindow::new(256));
    let volume_atom = Arc::new(AtomicU32::new(volume.to_bits()));
    let balance_atom = Arc::new(AtomicU32::new(0.0f32.to_bits()));
    let left_atom = Arc::new(AtomicU32::new(1.0f32.to_bits()));
    let right_atom = Arc::new(AtomicU32::new(1.0f32.to_bits()));
    let meter_l = Arc::new(AtomicU32::new(0));
    let meter_r = Arc::new(AtomicU32::new(0));
    let mut source = DspSource::new(
        inner,
        tone,
        spectrum,
        volume_atom,
        balance_atom,
        left_atom,
        right_atom,
        Arc::clone(&meter_l),
        meter_r,
    );
    wait_for_clip(&source, frames);
    let played = source.by_ref().take(frames * 2).count();
    assert_eq!(played, frames * 2);
    f32::from_bits(meter_l.load(Ordering::Relaxed))
}

#[test]
fn channel_levels_scale_each_side_independently() {
    // Уровни 1.0 ничего не меняют: тракт прежний.
    assert_eq!(channel_gains(0.8, 0.0, 1.0, 1.0), (0.8, 0.8));
    // Левый канал приглушён — правый не тронут.
    let (left, right) = channel_gains(0.8, 0.0, 0.5, 1.0);
    assert!((left - 0.4).abs() < 1e-6 && (right - 0.8).abs() < 1e-6);
    // Ноль — канал молчит, второй продолжает играть.
    let (left, right) = channel_gains(0.8, 0.0, 0.0, 1.0);
    assert_eq!(left, 0.0);
    assert!((right - 0.8).abs() < 1e-6);
    // Баланс и уровень канала перемножаются: вправо — левый уже ослаблен.
    let (left, right) = channel_gains(1.0, 0.5, 0.5, 1.0);
    assert!((left - 0.25).abs() < 1e-6 && (right - 1.0).abs() < 1e-6);
    // Уровни зажаты в 0..1, суммарное усиление не превышает громкость.
    let (left, right) = channel_gains(0.5, 0.0, 7.0, -3.0);
    assert_eq!((left, right), (0.5, 0.0));
}

#[test]
fn vu_meter_follows_volume_and_stops_in_silence() {
    let full = meter_after_playback(1.0, 1.0);
    let mid = meter_after_playback(1.0, 0.7);
    let low = meter_after_playback(1.0, 0.4);
    let silent = meter_after_playback(1.0, 0.0);

    assert_eq!(silent, 0.0, "при нулевой громкости метр должен быть 0");
    assert!(full > mid && mid > low, "{full} {mid} {low}");
    assert!(low > 0.25, "метр слишком тихий на 0.4: {low}");
}

#[test]
fn vu_meter_ignores_noise_below_gate() {
    assert_eq!(
        meter_after_playback(0.002, 1.0),
        0.0,
        "шум ниже порога не должен отклонять стрелку"
    );
}
