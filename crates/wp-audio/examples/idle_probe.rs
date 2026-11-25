//! Живая проверка «просыпания» exclusive-устройства после простоя, без UI.
//!
//! Повторяет последовательность приложения (трек открывается на паузе, звук
//! приходит по кнопке Play) и печатает состояние, позицию и VU, чтобы увидеть,
//! выбирает ли устройство буфер после долгого простоя. Windows усыпляет
//! неиспользуемый эндпоинт (на этой машине — виртуальный SteelSeries Sonar
//! примерно через 8–10 с без потока), и первый `Start` возвращает `S_OK`, но
//! выборку не запускает: позиция идёт по часам, а музыки нет. Рендер-поток
//! ловит это по заполненному буферу и перезапускает клиент — в логе появляется
//! `device stopped consuming the buffer … stream restarted`, после чего VU
//! становится ненулевым.
//!
//! Запуск: `cargo run -p wp-audio --example idle_probe -- <трек> [delay_ms]`
//!
//! `delay_ms` — сколько ждать перед Play (по умолчанию 3000). При
//! `WINPLAYER_EXCLUSIVE=1` стоит прогнать 6000 (устройство ещё не спит, звук
//! сразу) и 15000 (должен сработать перезапуск и появиться звук).

use std::path::Path;
use std::time::{Duration, Instant};

use wp_audio::AudioPlayer;

/// Минимальный логгер в stderr (как в `seek_probe`).
struct StderrLogger;

static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

impl log::Log for StderrLogger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= log::Level::Info
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            let elapsed = START.get_or_init(Instant::now).elapsed().as_secs_f64();
            eprintln!(
                "[+{elapsed:6.2}s {:>5}] {}: {}",
                record.level(),
                record.target(),
                record.args()
            );
        }
    }

    fn flush(&self) {}
}

static LOGGER: StderrLogger = StderrLogger;

fn main() {
    START.get_or_init(Instant::now);
    let _ = log::set_logger(&LOGGER).map(|()| log::set_max_level(log::LevelFilter::Info));

    let mut args = std::env::args().skip(1);
    let track = args.next().expect("usage: idle_probe <track> [delay_ms]");
    let delay: u64 = args
        .next()
        .and_then(|value| value.parse().ok())
        .unwrap_or(3000);

    let player = AudioPlayer::new().expect("player");
    let info = player.open(Path::new(&track)).expect("open");
    println!(
        "opened: {} ({:.1}s)",
        info.display_title(),
        info.duration_secs
    );

    std::thread::sleep(Duration::from_millis(delay));
    println!("play after {delay} ms idle");
    player.play();

    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(6) {
        std::thread::sleep(Duration::from_millis(500));
        let (left, right) = player.vu_channels();
        println!(
            "{:5.2}s state={:?} pos={:5.2}s vu=({left:.3},{right:.3})",
            start.elapsed().as_secs_f64(),
            player.state(),
            player.position_secs()
        );
    }
    player.pause();
}
