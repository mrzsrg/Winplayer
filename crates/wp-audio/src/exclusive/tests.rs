use super::device::FORMAT_PRIORITY;
use super::sink::{AliveGuard, Dither, ExclusiveSink, SampleFormat, Shared};
use super::*;

/// Собирает sink с заданным состоянием рендер-потока — без устройства.
fn sink(alive: bool, ended: bool) -> ExclusiveSink {
    let shared = Arc::new(Shared {
        paused: AtomicBool::new(false),
        stop: AtomicBool::new(false),
        ended: AtomicBool::new(ended),
        alive: AtomicBool::new(alive),
        seek_ms: AtomicU64::new(0),
        effects: Arc::new(Mutex::new(EffectMixer::new())),
        replacement: Mutex::new(None),
    });
    ExclusiveSink {
        handle: Mutex::new(None),
        shared,
        latency_ms: 50,
    }
}

/// Живой поток обслуживает трек, поэтому sink не считается пустым.
#[test]
fn live_sink_is_not_empty() {
    let sink = sink(true, false);
    assert!(sink.is_alive());
    assert!(!sink.empty());
}

/// Завершившийся поток не рендерит ни трек, ни эффекты: плеер должен
/// увидеть конец трека и заново открыть выход.
#[test]
fn dead_sink_reports_empty() {
    let sink = sink(false, false);
    assert!(!sink.is_alive());
    assert!(sink.empty());
}

/// Флаг жизни гасится при выходе из рендер-цикла (в том числе по панике).
#[test]
fn alive_guard_clears_flag_on_drop() {
    let shared = Arc::clone(&sink(true, false).shared);
    assert!(shared.alive.load(Ordering::Acquire));
    {
        let _guard = AliveGuard(Arc::clone(&shared));
        assert!(shared.alive.load(Ordering::Acquire));
    }
    assert!(!shared.alive.load(Ordering::Acquire));
}

/// Форматы перебираются от лучшего к худшему: 32-битные раньше 24/16.
#[test]
fn format_priority_descends_in_resolution() {
    let bits: Vec<u16> = FORMAT_PRIORITY.iter().map(|format| format.bits()).collect();
    assert_eq!(bits, [32, 32, 24, 16]);
}

/// TPDF лежит в пределах одного младшего разряда и реально покрывает
/// почти весь диапазон.
#[test]
fn dither_is_tpdf_bounded() {
    let mut dither = Dither::new();
    let (mut min, mut max) = (0.0f32, 0.0f32);
    for _ in 0..100_000 {
        let value = dither.next();
        min = min.min(value);
        max = max.max(value);
    }
    assert!(
        min < -0.99 && max > 0.99,
        "TPDF must cover almost [-1, 1]: {min}..{max}"
    );
    assert!(
        min >= -1.0 && max <= 1.0,
        "TPDF must stay within one LSB: {min}..{max}"
    );
}

/// 24-битное квантование округляет к ближайшему, а не усекает к нулю.
#[test]
fn i24_rounds_to_nearest() {
    let mut dither = Dither::new();
    let mut buf = [0u8; 6];
    let half_lsb = 0.5 / 8_388_608.0;
    unsafe {
        SampleFormat::I24.write(buf.as_mut_ptr(), 0, half_lsb, &mut dither);
        SampleFormat::I24.write(buf.as_mut_ptr(), 1, -half_lsb, &mut dither);
    }
    assert_eq!(i32::from_le_bytes([buf[0], buf[1], buf[2], 0]), 1);
    assert_eq!(i32::from_le_bytes([buf[3], buf[4], buf[5], 0xFF]), -1);
}

/// 16-битный выход: ошибка не больше 1 LSB, и дизер добавляет шум даже
/// к цифровой тишине (иначе это было бы просто округление).
#[test]
fn i16_dither_keeps_error_within_one_lsb() {
    let mut dither = Dither::new();
    let mut buf = [0u8; 2];
    let mut silent_noise = 0usize;
    for i in 0..2000 {
        let sample = if i % 2 == 0 { 0.0 } else { 0.25 };
        unsafe { SampleFormat::I16.write(buf.as_mut_ptr(), 0, sample, &mut dither) };
        let value = i16::from_le_bytes(buf) as f32;
        let ideal = sample * 32_768.0;
        assert!(
            (value - ideal).abs() <= 1.0,
            "quantization error above 1 LSB: {value} vs {ideal}"
        );
        if sample == 0.0 && value != 0.0 {
            silent_noise += 1;
        }
    }
    assert!(silent_noise > 0, "dither must add noise to digital silence");
}
