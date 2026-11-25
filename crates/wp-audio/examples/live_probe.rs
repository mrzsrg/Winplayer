//! Живая проверка звукового тракта без UI.
//!
//! Открывает файл, включает Play и печатает позицию, VU и энергию спектра —
//! так видно, где пропадает звук: в DSP (VU/спектр нулевые) или уже на выходе
//! устройства (DSP считает сигнал, а слышно тишину).
//!
//! Запуск: `cargo run -p wp-audio --example live_probe -- <аудиофайл>`

use std::path::Path;
use std::time::Duration;

use wp_audio::AudioPlayer;

fn main() {
    let path = std::env::args()
        .nth(1)
        .expect("usage: live_probe <audio file>");
    let player = AudioPlayer::new().expect("audio player");
    let info = player.open(Path::new(&path)).expect("open");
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
        std::thread::sleep(Duration::from_millis(200));
        let samples = player.spectrum_samples(2048);
        let peak = samples.iter().fold(0.0f32, |peak, s| peak.max(s.abs()));
        let rms = (samples.iter().map(|s| s * s).sum::<f32>() / samples.len().max(1) as f32).sqrt();
        let (left, right) = player.vu_channels();
        println!(
            "{step:>2}: state={:?} pos={:.2}s vu=({left:.3},{right:.3}) peak={peak:.4} rms={rms:.4}",
            player.state(),
            player.position_secs()
        );
    }
    player.stop();
}
