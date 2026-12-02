use super::*;
use crate::library::collect_media_files;

/// Зона захвата правого нижнего угла в физических пикселях окна.
fn zone(kind: WindowKind, size: PhysicalSize<u32>) -> Option<ResizeEdge> {
    resize_zone(kind, size, 1.0, 1.0, PhysicalPosition::new(0.0, 0.0))
}

/// Точка внутри окна по долям ширины и высоты.
fn at(kind: WindowKind, size: PhysicalSize<u32>, fx: f64, fy: f64) -> Option<ResizeEdge> {
    resize_zone(
        kind,
        size,
        1.0,
        1.0,
        PhysicalPosition::new(size.width as f64 * fx, size.height as f64 * fy),
    )
}

#[test]
fn nota_resize_corner_sits_on_the_body_edge() {
    // Окно «Ноты» при масштабе 1 — это полотно 2564×2705, сжатое в 513×541.
    let size = PhysicalSize::new(513, 541);
    // 2445/2564 ≈ 0.954 — кромка корпуса: последние непрозрачные пиксели
    // полотна. Раньше угол считался по 1.0 и попадал в прозрачное поле,
    // которое вырезает оконный регион.
    assert_eq!(
        at(WindowKind::Nota, size, 0.955, 1.0),
        Some(ResizeEdge::Corner)
    );
    assert_eq!(
        at(WindowKind::Nota, size, 0.95, 0.99),
        Some(ResizeEdge::Corner)
    );
    // Середина нижней кромки — не угол: у «Ноты» тянется только угол.
    assert_eq!(at(WindowKind::Nota, size, 0.5, 1.0), None);
}

#[test]
fn list_windows_keep_the_bottom_edge_and_corner() {
    // Плейлист: 647.5×745.25 design-единиц при масштабе 1.
    let size = PhysicalSize::new(648, 745);
    assert_eq!(
        at(WindowKind::Playlist, size, 1.0, 1.0),
        Some(ResizeEdge::Corner)
    );
    assert_eq!(
        at(WindowKind::Playlist, size, 0.5, 1.0),
        Some(ResizeEdge::Bottom)
    );
    assert_eq!(
        at(WindowKind::Library, size, 0.99, 0.99),
        Some(ResizeEdge::Corner)
    );
    // Главное окно нижнюю грань не тянет — только угол.
    assert_eq!(at(WindowKind::Main, size, 0.5, 1.0), None);
    // Верхний левый угол не тянется ни у кого.
    assert_eq!(zone(WindowKind::Playlist, size), None);
}

/// Временный каталог, который удаляется вместе с тестом.
struct TempTree(PathBuf);

impl TempTree {
    fn new(label: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let unique = format!(
            "winplayer-test-{}-{}-{label}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(unique);
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp tree");
        Self(path)
    }

    fn write(&self, relative: &str) -> PathBuf {
        let path = self.0.join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create temp parent");
        }
        std::fs::write(&path, b"test").expect("write temp file");
        path
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn names(paths: &[PathBuf]) -> Vec<String> {
    paths
        .iter()
        .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
        .collect()
}

#[test]
fn media_path_check_is_case_insensitive_and_rejects_unknown() {
    assert!(is_media_path(Path::new("Track.MP3")));
    assert!(is_media_path(Path::new("movie.MoV")));
    assert!(is_media_path(Path::new("album.flac")));
    assert!(!is_media_path(Path::new("cover.png")));
    assert!(!is_media_path(Path::new("notes.txt")));
    assert!(!is_media_path(Path::new("without-extension")));
    // DRM-защищённый и не поддерживаемый кодеками ape/wv не должны
    // возвращаться в плейлист.
    assert!(!is_media_path(Path::new("protected.m4p")));
    assert!(!is_media_path(Path::new("lossless.ape")));
    assert!(!is_media_path(Path::new("wavepack.wv")));
}

#[test]
fn collect_media_files_walks_subdirs_sorted_and_skips_other_files() {
    let tree = TempTree::new("collect");
    tree.write("b/two.flac");
    tree.write("a/one.mp3");
    tree.write("sub/deep.mp4");
    tree.write("cover.png");
    tree.write("readme.txt");

    let mut found = Vec::new();
    collect_media_files(&tree.0, &mut found);

    assert_eq!(
        names(&found),
        vec!["one.mp3", "two.flac", "deep.mp4"],
        "recursive walk must be deterministic"
    );
}

#[test]
fn expand_media_paths_accepts_files_and_folders_but_filters_files() {
    let tree = TempTree::new("expand");
    let direct = tree.write("direct.m4a");
    let nested = tree.write("folder/nested.wav");
    let ignored = tree.write("folder/art.png");

    let expanded = expand_media_paths(&[direct.clone(), tree.0.join("folder")]);
    assert_eq!(names(&expanded), vec!["direct.m4a", "nested.wav"]);

    let ignored_only = expand_media_paths(&[ignored]);
    assert!(ignored_only.is_empty());
    assert!(nested.is_file());
}
