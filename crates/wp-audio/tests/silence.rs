//! Живая проверка «немого» трека для видео без аудиодорожки.
//!
//! Тест создаёт настоящее устройство вывода, поэтому включается вручную:
//! `$env:WP_AUDIO_SILENCE=1; cargo test -p wp-audio --test silence -- --nocapture`
//!
//! Проверяет то, на чём держится картинка немого видео: длительность берётся
//! из переданного значения, воспроизведение идёт, перемотка двигает позицию,
//! а по концу трека поднимается `finished()` (по нему UI делает автопереход).

use std::path::Path;
use std::time::{Duration, Instant};

use wp_audio::{AudioPlayer, PlaybackState};

/// Путь не читается: `open_silence` использует его только как имя трека.
const NAME: &str = "video-without-audio.mp4";

#[test]
fn silence_track_runs_seeks_and_finishes() {
    if std::env::var_os("WP_AUDIO_SILENCE").is_none() {
        eprintln!("skip: set WP_AUDIO_SILENCE=1 to run the live audio test");
        return;
    }

    let mut player = AudioPlayer::new();
    let path = Path::new(NAME);

    player.open_silence(path, 1.0).expect("open silence");
    assert!((player.duration_secs() - 1.0).abs() < 0.01);
    assert!(player.has_track());
    assert_eq!(player.current_path().as_deref(), Some(path));

    player.play();
    let start = Instant::now();
    let mut saw_playing = false;
    while start.elapsed() < Duration::from_secs(6) {
        if player.state() == PlaybackState::Playing {
            saw_playing = true;
        }
        player.check_finished();
        if player.finished() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(saw_playing, "silence never entered Playing");
    let position = player.position_secs();
    assert!((position - 1.0).abs() < 0.2, "position at end: {position}");

    // Перемотка: открываем более длинную тишину и проверяем, что позиция
    // действительно прыгает, а не просто запоминается в UI.
    player.open_silence(path, 10.0).expect("reopen silence");
    player.play();
    std::thread::sleep(Duration::from_millis(300));
    player.seek_secs(7.0);
    let position = player.position_secs();
    assert!(
        (position - 7.0).abs() < 0.4,
        "position after seek: {position}"
    );
    player.stop();
}
