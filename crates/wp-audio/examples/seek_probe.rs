//! Живая проверка звука после перемотки «Ноты» без UI.
//!
//! Повторяет ровно ту последовательность, которую делает приложение при
//! удержании PREV/NEXT в окне «НОТА»: пауза трека, зацикленный `rewind.mp3`
//! в микшере эффектов, поток `seek_secs` на кадровой частоте, затем снятие
//! эффекта и возврат в Play. После каждого шага печатаются состояние,
//! позиция, VU и пик спектра — так видно, на каком именно шаге сигнал
//! пропадает: в DSP (VU и спектр нулевые) или уже на выходе устройства.
//!
//! Запуск:
//! `cargo run -p wp-audio --example seek_probe -- <трек> <rewind.mp3> [флаги]`
//!
//! Флаги для поиска причины (можно комбинировать):
//! * `--no-pause`  — не ставить трек на паузу (перемотка «на ходу»);
//! * `--no-effect` — не включать зацикленный эффект мотора;
//! * `--no-seek`   — не двигать позицию (только пауза, эффект, возврат в Play);
//! * `--speed=N`   — скорость перемотки, по умолчанию 16 (как в плеере);
//! * `--hold-ms=N` — сколько держать перемотку, по умолчанию 800. Окно длиннее
//!   секунды нужно, чтобы exclusive-рендер успел отчитаться пиком сигнала
//!   (`LEVEL_LOG_INTERVAL`): по нулевому пику видно, дошёл ли мотор до вывода.

use std::path::Path;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use wp_audio::AudioPlayer;

/// Минимальный логгер в stderr: у example нет своего, а без него `info!`/`warn!`
/// аудиодвижка («render started», «idle (paused)», «Track ended») не видны.
///
/// В каждой строке — время от запуска пробника: по нему видно, идёт рендер в
/// реальном времени или поток крутится вхолостую (кадры «рендерятся» быстрее,
/// чем устройство успевает их выбрать).
struct StderrLogger;

/// Момент запуска: отметка времени для строк лога.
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

fn report(player: &AudioPlayer, label: &str) {
    let samples = player.spectrum_samples(2048);
    let peak = samples.iter().fold(0.0f32, |peak, s| peak.max(s.abs()));
    let rms = (samples.iter().map(|s| s * s).sum::<f32>() / samples.len().max(1) as f32).sqrt();
    let (left, right) = player.vu_channels();
    println!(
        "{label:<18} state={:?} pos={:5.2}s vu=({left:.3},{right:.3}) peak={peak:.4} rms={rms:.4}",
        player.state(),
        player.position_secs()
    );
}

fn main() {
    START.get_or_init(Instant::now);
    let _ = log::set_logger(&LOGGER).map(|()| log::set_max_level(log::LevelFilter::Info));

    let mut args = std::env::args().skip(1);
    let track = args
        .next()
        .expect("usage: seek_probe <track> <rewind.mp3> [--no-pause] [--no-effect] [--no-seek] [--speed=N] [--hold-ms=N]");
    let effect: Option<PathBuf> = args.next().map(PathBuf::from);
    let flags: Vec<String> = args.collect();
    let pause = !flags.iter().any(|flag| flag == "--no-pause");
    let effect_on = !flags.iter().any(|flag| flag == "--no-effect") && effect.is_some();
    let seek_on = !flags.iter().any(|flag| flag == "--no-seek");
    let speed = flags
        .iter()
        .find_map(|flag| flag.strip_prefix("--speed="))
        .and_then(|value| value.parse::<f64>().ok())
        .unwrap_or(16.0);
    let hold = flags
        .iter()
        .find_map(|flag| flag.strip_prefix("--hold-ms="))
        .and_then(|value| value.parse::<u64>().ok())
        .map(Duration::from_millis)
        .unwrap_or(Duration::from_millis(800));

    println!("setup: pause={pause} effect={effect_on} seek={seek_on} speed={speed}x hold={hold:?}");

    let player = AudioPlayer::new().expect("audio player");
    let info = player.open(Path::new(&track)).expect("open");
    println!(
        "opened: {} ({:.1}s, {} Hz, {} ch, {})",
        info.display_title(),
        info.duration_secs,
        info.sample_rate_hz,
        info.channels,
        info.format.to_uppercase()
    );

    player.play();
    for step in 0..10 {
        std::thread::sleep(Duration::from_millis(150));
        report(&player, &format!("A{step}: playing"));
    }
    report(&player, "A: playing");

    // Уходим вперёд, чтобы у перемотки назад был запас по времени.
    player.seek_secs(15.0);
    std::thread::sleep(Duration::from_millis(400));
    for step in 0..4 {
        std::thread::sleep(Duration::from_millis(150));
        report(&player, &format!("A2{step}: after seek"));
    }

    // ── begin_nota_rewind ────────────────────────────────────────────────
    if pause {
        player.pause();
    }
    player.clear_looped_effects();
    if effect_on {
        player.play_effect(effect.as_deref().unwrap(), true);
    }
    report(&player, "B: rewind start");

    let mut position = player.position_secs();
    let start = Instant::now();
    let mut last = start;
    let mut next_report = Duration::ZERO;
    while start.elapsed() < hold {
        let now = Instant::now();
        let dt = (now - last).as_secs_f64();
        last = now;
        position = (position - speed * dt).clamp(0.0, info.duration_secs);
        if seek_on {
            player.seek_secs(position);
        }
        if start.elapsed() >= next_report {
            next_report = start.elapsed() + Duration::from_millis(200);
            report(&player, "  rewind");
        }
        std::thread::sleep(Duration::from_millis(16));
    }

    // ── cancel_nota_rewind(pause = true) ─────────────────────────────────
    player.clear_looped_effects();
    if pause {
        player.pause();
    }
    std::thread::sleep(Duration::from_millis(300));
    report(&player, "C: rewind end");

    // ── пользователь снова нажимает Play ─────────────────────────────────
    player.play();
    for step in 0..8 {
        std::thread::sleep(Duration::from_millis(250));
        report(&player, &format!("D{step}: resumed"));
    }

    player.stop();
}
