//! Проверка звукового тракта **тем же путём, что и приложение**.
//!
//! `live_probe` работает с `AudioPlayer` напрямую. Здесь используется
//! [`AudioDriver`] — тип, которым владеет `winplayer`: команды идут через канал
//! в отдельный аудиопоток, а состояние читается через общий `Arc<AudioState>`.
//! Поэтому проба ловит и ошибки прокладки (порядок команд, громкость/тембр,
//! жизненный цикл драйвера), которые прямой вызов не заметит.
//!
//! Порядок команд повторяет приложение:
//! 1. `set_volume(0.7)` — громкость, с которой стартует главное окно;
//! 2. `set_tone(0, 0)` — нейтральный тембр;
//! 3. `open(файл)` → ждём загрузки;
//! 4. `pause()` (как в логе «Playback: paused») → `play()`.
//!
//! Запуск: `cargo run -p wp-audio --example app_path_probe -- <аудиофайл>`

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use log::{Metadata, Record};
use wp_audio::AudioDriver;

/// Печать логов аудиокрейта в stdout: видно строки exclusive-потока.
static PRINT_LOGS: AtomicBool = AtomicBool::new(true);

struct StdoutLogger;

impl log::Log for StdoutLogger {
    fn enabled(&self, _meta: &Metadata) -> bool {
        PRINT_LOGS.load(Ordering::Relaxed)
    }

    fn log(&self, record: &Record) {
        if self.enabled(record.metadata()) {
            println!(
                "    [{:<5} {}] {}",
                record.level(),
                record.target(),
                record.args()
            );
        }
    }

    fn flush(&self) {}
}

static LOGGER: StdoutLogger = StdoutLogger;

fn main() {
    let _ = log::set_logger(&LOGGER);
    log::set_max_level(log::LevelFilter::Debug);

    let path = std::env::args()
        .nth(1)
        .expect("usage: app_path_probe <audio file>");

    let driver = AudioDriver::new().expect("audio driver");
    println!("driver up, volume={:.2}", driver.volume());

    // 1–2. То, что главное окно выставляет сразу после старта.
    driver.set_volume(0.7);
    driver.set_tone(0.0, 0.0);

    // 3. Открытие и ожидание загрузки.
    driver.open(Path::new(&path));
    let deadline = Instant::now() + Duration::from_secs(10);
    while !driver.has_track() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    if !driver.has_track() {
        panic!("файл не открылся за 10 с: {path}");
    }
    let info = driver.track_info();
    println!(
        "opened: {} ({:.1}s, {} Hz, {} ch, {})",
        info.display_title(),
        info.duration_secs,
        info.sample_rate_hz,
        info.channels,
        info.format.to_uppercase()
    );

    // 4. Пауза и Play — как в логе приложения.
    driver.pause();
    std::thread::sleep(Duration::from_millis(300));
    driver.play();

    for step in 0..12 {
        std::thread::sleep(Duration::from_millis(250));
        let samples = driver.spectrum_samples(2048);
        let peak = samples.iter().fold(0.0f32, |peak, s| peak.max(s.abs()));
        let rms = (samples.iter().map(|s| s * s).sum::<f32>() / samples.len().max(1) as f32).sqrt();
        let (left, right) = driver.vu_channels();
        let (bass, treble) = driver.tone_snapshot();
        println!(
            "{step:>2}: state={:?} pos={:.2}s vol={:.2} tone=({bass:.1},{treble:.1}) \
             vu=({left:.3},{right:.3}) peak={peak:.4} rms={rms:.4}",
            driver.state(),
            driver.position_secs(),
            driver.volume()
        );
        if step == 0 {
            println!("    (уровень звука в колонках должен быть слышен уже сейчас)");
        }
    }

    driver.stop();
}
