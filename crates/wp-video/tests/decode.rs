//! Проверка реального декодирования Media Foundation на файле из корня
//! проекта. Тест интеграционный: он открывает настоящий mp4, ждёт первый
//! кадр и проверяет, что это действительно картинка (а не пустой буфер).

#![cfg(windows)]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use wp_video::VideoPlayer;

fn sample_path() -> PathBuf {
    if let Some(path) = std::env::var_os("WP_VIDEO_SAMPLE") {
        let path = PathBuf::from(path);
        // Явно заданный сэмпл обязан существовать: молчаливый пропуск
        // здесь маскировал бы опечатку в пути под «зелёный» тест.
        assert!(
            path.is_file(),
            "WP_VIDEO_SAMPLE={} не найден",
            path.display()
        );
        return path;
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    [
        root.join("83d56827-28f1-4c0f-913f-6a45a66d850c.MP4"),
        PathBuf::from(r"E:\Media\Klokov Dmitry - Specially exercise for BACK .mp4"),
    ]
    .into_iter()
    .find(|path| path.is_file())
    .unwrap_or_else(|| root.join("sample.mp4"))
}

fn wait_until(timeout: Duration, mut check: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if check() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

#[test]
fn decodes_first_frame_and_seeks() {
    let path = sample_path();
    if !path.is_file() {
        // Файла нет и в корне проекта (CI, чужая машина): проверка
        // пропускается. Учтите: обычный `cargo test` перехватывает вывод
        // успешных тестов, так что это сообщение видно только с
        // `-- --nocapture`; сам тест при этом покажет `ok`.
        eprintln!("skip: sample not found ({})", path.display());
        return;
    }
    let player = VideoPlayer::new();
    player.open(&path);

    assert!(
        wait_until(Duration::from_secs(20), || {
            player.has_video() || player.error().is_some()
        }),
        "video stream did not open"
    );
    if let Some(error) = player.error() {
        panic!("video error: {error}");
    }
    let info = player.info().expect("video info");
    assert!(info.width >= 320 && info.height >= 200, "info: {info:?}");
    // Длительность из MF нужна немому видеотреку: по ней строится тишина-часы.
    assert!(
        player.duration_secs().is_some_and(|seconds| seconds > 1.0),
        "duration: {:?}",
        player.duration_secs()
    );

    player.set_playing(true);
    player.set_clock(1.0);
    let mut frame = None;
    assert!(
        wait_until(Duration::from_secs(20), || {
            frame = player.frame_at(1.0);
            frame.is_some()
        }),
        "no frame"
    );
    let frame = frame.unwrap();
    assert_eq!(frame.width, info.width);
    assert_eq!(frame.height, info.height);
    assert_eq!(
        frame.pixels.len(),
        (info.width * info.height * 4) as usize,
        "frame buffer size"
    );
    assert!(
        frame
            .pixels
            .iter()
            .skip(3)
            .step_by(4)
            .all(|&alpha| alpha == 255),
        "alpha must be forced opaque"
    );
    let distinct = (0..frame.pixels.len() / 4)
        .filter(|index| {
            let offset = index * 4;
            frame.pixels[offset] > 8 || frame.pixels[offset + 1] > 8 || frame.pixels[offset + 2] > 8
        })
        .count();
    assert!(distinct > 1000, "frame looks black: {distinct} px");

    // Перемотка вперёд: очередь очищается, приходит кадр с новым временем.
    let before = frame.seq;
    player.seek(5.0);
    player.set_clock(5.0);
    let mut seeked = None;
    assert!(
        wait_until(Duration::from_secs(20), || {
            seeked = player.frame_at(5.0);
            seeked
                .as_ref()
                .is_some_and(|frame| frame.seq > before && frame.pts_secs >= 4.0)
        }),
        "frame after seek: {:?}",
        seeked.as_ref().map(|frame| (frame.seq, frame.pts_secs))
    );
    let seeked = seeked.unwrap();
    assert!(
        (seeked.pts_secs - 5.0).abs() < 1.5,
        "pts after seek: {}",
        seeked.pts_secs
    );
}
