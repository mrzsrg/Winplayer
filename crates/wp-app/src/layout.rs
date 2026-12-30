//! Геометрия окон: раскладка, sprite-каталоги, привязка и зоны ресайза.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use winit::dpi::{LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize};

use wp_core::WindowKind;

use crate::{ResizeEdge, WindowState};

const PLAYLIST_SCALE: f64 = 0.7635; // высота плейлиста подогнана под вертикальный дизайн

pub(crate) fn window_layout(kind: WindowKind) -> (LogicalPosition<f64>, LogicalSize<f64>) {
    let [width, height] = kind.base_size();
    match kind {
        WindowKind::Main => (
            LogicalPosition::new(10.0, 10.0),
            LogicalSize::new(width as f64, height as f64),
        ),
        // Плейлист плотно справа от главного окна (10 + 751.75 ≈ 762).
        WindowKind::Playlist => (
            LogicalPosition::new(762.0, 10.0),
            LogicalSize::new(
                width as f64 * PLAYLIST_SCALE,
                height as f64 * PLAYLIST_SCALE,
            ),
        ),
        // Библиотека встаёт справа от плейлиста (762 + 647.5*0.7635 ≈ 1256).
        WindowKind::Library => (
            LogicalPosition::new(1266.0, 10.0),
            LogicalSize::new(
                width as f64 * PLAYLIST_SCALE,
                height as f64 * PLAYLIST_SCALE,
            ),
        ),
        // Появляется поверх главного окна; точная позиция — в enter_kassette_mode.
        WindowKind::Kassette => (
            LogicalPosition::new(10.0, 10.0),
            LogicalSize::new(width as f64, height as f64),
        ),
        // «Нота-202» открывается из мини-режима; точную позицию ставит
        // open_nota_view.
        WindowKind::Nota => (
            LogicalPosition::new(10.0, 10.0),
            LogicalSize::new(width as f64, height as f64),
        ),
        // «Винил» открывается из мини-режима (правый клик по кассете);
        // точную позицию ставит open_vinyl_view.
        WindowKind::Vinyl => (
            LogicalPosition::new(10.0, 10.0),
            LogicalSize::new(width as f64, height as f64),
        ),
        // DJ-вертушка встаёт рядом с основным «винилом»; точную позицию
        // ставит open_vinyl_view.
        WindowKind::VinylDj => (
            LogicalPosition::new(10.0, 10.0),
            LogicalSize::new(width as f64, height as f64),
        ),
    }
}

pub(crate) fn sprite_dir(kind: WindowKind) -> &'static str {
    match kind {
        WindowKind::Main => "assets/sprites/main_window",
        // Библиотека использует кружки, полосу прокрутки и панель плейлиста;
        // свой у неё только фон.
        WindowKind::Playlist | WindowKind::Library => "assets/sprites/playlist",
        WindowKind::Kassette => "assets/sprites/kassettes",
        WindowKind::Nota => "assets/sprites/nota_203",
        WindowKind::Vinyl => "assets/sprites/vinyl_record_player",
        WindowKind::VinylDj => "assets/sprites/vinyl_dj_player",
    }
}

/// Папка спрайтов оверлея полноэкранного видео.
///
/// PSD `video_control.psd` лежит рядом с главным окном, но PNG оверлея
/// складываются отдельно (`tools/export_video_controls.py`): это не часть
/// скина, а всплывающее управление поверх кадра.
pub(crate) fn video_controls_dir() -> &'static str {
    "assets/sprites/video_control"
}

pub(crate) const SNAP_DISTANCE: i32 = 12;

pub(crate) fn snap_candidates(
    rect: [i32; 4],
    target: [i32; 4],
    best_x: &mut i32,
    best_y: &mut i32,
    distance_x: &mut i32,
    distance_y: &mut i32,
) {
    let x_candidates = [
        target[0] - rect[0],
        target[2] - rect[2],
        target[0] - rect[2],
        target[2] - rect[0],
        (target[0] + target[2]) / 2 - (rect[0] + rect[2]) / 2,
    ];
    let y_candidates = [
        target[1] - rect[1],
        target[3] - rect[3],
        target[1] - rect[3],
        target[3] - rect[1],
        (target[1] + target[3]) / 2 - (rect[1] + rect[3]) / 2,
    ];
    for candidate in x_candidates {
        let distance = candidate.abs();
        if distance <= SNAP_DISTANCE && distance < *distance_x {
            *best_x = candidate;
            *distance_x = distance;
        }
    }
    for candidate in y_candidates {
        let distance = candidate.abs();
        if distance <= SNAP_DISTANCE && distance < *distance_y {
            *best_y = candidate;
            *distance_y = distance;
        }
    }
}

/// Возвращает левый верхний угол окна на исходное место.
///
/// При изменении размера растягивается только правый нижний угол: без этой
/// поправки Windows может сдвинуть окно (например, при смене размера на
/// мониторе с масштабированием), и угол «уезжает» из-под курсора.
pub(crate) fn pin_window_origin(state: &WindowState, origin: PhysicalPosition<i32>) {
    let current = state.window.outer_position();
    if current.map(|current| current != origin).unwrap_or(true) {
        state.window.set_outer_position(origin);
    }
}

/// Попадание курсора в зону изменения размера.
/// Угол: max(16 * s * dpi_scale, 14) physical px (§5.1).
/// Нижняя грань доступна обоим окнам со списком (плейлист и библиотека):
/// высота меняется без ширины.
pub(crate) fn resize_zone(
    kind: WindowKind,
    size: PhysicalSize<u32>,
    scale: f64,
    dpi: f64,
    position: PhysicalPosition<f64>,
) -> Option<ResizeEdge> {
    let zone = (16.0 * scale * dpi).max(14.0);
    // Угол считается по кромке корпуса, а не по полотну PNG: у «Ноты» справа
    // прозрачное поле, которое оконный регион вырезает вместе с зоной захвата.
    let design = kind.design_size();
    let corner = resize_corner(kind);
    let corner_x = size.width as f64 * (corner[0] / design[0]) as f64;
    let corner_y = size.height as f64 * (corner[1] / design[1]) as f64;
    let in_corner = position.x >= corner_x - zone && position.y >= corner_y - zone;
    if in_corner {
        return Some(ResizeEdge::Corner);
    }
    if kind.is_list() && position.y >= size.height as f64 - zone {
        return Some(ResizeEdge::Bottom);
    }
    None
}

/// Правый нижний угол «живой» области окна в design-единицах.
///
/// Полотно «Ноты» (2564×2656) шире корпуса: замер по альфа-каналу
/// `nota_background.png` даёт непрозрачную кромку до x ≈ 2445, дальше —
/// прозрачное поле. Регион окна (`SetWindowRgn` по силуэту фона) вырезает это
/// поле, поэтому угол, посчитанный по полотну PSD, оказывался за пределами
/// окна: курсор туда не попадал, и окно нельзя было растянуть.
pub(crate) fn resize_corner(kind: WindowKind) -> [f32; 2] {
    match kind {
        WindowKind::Nota => [2445.0, 2656.0],
        _ => kind.design_size(),
    }
}

/// Корень ресурсов — каталог, внутри которого лежит папка `assets`.
///
/// Путь вычисляется **при запуске**, а не при сборке: плеер должен работать
/// с флешки на чужом компьютере, где каталога с исходниками нет.
///
/// Порядок поиска:
/// 1. рядом с `winplayer.exe` — переносная раскладка (`winplayer.exe` + `assets`);
/// 2. двумя уровнями выше exe — раскладка `cargo build`
///    (`target\release\winplayer.exe` → корень проекта);
/// 3. корень исходников из `CARGO_MANIFEST_DIR` — запуск `cargo run` из
///    произвольного каталога;
/// 4. текущий рабочий каталог — запуск через ярлык из корня проекта.
///
/// Признак «здесь лежат ресурсы» — наличие фонового PNG главного окна: он
/// нужен всегда, и его отсутствие всё равно оборвало бы запуск.
pub(crate) fn asset_root() -> PathBuf {
    const PROBE: &str = "assets/sprites/main_window/main_background.png";
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
    {
        candidates.push(exe_dir.clone());
        if let Some(project) = exe_dir.parent().and_then(Path::parent) {
            candidates.push(project.to_path_buf());
        }
    }
    candidates.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."));
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd);
    }
    for candidate in &candidates {
        if candidate.join(PROBE).is_file() {
            log::info!("assets root: {}", candidate.display());
            return candidate.clone();
        }
    }
    log::error!(
        "assets not found (waited for {}), tried: {:?}",
        PROBE,
        candidates
            .iter()
            .map(|candidate| candidate.display().to_string())
            .collect::<Vec<_>>()
    );
    candidates
        .into_iter()
        .next()
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Папка «Загрузки» текущего пользователя.
///
/// Нужна кнопке сохранения стемов «Ноты»: обработанные вокал и инструментал
/// автоматически копируются туда без диалога. Сначала спрашиваем системную
/// известную папку `FOLDERID_Downloads` (она учитывает перенос «Загрузок» на
/// другой диск и OneDrive), затем откатываемся на `%USERPROFILE%\Downloads`,
/// а в крайнем случае — на `%LOCALAPPDATA%\Winplayer\Downloads`.
pub(crate) fn downloads_dir() -> PathBuf {
    #[cfg(windows)]
    if let Some(dir) = windows_downloads_dir() {
        return dir;
    }
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        return PathBuf::from(profile).join("Downloads");
    }
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("Winplayer")
        .join("Downloads")
}

#[cfg(windows)]
fn windows_downloads_dir() -> Option<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_Downloads, KNOWN_FOLDER_FLAG, SHGetKnownFolderPath};
    // SAFETY: `SHGetKnownFolderPath` выдаёт строку, выделенную COM-аллокатором;
    // читаем её до освобождения через `CoTaskMemFree`.
    unsafe {
        let raw = SHGetKnownFolderPath(&FOLDERID_Downloads, KNOWN_FOLDER_FLAG(0), None).ok()?;
        let path = raw.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(raw.0 as *const core::ffi::c_void));
        path
    }
}

/// Показывает пользователю сообщение в отдельном потоке, не блокируя UI.
pub(crate) fn show_message(title: &str, message: &str) {
    let title = title.to_owned();
    let message = message.to_owned();
    std::thread::spawn(move || {
        rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Warning)
            .set_title(title)
            .set_description(message)
            .set_buttons(rfd::MessageButtons::Ok)
            .show();
    });
}

/// Проверяет, что каталог можно создать и в него действительно можно писать.
fn ensure_writable_dir(dir: &Path) -> bool {
    if fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(format!(".winplayer-write-test-{}", std::process::id()));
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(mut file) => {
            let _ = file.write_all(b"ok");
            drop(file);
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Папка для записей с микрофона.
///
/// Основной путь — `<папка winplayer.exe>\Recordings`. Если прав на запись
/// рядом с программой нет, используется `%LOCALAPPDATA%\Winplayer\Recordings`,
/// а пользователь получает сообщение о смене папки.
pub(crate) fn recordings_dir() -> PathBuf {
    if let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
    {
        let candidate = exe_dir.join("Recordings");
        if ensure_writable_dir(&candidate) {
            log::info!("Recordings directory: {}", candidate.display());
            return candidate;
        }
    }

    let fallback = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Winplayer")
        .join("Recordings");
    let _ = ensure_writable_dir(&fallback);
    let message = format!(
        "Нет прав на запись в папку рядом с winplayer.exe. Записи будут сохраняться в {}",
        fallback.display()
    );
    log::warn!("{message}");
    eprintln!("WINPLAYER: {message}");
    static NOTICE: std::sync::Once = std::sync::Once::new();
    NOTICE.call_once(|| show_message("WINPLAYER — запись", &message));
    fallback
}
