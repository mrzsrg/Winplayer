//! Метки времени задержки звуковых эффектов «Ноты».
//!
//! Позволяют измерить цепочку «нажатие клавиши → команда аудио → первый
//! смиксованный сэмпл» с точностью до микросекунд: обычный лог пишет время
//! с точностью до секунды, а интересующие нас интервалы — единицы миллисекунд.
//!
//! Точка отсчёта (`EPOCH`) фиксируется при первом вызове и живёт до конца
//! процесса; все метки хранятся как микросекунды от неё в атомике.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

static EPOCH_CELL: OnceLock<Instant> = OnceLock::new();

fn epoch() -> &'static Instant {
    EPOCH_CELL.get_or_init(Instant::now)
}

/// Микросекунды от `EPOCH` до последнего нажатия клавиши «Ноты».
/// `NO_PRESS` — метки ещё не было.
const NO_PRESS: u64 = u64::MAX;
static PRESS_US: AtomicU64 = AtomicU64::new(NO_PRESS);

/// Текущее время в микросекундах от `EPOCH`.
fn now_us() -> u64 {
    epoch().elapsed().as_micros() as u64
}

/// Помечает момент нажатия клавиши (вызывается в UI-потоке).
pub fn mark_press() {
    PRESS_US.store(now_us(), Ordering::Relaxed);
}

/// Сколько микросекунд прошло с последнего нажатия; `None` — метки нет.
pub fn since_press_us() -> Option<u64> {
    let press = PRESS_US.load(Ordering::Relaxed);
    if press == NO_PRESS {
        None
    } else {
        Some(now_us().saturating_sub(press))
    }
}

/// Человекочитаемая строка для лога: `+12.345 ms`.
pub fn since_press_ms() -> String {
    match since_press_us() {
        Some(us) => format!("{:.3} ms", us as f64 / 1000.0),
        None => "no-press-mark".to_string(),
    }
}
