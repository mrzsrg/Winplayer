//! Медиафайлы и библиотека папок: фильтрация расширений, обход дисков, кеш.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use winit::event_loop::EventLoopProxy;

use crate::{AppEvent, MEDIA_EXTENSIONS};

/// Похоже ли расширение файла на поддерживаемый медиаформат (звук или видео).
pub(crate) fn is_media_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| {
            MEDIA_EXTENSIONS
                .iter()
                .any(|known| known.eq_ignore_ascii_case(extension))
        })
        .unwrap_or(false)
}

/// Рекурсивно собирает медиафайлы из каталога.
///
/// Тип записи берём у `DirEntry`, а не через `Path::is_dir()`: последний
/// разыменовывает symlink/junction, и петля ссылок на Windows увела бы
/// рекурсию в бесконечность. Ссылки при этом пропускаются — как и в
/// фоновом сканере библиотеки.
pub(crate) fn collect_media_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<(PathBuf, std::fs::FileType)> = entries
        .flatten()
        .filter_map(|entry| {
            let file_type = entry.file_type().ok()?;
            Some((entry.path(), file_type))
        })
        .collect();
    paths.sort_by(|left, right| left.0.cmp(&right.0));
    for (path, file_type) in paths {
        if file_type.is_dir() {
            collect_media_files(&path, out);
        } else if (file_type.is_file() || (file_type.is_symlink() && path.is_file()))
            && is_media_path(&path)
        {
            out.push(path);
        }
    }
}

/// Разворачивает пути из диалога/перетаскивания в список медиафайлов.
///
/// Папки обходятся рекурсивно, отдельные файлы проходят только с
/// поддерживаемым расширением. Вынесено из `App::add_paths`, чтобы порядок и
/// фильтрация проверялись тестами без окна и GPU.
pub(crate) fn expand_media_paths(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for path in paths {
        if path.is_dir() {
            collect_media_files(path, &mut files);
        } else if is_media_path(path) {
            files.push(path.clone());
        }
    }
    files
}

/// Папка, непосредственно содержащая аудиофайлы (альбом), и их количество.
#[derive(Clone, Debug)]
pub(crate) struct LibraryFolder {
    pub(crate) path: PathBuf,
    pub(crate) tracks: usize,
}

/// Каталоги, в которых заведомо нет пользовательской музыки. Обход диска
/// целиком занимал бы минуты, поэтому системные и служебные папки пропускаем.
const LIBRARY_SKIP_DIRS: &[&str] = &[
    "Windows",
    "Program Files",
    "Program Files (x86)",
    "ProgramData",
    "$Recycle.Bin",
    "System Volume Information",
    "Recovery",
    "PerfLogs",
    "Windows.old",
    "AppData",
    "node_modules",
    ".git",
    "target",
    "Temp",
];

/// Максимальная глубина обхода. Альбомы обычно лежат не глубже
/// `Диск:\Музыка\Исполнитель\Альбом`, а полный обход больших дисков
/// без ограничения занимает слишком долго.
const LIBRARY_MAX_DEPTH: usize = 8;

/// Стоит ли заходить в подкаталог при поиске музыки.
fn library_should_descend(path: &Path, name: &str) -> bool {
    if name.starts_with('.') || name.starts_with('$') {
        return false;
    }
    if LIBRARY_SKIP_DIRS
        .iter()
        .any(|skip| skip.eq_ignore_ascii_case(name))
    {
        return false;
    }
    // Скрытые и системные каталоги не трогаем: там лежат служебные данные
    // Windows, а не музыка.
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
        const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;
        if let Ok(metadata) = std::fs::symlink_metadata(path) {
            let attributes = metadata.file_attributes();
            if attributes & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) != 0 {
                return false;
            }
        }
    }
    true
}

/// Локальные диски, которые имеет смысл обходить (fixed/removable/RAM).
fn library_drives() -> Vec<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        const DRIVE_REMOVABLE: u32 = 2;
        const DRIVE_FIXED: u32 = 3;
        const DRIVE_RAMDISK: u32 = 6;
        let mask = unsafe { GetLogicalDrives() };
        let mut drives = Vec::new();
        for index in 0..26u32 {
            if mask & (1 << index) == 0 {
                continue;
            }
            let letter = (b'A' + index as u8) as char;
            let root = format!("{letter}:\\");
            let wide: Vec<u16> = root.encode_utf16().chain(std::iter::once(0)).collect();
            let kind = unsafe { GetDriveTypeW(wide.as_ptr()) };
            if matches!(kind, DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_RAMDISK) {
                drives.push(PathBuf::from(root));
            }
        }
        drives
    }
    #[cfg(not(target_os = "windows"))]
    {
        vec![PathBuf::from("/")]
    }
}

/// Фоновый поиск папок, непосредственно содержащих аудиофайлы.
///
/// Обход идёт в ширину-в-глубину по стеку и не блокирует UI: прогресс и
/// итоговый список приходят в цикл событий через `proxy`.
pub(crate) fn scan_library(proxy: EventLoopProxy<AppEvent>) {
    let mut stack: Vec<(PathBuf, usize)> = library_drives()
        .into_iter()
        .map(|drive| (drive, 0))
        .collect();
    let mut found: Vec<LibraryFolder> = Vec::new();
    let mut scanned = 0usize;
    let mut last_report = Instant::now();
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        scanned += 1;
        let mut tracks = 0usize;
        let mut subdirs = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                if depth < LIBRARY_MAX_DEPTH {
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    if library_should_descend(&path, &name) {
                        subdirs.push(path);
                    }
                }
            } else if file_type.is_file() && is_media_path(&path) {
                tracks += 1;
            }
        }
        if tracks > 0 {
            found.push(LibraryFolder {
                path: dir.clone(),
                tracks,
            });
        }
        stack.extend(subdirs.into_iter().map(|sub| (sub, depth + 1)));
        if last_report.elapsed() >= Duration::from_millis(250) {
            last_report = Instant::now();
            let progress = AppEvent::LibraryScanProgress {
                found: found.len(),
                scanned,
            };
            if proxy.send_event(progress).is_err() {
                // Цикл событий закрыт — дальше сканировать незачем.
                return;
            }
        }
    }
    found.sort_by(|a, b| a.path.cmp(&b.path));
    if proxy
        .send_event(AppEvent::LibraryScanDone { folders: found })
        .is_err()
    {
        log::warn!("Failed to send library scan result: event loop is closed");
    }
}

/// Файл кеша библиотеки: `%LOCALAPPDATA%\WINPLAYER\library.txt`.
fn library_cache_path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(base).join("WINPLAYER").join("library.txt"))
}

/// Читает кеш библиотеки: строки вида `количество<TAB>путь`.
pub(crate) fn load_library_cache() -> Vec<LibraryFolder> {
    let Some(path) = library_cache_path() else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let mut folders = Vec::new();
    for line in text.lines() {
        let Some((count, dir)) = line.split_once('\t') else {
            continue;
        };
        let Ok(tracks) = count.trim().parse::<usize>() else {
            continue;
        };
        let dir = dir.trim();
        if dir.is_empty() {
            continue;
        }
        folders.push(LibraryFolder {
            path: PathBuf::from(dir),
            tracks,
        });
    }
    log::info!(
        "Library cache: {} folder(s) from {}",
        folders.len(),
        path.display()
    );
    folders
}

/// Сохраняет кеш библиотеки. Пути Windows не содержат табов и переводов
/// строк, поэтому формат `количество<TAB>путь` однозначен.
pub(crate) fn save_library_cache(folders: &[LibraryFolder]) {
    let Some(path) = library_cache_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut text = String::new();
    for folder in folders {
        text.push_str(&format!("{}\t{}\n", folder.tracks, folder.path.display()));
    }
    match std::fs::write(&path, text) {
        Ok(()) => log::info!("Library cache saved: {} folder(s)", folders.len()),
        Err(error) => log::warn!("Failed to save library cache {}: {error}", path.display()),
    }
}

/// Стандартная папка «Музыка» текущего пользователя.
///
/// Физическое имя каталога — `Music` на любой локали Windows; если папки нет,
/// отдаём профиль пользователя, чтобы диалог всё равно не открывался в
/// случайном месте, запомненном Windows.
pub(crate) fn music_folder() -> Option<PathBuf> {
    let profile = PathBuf::from(std::env::var_os("USERPROFILE")?);
    let music = profile.join("Music");
    Some(if music.is_dir() { music } else { profile })
}

// Перечисление дисков для библиотеки. Типы дисков: 2 — съёмный,
// 3 — фиксированный, 6 — RAM-диск. Сетевые и CD-ROM пропускаем: их обход
// либо очень медленный, либо вообще не имеет смысла без носителя.
#[cfg(target_os = "windows")]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetLogicalDrives() -> u32;
    fn GetDriveTypeW(root_path_name: *const u16) -> u32;
}
