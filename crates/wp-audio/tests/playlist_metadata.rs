//! Метаданные плейлиста не должны быть обязательными.
//!
//! У видео без звуковой дорожки `lofty` не находит аудиотреков и возвращает
//! ошибку, хотя файл нормально играет картинкой. Такой файл обязан попасть в
//! плейлист с именем из имени файла: иначе его отбрасывает ещё до открытия.

use std::path::PathBuf;

use wp_audio::AudioPlaylist;

#[test]
fn file_without_readable_metadata_still_gets_into_playlist() {
    let mut path = std::env::temp_dir();
    path.push(format!(
        "winplayer-playlist-fallback-{}.mp4",
        std::process::id()
    ));
    // Содержимое намеренно не медиа: для lofty это «нет аудиодорожки».
    std::fs::write(&path, b"not a real media file").expect("write temp file");

    let mut playlist = AudioPlaylist::new();
    let index = playlist
        .add(&path)
        .expect("a readable file without audio must still be added");

    let entry = &playlist.entries()[index];
    assert_eq!(entry.path, PathBuf::from(&path));
    assert_eq!(
        entry.title.as_deref(),
        path.file_stem().and_then(|stem| stem.to_str())
    );
    assert_eq!(entry.artist, None);
    // Длительность подставит слой воспроизведения при открытии.
    assert_eq!(entry.duration_secs, 0.0);

    let _ = std::fs::remove_file(&path);
}

#[test]
fn missing_file_is_not_added() {
    let mut path = std::env::temp_dir();
    path.push(format!(
        "winplayer-playlist-missing-{}.mp4",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&path);

    let mut playlist = AudioPlaylist::new();
    assert!(playlist.add(&path).is_err());
    assert!(playlist.is_empty());
}
