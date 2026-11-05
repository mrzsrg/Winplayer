#![windows_subsystem = "windows"] // никакого консольного окна терминала при запуске

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{CursorIcon, Window, WindowId};

use wp_audio::{AudioDriver, AudioPlaylist, PlaybackState as AudioPlaybackState, RepeatMode};
use wp_core::{PL_VISIBLE_ROWS, WindowKind};
use wp_ui::{ButtonAction, GpuContext, PlaylistRow, RenderError, Renderer};

/// Округление углов окон через DWM (Windows 11).
/// attribute: DWMWA_WINDOW_CORNER_PREFERENCE = 33, значение: DWMWCP_ROUND = 2.
#[cfg(target_os = "windows")]
const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;

#[cfg(target_os = "windows")]
const DWMWCP_ROUND: u32 = 2;

#[cfg(target_os = "windows")]
#[link(name = "dwmapi")]
unsafe extern "system" {
    fn DwmSetWindowAttribute(
        hwnd: isize,
        dw_attribute: u32,
        pv_attribute: *const u32,
        cb_attribute: u32,
    ) -> i32;
}

/// Делает углы окна скругленными средствами DWM. На системах старше Win 11
/// атрибут неизвестен и вызов безопасно игнорируется.
fn apply_rounded_corners(window: &Window) {
    #[cfg(target_os = "windows")]
    {
        let Ok(handle) = window.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(win32) = handle.as_raw() else {
            return;
        };
        let hwnd: isize = win32.hwnd.get();
        let preference: u32 = DWMWCP_ROUND;
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &preference as *const u32,
                std::mem::size_of::<u32>() as u32,
            );
        }
    }
}

const TICKER_INTERVAL: Duration = Duration::from_millis(400);
const SPECTRUM_INTERVAL: Duration = Duration::from_millis(30);
const CLOCK_INTERVAL: Duration = Duration::from_millis(250);
const DROP_DELAY: Duration = Duration::from_millis(120);
const SEEK_THROTTLE: Duration = Duration::from_millis(100);

/// Шаг громкости: одна цифра индикатора «VOL LVL» (0..10).
const VOLUME_STEP: f32 = 0.1;
/// Шаг баланса: одна из девяти рисок шкалы (4 шага в каждую сторону от центра).
const BALANCE_STEP: f32 = 0.125;
/// Шаг изменения bass/treble в дБ.
const TONE_STEP_DB: f32 = 2.0;
/// Задержка перед автоповтором удержания кнопки-регулятора.
const HOLD_DELAY: Duration = Duration::from_millis(320);
/// Период автоповтора: удержание VOL/BALANCE/BASS/TREBLE «крутит» ручку.
const HOLD_REPEAT: Duration = Duration::from_millis(60);

/// События из фоновых потоков (диалоги выбора файлов).
#[derive(Debug)]
enum AppEvent {
    /// Пользователь выбрал файлы; `autoplay_first` — сразу запустить первый.
    FilesChosen {
        paths: Vec<PathBuf>,
        autoplay_first: bool,
    },
    /// Диалог закрыт без выбора.
    DialogClosed,
}

const AUDIO_EXTENSIONS: &[&str] = &[
    "mp3", "flac", "wav", "ogg", "oga", "opus", "m4a", "m4b", "aac", "wma", "aiff", "aif", "alac",
    "mp4", "mka", "ape", "wv",
];

/// Похоже ли расширение файла на поддерживаемый аудиоформат.
fn is_audio_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| {
            AUDIO_EXTENSIONS
                .iter()
                .any(|known| known.eq_ignore_ascii_case(extension))
        })
        .unwrap_or(false)
}

/// Рекурсивно собирает аудиофайлы из каталога.
fn collect_audio_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            collect_audio_files(&path, out);
        } else if is_audio_path(&path) {
            out.push(path);
        }
    }
}

// §5.1: масштаб окна s в диапазоне 0.5..3.0; зона захвата нижнего правого
// угла ("болтика") — max(16 * s * dpi_scale, 14) physical px.
const SCALE_MIN: f64 = 0.5;
const SCALE_MAX: f64 = 3.0;

#[cfg(target_os = "windows")]
#[repr(C)]
struct Win32Point {
    x: i32,
    y: i32,
}

#[cfg(target_os = "windows")]
#[link(name = "user32")]
unsafe extern "system" {
    fn GetCursorPos(point: *mut Win32Point) -> i32;
}

fn global_cursor_position() -> Option<PhysicalPosition<i32>> {
    #[cfg(target_os = "windows")]
    {
        let mut point = Win32Point { x: 0, y: 0 };
        if unsafe { GetCursorPos(&mut point) } != 0 {
            return Some(PhysicalPosition::new(point.x, point.y));
        }
    }
    None
}

struct App {
    states: Vec<WindowState>,
    next_ticker: Instant,
    next_spectrum: Instant,
    next_clock: Instant,
    modifiers: ModifiersState,
    audio: AudioDriver,
    playlist: AudioPlaylist,
    pending_drops: Vec<PathBuf>,
    drop_deadline: Option<Instant>,
    /// Пути из командной строки, добавляются после создания окон.
    startup_paths: Vec<PathBuf>,
    last_seek: Instant,
    last_logged_path: Option<PathBuf>,
    /// Какие окна были видимы до перехода в режим кассеты.
    kassette_hidden: Vec<WindowKind>,
    /// Защита от быстрых повторных кликов в режиме кассеты.
    last_track_change: Instant,
    /// Кнопка-регулятор, которую пользователь держит нажатой (автоповтор).
    hold: Option<HoldRepeat>,
    /// Открыт ли сейчас диалог выбора файлов (второй не запускаем).
    dialog_open: bool,
    /// Прокси event loop: диалоги работают в фоновом потоке и возвращают
    /// результат событием, не блокируя отрисовку и закрытие окон.
    proxy: EventLoopProxy<AppEvent>,
    /// Общий GPU-контекст (Instance, Adapter, Device, Queue) на все окна.
    gpu: GpuContext,
}

/// Состояние удержания кнопки-регулятора.
#[derive(Clone, Copy, Debug)]
struct HoldRepeat {
    action: ButtonAction,
    window: WindowId,
    /// Момент следующего срабатывания автоповтора.
    next: Instant,
    /// Был ли уже хотя бы один автоповтор (тогда клик при отпускании не считается).
    repeated: bool,
}

impl HoldRepeat {
    /// Повторяются только ступенчатые регуляторы (громкость/баланс/тембр).
    fn is_repeatable(action: ButtonAction) -> bool {
        matches!(
            action,
            ButtonAction::VolumeUp
                | ButtonAction::VolumeDown
                | ButtonAction::BalanceLeft
                | ButtonAction::BalanceRight
                | ButtonAction::BassUp
                | ButtonAction::BassDown
                | ButtonAction::TrebleUp
                | ButtonAction::TrebleDown
        )
    }
}

struct WindowState {
    kind: WindowKind,
    window: Arc<Window>,
    renderer: Renderer,
    cursor: PhysicalPosition<f64>,
    scale: f64,
    /// Логический размер окна (у кассеты зависит от выбранного скина).
    base_size: [f32; 2],
    drag: Option<WindowDrag>,
    resize: Option<WindowResize>,
    /// Зона изменения размера под курсором (угол или нижняя грань).
    resize_hover: Option<ResizeEdge>,
}

#[derive(Clone)]
struct WindowDrag {
    last_cursor: PhysicalPosition<i32>,
    attached: Vec<WindowKind>,
    moved: bool,
}

/// За какую грань тянется окно.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResizeEdge {
    /// Правый нижний угол: пропорциональное масштабирование (соотношение сторон).
    Corner,
    /// Нижняя грань: меняется только высота, ширина остаётся прежней.
    Bottom,
}

#[derive(Clone)]
struct WindowResize {
    edge: ResizeEdge,
    start_cursor: PhysicalPosition<i32>,
    start_outer: PhysicalPosition<i32>,
    start_size: PhysicalSize<u32>,
    attached: Vec<(WindowKind, PhysicalPosition<i32>)>,
}

impl App {
    fn new(startup_paths: Vec<PathBuf>, gpu: GpuContext, proxy: EventLoopProxy<AppEvent>) -> Self {
        let now = Instant::now();
        Self {
            states: Vec::new(),
            next_ticker: now + TICKER_INTERVAL,
            next_spectrum: now + SPECTRUM_INTERVAL,
            next_clock: now + CLOCK_INTERVAL,
            modifiers: ModifiersState::default(),
            audio: AudioDriver::new().expect("audio driver init"),
            playlist: AudioPlaylist::new(),
            pending_drops: Vec::new(),
            drop_deadline: None,
            startup_paths,
            last_seek: Instant::now(),
            last_logged_path: None,
            kassette_hidden: Vec::new(),
            last_track_change: Instant::now(),
            hold: None,
            dialog_open: false,
            proxy,
            gpu,
        }
    }

    fn state_mut(&mut self, window_id: WindowId) -> Option<&mut WindowState> {
        self.states
            .iter_mut()
            .find(|state| state.window.id() == window_id)
    }

    fn state_index(&self, window_id: WindowId) -> Option<usize> {
        self.states
            .iter()
            .position(|state| state.window.id() == window_id)
    }

    fn main_mut(&mut self) -> Option<&mut WindowState> {
        self.states
            .iter_mut()
            .find(|state| state.kind == WindowKind::Main)
    }

    fn handle_button_action(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        action: ButtonAction,
    ) {
        match action {
            ButtonAction::Close => {
                let main = self
                    .states
                    .iter()
                    .any(|state| state.window.id() == window_id && state.kind == WindowKind::Main);
                if main {
                    event_loop.exit();
                } else if let Some(state) = self.state_mut(window_id) {
                    state.window.set_visible(false);
                }
            }
            ButtonAction::TogglePlaylist => self.toggle_window(event_loop, WindowKind::Playlist),
            ButtonAction::ToggleKassette => self.toggle_kassette_mode(event_loop),
            ButtonAction::ToggleShuffle => {
                self.toggle_shuffle();
                if let Some(state) = self.state_mut(window_id) {
                    state.window.request_redraw();
                }
            }
            ButtonAction::Play => self.play_current(),
            ButtonAction::Pause => self.toggle_pause(),
            ButtonAction::TogglePlayPause => self.toggle_pause(),
            ButtonAction::Stop => self.stop_playback(),
            ButtonAction::StopEject => {
                if self.audio.state() == AudioPlaybackState::Stopped {
                    self.eject_file();
                } else {
                    self.stop_playback();
                }
            }
            ButtonAction::Previous => self.previous_track(),
            ButtonAction::Next => self.next_track(),
            ButtonAction::Eject => self.eject_file(),
            ButtonAction::VolumeUp
            | ButtonAction::VolumeDown
            | ButtonAction::BalanceLeft
            | ButtonAction::BalanceRight
            | ButtonAction::BassUp
            | ButtonAction::BassDown
            | ButtonAction::TrebleUp
            | ButtonAction::TrebleDown => {
                self.step_control(window_id, action);
            }
            ButtonAction::PlAdd => self.add_files(),
            ButtonAction::PlRemove => self.remove_selected(),
            ButtonAction::PlSelect => self.select_all(),
            ButtonAction::PlMisc => {
                self.playlist.sort_by_title();
                self.sync_playlist_ui();
                log::info!("Playlist: sorted by title");
            }
            ButtonAction::PlListOptions => {
                log::info!("Playlist: list options menu is not implemented yet");
            }
        }
        for state in &self.states {
            state.window.request_redraw();
        }
    }

    /// Один шаг ступенчатого регулятора (громкость, баланс, bass, treble)
    /// и сразу же отправка значения в аудиодвижок.
    ///
    /// Используется и одиночным кликом, и автоповтором удержания кнопки,
    /// поэтому шаг везде одинаковый: громкость — 0.1 (одна цифра «VOL LVL»),
    /// баланс — 1/8 (одна риска шкалы), тембр — 2 дБ.
    fn step_control(&mut self, window_id: WindowId, action: ButtonAction) {
        let Some(state) = self.state_mut(window_id) else {
            return;
        };
        match action {
            ButtonAction::VolumeUp => state.renderer.nudge_volume(VOLUME_STEP),
            ButtonAction::VolumeDown => state.renderer.nudge_volume(-VOLUME_STEP),
            ButtonAction::BalanceLeft => state.renderer.nudge_balance(-BALANCE_STEP),
            ButtonAction::BalanceRight => state.renderer.nudge_balance(BALANCE_STEP),
            ButtonAction::BassUp => state.renderer.nudge_bass(TONE_STEP_DB),
            ButtonAction::BassDown => state.renderer.nudge_bass(-TONE_STEP_DB),
            ButtonAction::TrebleUp => state.renderer.nudge_treble(TONE_STEP_DB),
            ButtonAction::TrebleDown => state.renderer.nudge_treble(-TONE_STEP_DB),
            _ => return,
        }
        self.sync_ui_to_audio(window_id, false);
    }

    /// Применяет изменения UI к аудиодвижку (громкость, баланс, seek, тембр).
    fn sync_ui_to_audio(&mut self, window_id: WindowId, force_seek: bool) {
        let can_seek = force_seek || self.last_seek.elapsed() >= SEEK_THROTTLE;
        let (kind, volume, balance, seek, bass, treble) = {
            let Some(state) = self.state_mut(window_id) else {
                return;
            };
            let kind = state.kind;
            let volume = state.renderer.volume() as f64;
            let balance = (state.renderer.balance() as f64 - 0.5) * 2.0;
            let seek = if can_seek {
                state.renderer.take_seek()
            } else {
                None
            };
            let bass = state.renderer.bass_db() as f64;
            let treble = state.renderer.treble_db() as f64;
            (kind, volume, balance, seek, bass, treble)
        };
        match kind {
            WindowKind::Main => {
                self.audio.set_volume(volume);
                self.audio.set_balance(balance);
                self.audio.set_tone(bass as f32, treble as f32);
                if let Some(seek) = seek {
                    let duration = self.audio.duration_secs();
                    self.audio.seek_secs(seek as f64 * duration);
                    self.last_seek = Instant::now();
                }
            }
            WindowKind::Playlist => {}
            WindowKind::Kassette => {}
        }
    }

    /// Синхронизирует тембр из аудиодвижка обратно в UI.
    fn sync_audio_to_ui(&mut self) {
        let (bass, treble) = self.audio.tone_snapshot();
        for state in &mut self.states {
            if state.kind == WindowKind::Main {
                state.renderer.set_tone_from_audio(bass as f64, treble as f64);
            }
        }

        // Асинхронный open() означает, что track_info ещё недоступен сразу.
        // Логируем метаданные, когда путь сменится, и синхронизируем UI
        // (тикер/название/позиция) — sync_track_ui проверяет изменение пути
        // и не перестраивает лишний раз, поэтому безопасно вызвать каждые 250 мс.
        if self.audio.has_track() {
            let new_path = self.audio.current_path();
            if new_path != self.last_logged_path {
                self.last_logged_path = new_path.clone();
                if let Some(path) = &new_path {
                    let info = self.audio.track_info();
                    log::info!(
                        "Opened: {} ({} kbps, {} Hz, {} ch, {})",
                        path.display(),
                        info.bitrate_kbps,
                        info.sample_rate_hz,
                        info.channels,
                        info.format.to_uppercase(),
                    );
                }
                // Путь сменился — обновляем бегущую строку и метаданные
                // (track_info становится доступным после асинхронного open()).
                self.sync_track_ui();
            }
        }
    }

    fn current_index(&self) -> Option<usize> {
        self.playlist
            .current_index()
            .or_else(|| (!self.playlist.is_empty()).then_some(0))
    }

    /// Открывает трек по индексу плейлиста.
    fn open_entry(&mut self, index: usize, autoplay: bool) {
        let Some(entry) = self.playlist.entries().get(index).cloned() else {
            log::warn!("open_entry: index {index} out of bounds");
            return;
        };
        log::info!("open_entry: index={index} path={}", entry.path.display());
        self.playlist.select(index);
        // Отправляем асинхронную команду на аудиопоток.
        self.audio.open(&entry.path);
        self.last_logged_path = None; // Сбрасываем, чтобы залогировать при смене трека.
        if autoplay {
            self.audio.play();
            log::info!("Playback started for {}", entry.display_title());
        }
        self.sync_playlist_ui();
        self.sync_track_ui();
        self.set_playback_ui();
    }

    fn play_current(&mut self) {
        let Some(index) = self.current_index() else {
            return;
        };
        let path = self.playlist.entries()[index].path.clone();
        if self.audio.has_track() && self.audio.current_path().as_deref() == Some(path.as_path()) {
            self.audio.play();
            self.set_playback_ui();
        } else {
            self.open_entry(index, true);
        }
    }

    fn toggle_pause(&mut self) {
        match self.audio.state() {
            AudioPlaybackState::Playing => self.audio.pause(),
            AudioPlaybackState::Paused | AudioPlaybackState::Stopped => self.play_current(),
        }
        self.set_playback_ui();
    }

    fn stop_playback(&mut self) {
        self.audio.stop();
        let duration = self.audio.duration_secs();
        self.set_playback_ui();
        if let Some(main) = self.main_mut() {
            main.renderer.set_seek_from_audio(0.0, duration);
        }
    }

    /// Минимальный интервал между переключениями треков (защита от спама кликами в кассетном режиме).
    const TRACK_CHANGE_MIN_INTERVAL_MS: u64 = 150;

    fn next_track(&mut self) {
        if self.playlist.is_empty() {
            return;
        }
        // Защита от быстрых повторных кликов в режиме кассеты.
        if self.last_track_change.elapsed().as_millis() < Self::TRACK_CHANGE_MIN_INTERVAL_MS as u128
        {
            return;
        }
        self.last_track_change = Instant::now();
        let advanced = self.playlist.next_manual().is_some();
        if advanced {
            let index = self.playlist.current_index().unwrap_or(0);
            self.open_entry(index, true);
        } else {
            self.stop_playback();
        }
    }

    fn previous_track(&mut self) {
        // Защита от быстрых повторных кликов в режиме кассеты.
        if self.last_track_change.elapsed().as_millis() < Self::TRACK_CHANGE_MIN_INTERVAL_MS as u128
        {
            return;
        }
        self.last_track_change = Instant::now();
        // Как в референсном плеере: если трек играет дольше 3 секунд — начинаем его заново.
        if self.audio.has_track() && self.audio.position_secs() > 3.0 {
            self.audio.restart();
            self.set_playback_ui();
            return;
        }
        let moved = self.playlist.prev_manual().is_some();
        if moved {
            let index = self.playlist.current_index().unwrap_or(0);
            self.open_entry(index, true);
        } else {
            self.audio.restart();
            self.set_playback_ui();
        }
    }

    fn eject_file(&mut self) {
        // Как и в REFERENCE: в окне «Открытие» можно выделить несколько треков
        // (Ctrl/Shift) — они добавляются в плейлист, первый запускается.
        self.pick_files_async(true);
    }

    fn add_files(&mut self) {
        self.pick_files_async(false);
    }

    /// Открывает системный диалог выбора файлов в фоновом потоке.
    ///
    /// Раньше диалог вызывался синхронно на потоке event loop: пока он был
    /// открыт, окно не перерисовывалось и не закрывалось (плеер «зависал»).
    /// Теперь результат приходит событием [`AppEvent`], а цикл событий
    /// продолжает работать.
    fn pick_files_async(&mut self, autoplay_first: bool) {
        if self.dialog_open {
            log::info!("File dialog is already open, ignoring request");
            return;
        }
        self.dialog_open = true;
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let picked = rfd::FileDialog::new()
                .add_filter(
                    "Audio files",
                    &[
                        "mp3", "flac", "wav", "ogg", "oga", "opus", "m4a", "m4b", "mp4", "aac",
                    ],
                )
                .pick_files();
            let event = match picked {
                Some(paths) => AppEvent::FilesChosen {
                    paths,
                    autoplay_first,
                },
                None => AppEvent::DialogClosed,
            };
            if proxy.send_event(event).is_err() {
                log::warn!("Failed to send file dialog result: event loop is closed");
            }
        });
    }

    fn add_paths(&mut self, paths: &[PathBuf], autoplay_first: bool) {
        let mut files: Vec<PathBuf> = Vec::new();
        for path in paths {
            if path.is_dir() {
                collect_audio_files(path, &mut files);
            } else if is_audio_path(path) {
                files.push(path.clone());
            }
        }
        let indices = self.playlist.add_many(&files);
        let Some(&first) = indices.first() else {
            return;
        };
        if autoplay_first {
            self.open_entry(first, true);
            return;
        }
        self.sync_playlist_ui();
        if let Some(state) = self
            .states
            .iter_mut()
            .find(|state| state.kind == WindowKind::Playlist)
        {
            state.renderer.select_row(first);
        }
        self.set_playback_ui();
    }

    fn remove_selected(&mut self) {
        // Удаляем только явно выделенные строки: пустое выделение — no-op,
        // иначе повторные нажатия REM удаляют текущий трек и стирают плейлист.
        let indices = self
            .states
            .iter()
            .find(|state| state.kind == WindowKind::Playlist)
            .map(|state| state.renderer.playlist_selection().to_vec())
            .unwrap_or_default();
        if indices.is_empty() {
            return;
        }
        let removes_current = self
            .playlist
            .current_index()
            .is_some_and(|current| indices.contains(&current));
        self.playlist.remove_many(&indices);
        if removes_current {
            self.audio.stop();
        }
        self.sync_playlist_ui();
        if let Some(state) = self
            .states
            .iter_mut()
            .find(|state| state.kind == WindowKind::Playlist)
        {
            state.renderer.set_playlist_selection(Vec::new());
        }
        self.set_playback_ui();
    }

    fn select_all(&mut self) {
        let rows = self.playlist.len();
        if let Some(state) = self
            .states
            .iter_mut()
            .find(|state| state.kind == WindowKind::Playlist)
        {
            let all_selected = rows > 0 && state.renderer.playlist_selection().len() == rows;
            state.renderer.set_playlist_selection(if all_selected {
                Vec::new()
            } else {
                (0..rows).collect()
            });
        }
    }

    fn toggle_shuffle(&mut self) {
        let next = !self.playlist.shuffle();
        self.playlist.set_shuffle(next);
        // Подсветка кнопки RANDOM должна показывать реальное состояние
        // случайного порядка, поэтому флаг пробрасываем во все окна.
        for state in &mut self.states {
            state.renderer.set_shuffle(next);
            state.window.request_redraw();
        }
        log::info!("Shuffle: {}", if next { "on" } else { "off" });
    }

    fn cycle_repeat(&mut self) {
        let mode = self.playlist.repeat().cycle();
        self.playlist.set_repeat(mode);
        log::info!("Repeat: {mode:?}");
    }

    fn sync_playlist_ui(&mut self) {
        let rows: Vec<PlaylistRow> = self
            .playlist
            .entries()
            .iter()
            .map(|entry| PlaylistRow {
                title: entry.display_title(),
                duration_secs: entry.duration_secs,
            })
            .collect();
        let current = self.playlist.current_index();
        let total = self.playlist.total_duration_secs();
        if let Some(state) = self
            .states
            .iter_mut()
            .find(|state| state.kind == WindowKind::Playlist)
        {
            state.renderer.set_playlist(rows, current, total);
        }
    }

    fn sync_track_ui(&mut self) {
        let info = self.audio.track_info();
        let title = info.display_title();
        let volume = self.audio.volume();
        let balance = self.audio.balance();
        let position = self.audio.position_secs();
        let duration = self.audio.duration_secs();
        let (bass, treble) = self.audio.tone_snapshot();
        if let Some(main) = self.main_mut() {
            main.renderer.set_track_info(
                &info.format,
                info.bitrate_kbps,
                info.sample_rate_hz,
                info.channels,
            );
            main.renderer.set_ticker_text(&title);
            main.renderer.set_mix_from_audio(volume, balance);
            main.renderer.set_seek_from_audio(position, duration);
            main.renderer.set_tone_from_audio(bass as f64, treble as f64);
        }
        self.sync_kassette_title(&title);
    }

    /// Обновляет название трека на этикетке кассеты. Если трек сменился,
    /// визуализация кассеты выбирается случайно, а окно подгоняется под
    /// пропорции нового скина.
    fn sync_kassette_title(&mut self, title: &str) {
        let Some(state) = self
            .states
            .iter_mut()
            .find(|state| state.kind == WindowKind::Kassette)
        else {
            return;
        };
        if !state.renderer.set_kassette_title(title) {
            return;
        }
        if let Some(name) = state.renderer.kassette_skin_name() {
            state
                .window
                .set_title(&format!("{} — {name}", WindowKind::Kassette.title()));
        }
        if let Some(base) = state.renderer.kassette_base_size() {
            state.base_size = base;
            let dpi = state.window.scale_factor();
            let target = PhysicalSize::new(
                (base[0] as f64 * dpi * state.scale).round().max(1.0) as u32,
                (base[1] as f64 * dpi * state.scale).round().max(1.0) as u32,
            );
            let _ = state.window.request_inner_size(target);
            state.window.request_redraw();
        }
    }

    /// Переключает минималистичный режим: все окна скрываются, показывается
    /// кассета. Повторный вызов (или правый клик по кассете) возвращает всё
    /// как было.
    fn toggle_kassette_mode(&mut self, event_loop: &ActiveEventLoop) {
        let active = self.states.iter().any(|state| {
            state.kind == WindowKind::Kassette && state.window.is_visible() == Some(true)
        });
        if active {
            self.exit_kassette_mode();
        } else {
            self.enter_kassette_mode(event_loop);
        }
    }

    fn enter_kassette_mode(&mut self, event_loop: &ActiveEventLoop) {
        if !self
            .states
            .iter()
            .any(|state| state.kind == WindowKind::Kassette)
        {
            match create_state(event_loop, &self.gpu, WindowKind::Kassette) {
                Ok(state) => self.states.push(state),
                Err(error) => {
                    log::error!("failed to create kassette window: {error:#}");
                    return;
                }
            }
        }

        // Запоминаем, какие окна были открыты, чтобы вернуть их обратно.
        self.kassette_hidden = self
            .states
            .iter()
            .filter(|state| {
                state.kind != WindowKind::Kassette && state.window.is_visible() == Some(true)
            })
            .map(|state| state.kind)
            .collect();

        let main_rect = self.rect_of(WindowKind::Main);
        let title = self.audio.track_info().display_title();
        if let Some(state) = self
            .states
            .iter_mut()
            .find(|state| state.kind == WindowKind::Kassette)
        {
            state.renderer.set_kassette_title(&title);
            if let Some(name) = state.renderer.kassette_skin_name() {
                state
                    .window
                    .set_title(&format!("{} — {name}", WindowKind::Kassette.title()));
            }
            if let Some(base) = state.renderer.kassette_base_size() {
                state.base_size = base;
            }
            let dpi = state.window.scale_factor();
            let width = (state.base_size[0] as f64 * dpi * state.scale)
                .round()
                .max(1.0) as u32;
            let height = (state.base_size[1] as f64 * dpi * state.scale)
                .round()
                .max(1.0) as u32;
            let _ = state
                .window
                .request_inner_size(PhysicalSize::new(width, height));

            if let Some(main) = main_rect {
                let x = main[0] + ((main[2] - main[0]) - width as i32) / 2;
                let y = main[1] + ((main[3] - main[1]) - height as i32) / 2;
                state.window.set_outer_position(PhysicalPosition::new(x, y));
            }

            state.window.set_visible(true);
            state.window.focus_window();
            state.window.request_redraw();
        }
        for state in &self.states {
            if state.kind != WindowKind::Kassette {
                state.window.set_visible(false);
            }
        }
        // Кнопка KASSETTE в главном окне остаётся подсвеченной, пока режим включён.
        if let Some(main) = self.main_mut() {
            main.renderer.set_kassette_mode(true);
            main.window.request_redraw();
        }
        log::info!("kassette mode: on");
    }

    fn exit_kassette_mode(&mut self) {
        if let Some(state) = self
            .states
            .iter_mut()
            .find(|state| state.kind == WindowKind::Kassette)
        {
            state.window.set_visible(false);
        }
        let mut restore = std::mem::take(&mut self.kassette_hidden);
        if restore.is_empty() {
            restore.push(WindowKind::Main);
        }
        for kind in restore {
            if let Some(state) = self.states.iter_mut().find(|state| state.kind == kind) {
                state.window.set_visible(true);
                state.window.request_redraw();
                if kind == WindowKind::Main {
                    state.window.focus_window();
                }
            }
        }
        // Кассетный режим выключен — гасим подсветку кнопки KASSETTE.
        if let Some(main) = self.main_mut() {
            main.renderer.set_kassette_mode(false);
            main.window.request_redraw();
        }
        log::info!("kassette mode: off");
    }

    fn set_playback_ui(&mut self) {
        let state = match self.audio.state() {
            AudioPlaybackState::Playing => wp_ui::PlaybackState::Playing,
            AudioPlaybackState::Paused => wp_ui::PlaybackState::Paused,
            AudioPlaybackState::Stopped => wp_ui::PlaybackState::Stopped,
        };
        for window in &mut self.states {
            window.renderer.set_playback(state);
        }
        if state == wp_ui::PlaybackState::Stopped {
            let duration = self.audio.duration_secs();
            if let Some(main) = self.main_mut() {
                main.renderer.set_seek_from_audio(0.0, duration);
            }
        }
    }

    /// Автоматический переход после окончания трека (repeat/shuffle).
    fn handle_track_end(&mut self) {
        if !self.audio.finished() {
            return;
        }
        log::info!("Track ended, handling repeat/shuffle");
        if self.playlist.repeat() == RepeatMode::One {
            log::info!("Repeat mode: One, restarting current track");
            self.audio.restart();
            self.set_playback_ui();
            return;
        }
        if self.playlist.next_auto().is_some() {
            let index = self.playlist.current_index().unwrap_or(0);
            log::info!("Auto-advancing to track index {index}");
            self.open_entry(index, true);
            return;
        }
        log::info!("No more tracks, stopping playback");
        self.audio.stop();
        self.set_playback_ui();
        self.sync_track_ui();
    }

    fn process_dropped_files(&mut self, now: Instant) {
        let Some(deadline) = self.drop_deadline else {
            return;
        };
        if now < deadline {
            return;
        }
        self.drop_deadline = None;
        let paths = std::mem::take(&mut self.pending_drops);
        if paths.is_empty() {
            return;
        }
        log::info!("Dropped {} file(s)", paths.len());
        self.add_paths(&paths, true);
    }

    fn toggle_window(&mut self, event_loop: &ActiveEventLoop, kind: WindowKind) {
        if let Some(state) = self.states.iter_mut().find(|state| state.kind == kind) {
            let show = state.window.is_visible() != Some(true);
            state.window.set_visible(show);
            if show {
                state.window.request_redraw();
            }
        } else {
            // Ленивое создание окна при первом показе: не тратим время на
            // инициализацию WGPU и загрузку спрайтов при холодном старте.
            match create_state(event_loop, &self.gpu, kind) {
                Ok(mut state) => {
                    if let Err(error) = state.renderer.render() {
                        log::warn!(
                            "first render for {} failed: {error:?}",
                            kind.title()
                        );
                    }
                    state.window.set_visible(true);
                    state.window.request_redraw();
                    self.states.push(state);
                    if kind == WindowKind::Playlist {
                        // Окно плейлиста создаётся лениво, и треки, добавленные
                        // до его открытия (аргументы запуска, drag & drop на
                        // главное окно), иначе не попадали в свежий рендерер —
                        // список выглядел пустым.
                        self.sync_playlist_ui();
                        if let Some(state) = self.states.iter_mut().find(|state| state.kind == kind)
                        {
                            if let Some(current) = self.playlist.current_index() {
                                state.renderer.select_row(current);
                            }
                            state.window.request_redraw();
                        }
                    }
                }
                Err(error) => log::error!("failed to create {}: {error:#}", kind.title()),
            }
        }
        // Кнопка PLAYLIST главного окна светится, пока список открыт.
        if kind == WindowKind::Playlist {
            let visible = self
                .states
                .iter()
                .any(|state| state.kind == kind && state.window.is_visible() == Some(true));
            if let Some(main) = self.main_mut() {
                main.renderer.set_playlist_visible(visible);
                main.window.request_redraw();
            }
        }
    }

    fn toggle_double_size(&mut self) {
        let kinds: Vec<_> = self.states.iter().map(|state| state.kind).collect();
        for kind in kinds {
            let Some(scale) = self
                .states
                .iter()
                .find(|state| state.kind == kind)
                .map(|state| state.scale)
            else {
                continue;
            };
            let next = if scale < 1.5 {
                scale * 2.0
            } else {
                scale * 0.5
            };
            self.set_window_scale(kind, next);
        }
    }

    fn set_window_scale(&mut self, kind: WindowKind, scale: f64) {
        let Some(state) = self.states.iter_mut().find(|state| state.kind == kind) else {
            return;
        };
        let scale = scale.clamp(SCALE_MIN, SCALE_MAX);
        let dpi = state.window.scale_factor();
        let [base_width, base_height] = state.base_size;
        let width = (base_width as f64 * dpi * scale).round().max(1.0) as u32;
        let height = (base_height as f64 * dpi * scale).round().max(1.0) as u32;
        let target = PhysicalSize::new(width, height);
        state.scale = scale;
        state.renderer.set_scale(scale);
        let _ = state.window.request_inner_size(target);
        state.window.request_redraw();
    }

    fn begin_window_drag(&mut self, window_id: WindowId) {
        let Some(index) = self.state_index(window_id) else {
            return;
        };
        let kind = self.states[index].kind;
        let cursor = self.states[index].cursor;
        let outer = self.states[index]
            .window
            .outer_position()
            .unwrap_or(PhysicalPosition::new(0, 0));
        let attached = if kind == WindowKind::Main {
            self.attached_group(kind)
        } else {
            vec![kind]
        };
        let last_cursor = global_cursor_position().unwrap_or_else(|| {
            PhysicalPosition::new(
                (outer.x as f64 + cursor.x).round() as i32,
                (outer.y as f64 + cursor.y).round() as i32,
            )
        });
        self.states[index].drag = Some(WindowDrag {
            last_cursor,
            attached,
            moved: false,
        });
        self.states[index].window.focus_window();
    }

    fn drag_window_move(&mut self, window_id: WindowId) {
        let Some(index) = self.state_index(window_id) else {
            return;
        };
        let Some(cursor) = global_cursor_position() else {
            return;
        };
        let Some(drag) = self.states[index].drag.as_ref() else {
            return;
        };
        let dx = cursor.x - drag.last_cursor.x;
        let dy = cursor.y - drag.last_cursor.y;
        if dx == 0 && dy == 0 {
            return;
        }
        let attached = drag.attached.clone();
        self.move_group(&attached, dx, dy);
        if let Some(drag) = self.states[index].drag.as_mut() {
            drag.last_cursor = cursor;
            drag.moved = true;
        }
    }

    fn end_window_drag(&mut self, window_id: WindowId) {
        let Some(index) = self.state_index(window_id) else {
            return;
        };
        let Some(drag) = self.states[index].drag.take() else {
            return;
        };
        if !drag.moved {
            return;
        }
        let kind = self.states[index].kind;
        let (sx, sy) = self.snap_group(kind, &drag.attached);
        if sx != 0 || sy != 0 {
            self.move_group(&drag.attached, sx, sy);
        }
    }

    fn begin_window_resize(&mut self, window_id: WindowId, edge: ResizeEdge) {
        let Some(index) = self.state_index(window_id) else {
            return;
        };
        let cursor = self.states[index].cursor;
        let kind = self.states[index].kind;
        let outer = self.states[index]
            .window
            .outer_position()
            .unwrap_or(PhysicalPosition::new(0, 0));
        let start_cursor = global_cursor_position().unwrap_or_else(|| {
            PhysicalPosition::new(
                (outer.x as f64 + cursor.x).round() as i32,
                (outer.y as f64 + cursor.y).round() as i32,
            )
        });
        let start_size = self.states[index].window.inner_size();
        let group = self.attached_group(kind);
        let mut attached = Vec::new();
        for member in group {
            if member == kind {
                continue;
            }
            if let Some(state) = self.states.iter().find(|state| state.kind == member)
                && let Ok(position) = state.window.outer_position()
            {
                attached.push((member, position));
            }
        }
        self.states[index].resize = Some(WindowResize {
            edge,
            start_cursor,
            start_outer: outer,
            start_size,
            attached,
        });
        self.states[index].window.focus_window();
        self.states[index].window.set_cursor(match edge {
            ResizeEdge::Corner => CursorIcon::NwseResize,
            ResizeEdge::Bottom => CursorIcon::NsResize,
        });
    }

    fn resize_window_move(&mut self, window_id: WindowId) {
        let Some(index) = self.state_index(window_id) else {
            return;
        };
        let Some(resize) = self.states[index].resize.clone() else {
            return;
        };
        let Some(cursor) = global_cursor_position() else {
            eprintln!("[resize] resize_window_move: global_cursor_position() returned None");
            return;
        };
        let dx = cursor.x - resize.start_cursor.x;
        let dy = cursor.y - resize.start_cursor.y;
        if dx == 0 && dy == 0 {
            return;
        }
        let dpi = self.states[index].window.scale_factor();
        let [base_width, base_height] = self.states[index].base_size;

        if resize.edge == ResizeEdge::Bottom {
            // Нижняя грань: меняется только высота. Ширина и левый верхний
            // угол окна остаются прежними, поэтому окно можно и сжимать,
            // и растягивать по вертикали.
            let min_height = (base_height as f64 * dpi * SCALE_MIN).round().max(1.0) as i64;
            let max_height = (base_height as f64 * dpi * SCALE_MAX).round().max(1.0) as i64;
            let height =
                (resize.start_size.height as i64 + dy as i64).clamp(min_height, max_height) as u32;
            let target = PhysicalSize::new(resize.start_size.width, height);
            if self.states[index].window.inner_size() == target {
                return;
            }
            let _ = self.states[index].window.request_inner_size(target);
            self.states[index]
                .window
                .set_outer_position(resize.start_outer);
            self.states[index].window.request_redraw();

            let delta_height = height as i32 - resize.start_size.height as i32;
            let bottom = resize.start_outer.y + resize.start_size.height as i32;
            for (member, start_position) in &resize.attached {
                // Сдвигаем только соседей, приклеенных снизу.
                if start_position.y < bottom - 2 {
                    continue;
                }
                if let Some(state) = self.states.iter().find(|state| state.kind == *member) {
                    state.window.set_outer_position(PhysicalPosition::new(
                        start_position.x,
                        start_position.y + delta_height,
                    ));
                }
            }
            return;
        }

        // Правый нижний угол: пропорционально масштабируем текущий размер
        // окна. Если высота до этого менялась нижней гранью, пропорции
        // сохраняются (без скачка к исходному соотношению сторон).
        let start_width = resize.start_size.width.max(1) as f64;
        let start_height = resize.start_size.height.max(1) as f64;
        let min_width = base_width as f64 * dpi * SCALE_MIN;
        let min_height = base_height as f64 * dpi * SCALE_MIN;
        let max_width = base_width as f64 * dpi * SCALE_MAX;
        let max_height = base_height as f64 * dpi * SCALE_MAX;
        let factor_min = (min_width / start_width).max(min_height / start_height);
        let factor_max = (max_width / start_width).min(max_height / start_height);
        let rel = (dx as f64 / start_width + dy as f64 / start_height) / 2.0;
        let factor = (1.0 + rel).max(factor_min).min(factor_max);
        let width = (start_width * factor).round().max(1.0) as u32;
        let height = (start_height * factor).round().max(1.0) as u32;
        let scale = (width as f64 / (base_width as f64 * dpi)).clamp(SCALE_MIN, SCALE_MAX);
        let target = PhysicalSize::new(width, height);
        if self.states[index].scale == scale && self.states[index].window.inner_size() == target {
            return;
        }
        self.states[index].scale = scale;
        let _ = self.states[index].window.request_inner_size(target);
        self.states[index]
            .window
            .set_outer_position(resize.start_outer);
        self.states[index].window.request_redraw();

        let delta_width = width as i32 - resize.start_size.width as i32;
        let delta_height = height as i32 - resize.start_size.height as i32;
        let split_x = resize.start_outer.x + resize.start_size.width as i32 / 2;
        let split_y = resize.start_outer.y + resize.start_size.height as i32 / 2;
        for (member, start_position) in &resize.attached {
            let shift_x = if start_position.x >= split_x {
                delta_width
            } else {
                0
            };
            let shift_y = if start_position.y >= split_y {
                delta_height
            } else {
                0
            };
            if shift_x == 0 && shift_y == 0 {
                continue;
            }
            if let Some(state) = self.states.iter().find(|state| state.kind == *member) {
                state.window.set_outer_position(PhysicalPosition::new(
                    start_position.x + shift_x,
                    start_position.y + shift_y,
                ));
            }
        }
    }

    fn end_window_resize(&mut self, window_id: WindowId) {
        let Some(index) = self.state_index(window_id) else {
            return;
        };
        if self.states[index].resize.take().is_none() {
            return;
        }
        // После отпускания мышь обычно остаётся на той же грани — сразу
        // выставляем правильный курсор, не дожидаясь следующего CursorMoved.
        let state = &mut self.states[index];
        let zone = resize_zone(
            state.kind,
            state.window.inner_size(),
            state.scale,
            state.window.scale_factor(),
            state.cursor,
        );
        state.resize_hover = zone;
        state.window.set_cursor(match zone {
            Some(ResizeEdge::Corner) => CursorIcon::NwseResize,
            Some(ResizeEdge::Bottom) => CursorIcon::NsResize,
            None => CursorIcon::Default,
        });
        state.window.request_redraw();
    }

    fn move_group(&mut self, group: &[WindowKind], dx: i32, dy: i32) {
        for kind in group {
            if let Some(state) = self.states.iter().find(|state| state.kind == *kind)
                && let Ok(position) = state.window.outer_position()
            {
                state
                    .window
                    .set_outer_position(PhysicalPosition::new(position.x + dx, position.y + dy));
            }
        }
    }

    fn rect_of(&self, kind: WindowKind) -> Option<[i32; 4]> {
        let state = self.states.iter().find(|state| state.kind == kind)?;
        if state.window.is_visible() != Some(true) {
            return None;
        }
        let position = state.window.outer_position().ok()?;
        let size = state.window.inner_size();
        Some([
            position.x,
            position.y,
            position.x + size.width as i32,
            position.y + size.height as i32,
        ])
    }

    /// Попадание курсора в зону болтика (нижний правый угол).
    /// Размер зоны по §5.1: max(16 * s * dpi_scale, 14) physical px.
    fn attached_group(&self, kind: WindowKind) -> Vec<WindowKind> {
        let mut group = vec![kind];
        let mut changed = true;
        while changed {
            changed = false;
            for state in &self.states {
                if group.contains(&state.kind) || state.window.is_visible() != Some(true) {
                    continue;
                }
                if group
                    .iter()
                    .any(|member| self.touching(*member, state.kind))
                {
                    group.push(state.kind);
                    changed = true;
                }
            }
        }
        group
    }

    fn touching(&self, left: WindowKind, right: WindowKind) -> bool {
        let (Some(a), Some(b)) = (self.rect_of(left), self.rect_of(right)) else {
            return false;
        };
        let vertical = (a[2] - b[0]).abs() <= 2 || (b[2] - a[0]).abs() <= 2;
        let horizontal = (a[3] - b[1]).abs() <= 2 || (b[3] - a[1]).abs() <= 2;
        let overlap_y = a[1] <= b[3] && b[1] <= a[3];
        let overlap_x = a[0] <= b[2] && b[0] <= a[2];
        (vertical && overlap_y) || (horizontal && overlap_x)
    }

    fn snap_group(&self, dragged: WindowKind, group: &[WindowKind]) -> (i32, i32) {
        let Some(rect) = self.rect_of(dragged) else {
            return (0, 0);
        };
        let mut best_x = 0;
        let mut best_y = 0;
        let mut distance_x = SNAP_DISTANCE + 1;
        let mut distance_y = SNAP_DISTANCE + 1;
        for state in &self.states {
            if group.contains(&state.kind) {
                continue;
            }
            let Some(other) = self.rect_of(state.kind) else {
                continue;
            };
            snap_candidates(
                rect,
                other,
                &mut best_x,
                &mut best_y,
                &mut distance_x,
                &mut distance_y,
            );
        }
        if let Some(monitor) = self
            .states
            .iter()
            .find(|state| state.kind == dragged)
            .and_then(|state| state.window.current_monitor())
        {
            let position = monitor.position();
            let size = monitor.size();
            let screen = [
                position.x,
                position.y,
                position.x + size.width as i32,
                position.y + size.height as i32,
            ];
            snap_candidates(
                rect,
                screen,
                &mut best_x,
                &mut best_y,
                &mut distance_x,
                &mut distance_y,
            );
        }
        (best_x, best_y)
    }
}

impl ApplicationHandler<AppEvent> for App {
    /// Результат диалога выбора файлов, пришедший из фонового потока.
    fn user_event(&mut self, _event_loop: &ActiveEventLoop, event: AppEvent) {
        match event {
            AppEvent::FilesChosen {
                paths,
                autoplay_first,
            } => {
                self.dialog_open = false;
                log::info!("File dialog: {} path(s) chosen", paths.len());
                self.add_paths(&paths, autoplay_first);
                for state in &self.states {
                    state.window.request_redraw();
                }
            }
            AppEvent::DialogClosed => {
                self.dialog_open = false;
                log::info!("File dialog closed without selection");
            }
        }
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if !self.states.is_empty() {
            return;
        }
        // При старте создаём только главное окно. Остальные (плейлист,
        // кассета) инициализируются лениво при первом показе —
        // это сильно ускоряет холодный запуск.
        match create_state(event_loop, &self.gpu, WindowKind::Main) {
            Ok(mut state) => {
                if let Err(error) = state.renderer.render() {
                    log::warn!(
                        "first render for {} failed: {error:?}",
                        WindowKind::Main.title()
                    );
                }
                state.window.set_visible(true);
                state.window.request_redraw();
                self.states.push(state);
            }
            Err(error) => log::error!("failed to create {}: {error:#}", WindowKind::Main.title()),
        }
        if self.states.is_empty() {
            event_loop.exit();
            return;
        }
        let now = Instant::now();
        self.next_ticker = now + TICKER_INTERVAL;
        self.next_spectrum = now + SPECTRUM_INTERVAL;
        self.next_clock = now + CLOCK_INTERVAL;
        self.sync_playlist_ui();
        self.sync_track_ui();
        self.set_playback_ui();
        let startup_paths = std::mem::take(&mut self.startup_paths);
        if !startup_paths.is_empty() {
            self.add_paths(&startup_paths, false);
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(self.next_spectrum));
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        let mut redraw = false;

        self.process_dropped_files(now);
        self.handle_track_end();

        // Автоповтор удержания кнопки-регулятора: пока кнопка нажата,
        // значение продолжает шагать (VOL/BALANCE/BASS/TREBLE).
        let mut repeat = None;
        if let Some(hold) = self.hold.as_mut()
            && now >= hold.next
        {
            hold.next = now + HOLD_REPEAT;
            hold.repeated = true;
            repeat = Some((hold.window, hold.action));
        }
        if let Some((window, action)) = repeat {
            self.step_control(window, action);
            redraw = true;
        }

        if now >= self.next_ticker {
            for state in &mut self.states {
                state.renderer.advance_ticker();
            }
            redraw = true;
            self.next_ticker = now + TICKER_INTERVAL;
        }
        if now >= self.next_spectrum {
            let samples = self.audio.spectrum_samples(2048);
            let (vu_left, vu_right) = self.audio.vu_channels();
            if let Some(main) = self.main_mut() {
                main.renderer
                    .update_audio_spectrum(&samples, vu_left, vu_right);
            }
            // Катушки кассеты крутятся только во время воспроизведения.
            let playing = self.audio.state() == AudioPlaybackState::Playing;
            let dt = SPECTRUM_INTERVAL.as_secs_f32();
            for state in &mut self.states {
                if state.kind == WindowKind::Kassette && state.window.is_visible() == Some(true) {
                    state.renderer.advance_kassette(dt, playing);
                }
            }
            redraw = true;
            self.next_spectrum = now + SPECTRUM_INTERVAL;
        }
        if now >= self.next_clock {
            let position = self.audio.position_secs();
            let duration = self.audio.duration_secs();
            let volume = self.audio.volume();
            let balance = self.audio.balance();
            if let Some(main) = self.main_mut() {
                main.renderer.set_seek_from_audio(position, duration);
                main.renderer.set_mix_from_audio(volume, balance);
            }
            // Обратная синхронизация тембра: значения могут меняться из
            // аудиопотока/клавиатуры — UI должен видеть актуальные ручки.
            self.sync_audio_to_ui();
            // Обновляем playback state (Playing/Paused/Stopped) — без этого
            // UI-индикаторы (Play/Pause, VU‑метр) не реагируют на асинхронные
            // смены состояния аудиопотока.
            self.set_playback_ui();
            redraw = true;
            self.next_clock = now + CLOCK_INTERVAL;
        }
        if redraw {
            for state in &self.states {
                state.window.request_redraw();
            }
        }
        let mut wake = self
            .next_ticker
            .min(self.next_spectrum)
            .min(self.next_clock);
        if let Some(deadline) = self.drop_deadline {
            wake = wake.min(deadline);
        }
        if let Some(hold) = self.hold.as_ref() {
            wake = wake.min(hold.next);
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(wake));
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::KeyboardInput { event, .. } => {
                if event.state != ElementState::Pressed {
                    return;
                }
                let control = self.modifiers.control_key();
                let shift = self.modifiers.shift_key();

                // Escape больше не закрывает приложение: выход только по Close.
                if matches!(event.logical_key, Key::Named(NamedKey::Escape)) {
                    return;
                }
                if control
                    && matches!(&event.logical_key, Key::Character(character) if character.eq_ignore_ascii_case("d"))
                {
                    self.toggle_double_size();
                    return;
                }

                let kind = self
                    .states
                    .iter()
                    .find(|state| state.window.id() == window_id)
                    .map(|state| state.kind);

                // Глобальные горячие клавиши референсного плеера.
                if !control && let Key::Character(text) = &event.logical_key {
                    let key = text.to_lowercase();
                    let mut handled = true;
                    match key.as_str() {
                        "v" => {
                            self.play_current();
                        }
                        "c" => {
                            self.toggle_pause();
                        }
                        "x" => {
                            self.stop_playback();
                        }
                        "z" => {
                            self.previous_track();
                        }
                        "b" => {
                            self.next_track();
                        }
                        "l" => {
                            self.eject_file();
                        }
                        "s" => {
                            self.toggle_shuffle();
                        }
                        "r" => {
                            self.cycle_repeat();
                        }
                        _ => {
                            handled = false;
                        }
                    }
                    if handled {
                        return;
                    }
                }

                if matches!(event.logical_key, Key::Named(NamedKey::Space)) {
                    self.toggle_pause();
                    return;
                }

                // Действия плейлиста, требующие &mut self.
                if kind == Some(WindowKind::Playlist) {
                    match event.logical_key {
                        Key::Named(NamedKey::Enter) => {
                            let selected = self
                                .states
                                .iter()
                                .find(|state| state.window.id() == window_id)
                                .and_then(|state| {
                                    state.renderer.playlist_selection().first().copied()
                                });
                            if let Some(index) = selected {
                                self.open_entry(index, true);
                            }
                            return;
                        }
                        Key::Named(NamedKey::Delete) => {
                            self.remove_selected();
                            return;
                        }
                        _ => {}
                    }
                }

                let step = 0.02f32;
                let key = event.logical_key.clone();
                let playlist_rows = self.playlist.len();
                let mut changed = false;
                let mut seek_changed = false;
                {
                    let Some(state) = self.state_mut(window_id) else {
                        return;
                    };
                    match state.kind {
                        WindowKind::Main => match key {
                            Key::Named(NamedKey::ArrowLeft) if shift => {
                                state.renderer.nudge_balance(-step);
                                changed = true;
                            }
                            Key::Named(NamedKey::ArrowRight) if shift => {
                                state.renderer.nudge_balance(step);
                                changed = true;
                            }
                            Key::Named(NamedKey::ArrowLeft) => {
                                state.renderer.nudge_seek(-step);
                                seek_changed = true;
                            }
                            Key::Named(NamedKey::ArrowRight) => {
                                state.renderer.nudge_seek(step);
                                seek_changed = true;
                            }
                            Key::Named(NamedKey::ArrowUp) => {
                                state.renderer.nudge_volume(step);
                                changed = true;
                            }
                            Key::Named(NamedKey::ArrowDown) => {
                                state.renderer.nudge_volume(-step);
                                changed = true;
                            }
                            Key::Named(NamedKey::PageUp) => {
                                state.renderer.nudge_seek(0.1);
                                seek_changed = true;
                            }
                            Key::Named(NamedKey::PageDown) => {
                                state.renderer.nudge_seek(-0.1);
                                seek_changed = true;
                            }
                            Key::Named(NamedKey::Home) => {
                                state.renderer.nudge_seek(-1.0);
                                seek_changed = true;
                            }
                            Key::Named(NamedKey::End) => {
                                state.renderer.nudge_seek(1.0);
                                seek_changed = true;
                            }
                            _ => {}
                        },
                        WindowKind::Playlist => {
                            let rows = playlist_rows;
                            let selected = state.renderer.playlist_selection().first().copied();
                            match key {
                                Key::Named(NamedKey::ArrowUp) => {
                                    let next =
                                        selected.map(|index| index.saturating_sub(1)).unwrap_or(0);
                                    state.renderer.select_row(next);
                                    changed = true;
                                }
                                Key::Named(NamedKey::ArrowDown) => {
                                    let next = selected
                                        .map(|index| (index + 1).min(rows.saturating_sub(1)))
                                        .unwrap_or(0);
                                    state.renderer.select_row(next);
                                    changed = true;
                                }
                                Key::Named(NamedKey::PageUp) => {
                                    state.renderer.scroll_rows(-(PL_VISIBLE_ROWS as i32));
                                    changed = true;
                                }
                                Key::Named(NamedKey::PageDown) => {
                                    state.renderer.scroll_rows(PL_VISIBLE_ROWS as i32);
                                    changed = true;
                                }
                                Key::Named(NamedKey::Home) => {
                                    state.renderer.scroll_rows(-i32::MAX / 2);
                                    changed = true;
                                }
                                Key::Named(NamedKey::End) => {
                                    state.renderer.scroll_rows(i32::MAX / 2);
                                    changed = true;
                                }
                                _ => {}
                            }
                        }
                        // В режиме кассеты нет ползунков: только перетаскивание
                        // окна и изменение размера правым нижним углом.
                        WindowKind::Kassette => {}
                    }
                    state.window.request_redraw();
                }
                if changed || seek_changed {
                    self.sync_ui_to_audio(window_id, seek_changed);
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let (window_dragging, window_resizing) = self
                    .state_mut(window_id)
                    .map(|state| {
                        state.cursor = position;
                        (state.drag.is_some(), state.resize.is_some())
                    })
                    .unwrap_or((false, false));
                if window_dragging {
                    self.drag_window_move(window_id);
                } else if window_resizing {
                    self.resize_window_move(window_id);
                } else {
                    let mut redraw = false;
                    if let Some(state) = self.state_mut(window_id) {
                        let size = state.window.inner_size();
                        let dpi = state.window.scale_factor();
                        let in_zone = resize_zone(state.kind, size, state.scale, dpi, position);
                        if in_zone != state.resize_hover {
                            state.resize_hover = in_zone;
                            state.window.set_cursor(match in_zone {
                                Some(ResizeEdge::Corner) => CursorIcon::NwseResize,
                                Some(ResizeEdge::Bottom) => CursorIcon::NsResize,
                                None => CursorIcon::Default,
                            });
                        }
                        redraw = state.renderer.pointer_move(position);
                    }
                    if redraw && let Some(state) = self.state_mut(window_id) {
                        state.window.request_redraw();
                    }
                }
            }
            WindowEvent::CursorLeft { .. } => {
                self.hold = None;
                if let Some(state) = self.state_mut(window_id)
                    && state.drag.is_none()
                    && state.resize.is_none()
                {
                    if state.resize_hover.is_some() {
                        state.resize_hover = None;
                        state.window.set_cursor(CursorIcon::Default);
                    }
                    state.renderer.pointer_cancel();
                    state.window.request_redraw();
                }
            }
            WindowEvent::MouseInput {
                state: button_state,
                button,
                ..
            } => {
                if button == MouseButton::Right {
                    if button_state == ElementState::Pressed {
                        let kind = self
                            .states
                            .iter()
                            .find(|state| state.window.id() == window_id)
                            .map(|state| state.kind);
                        match kind {
                            // Правый клик по кассете — возврат к основному интерфейсу.
                            Some(WindowKind::Kassette) => {
                                self.exit_kassette_mode();
                                return;
                            }
                            // Правый клик в любом месте главного окна открывает
                            // или скрывает плейлист.
                            Some(WindowKind::Main) => {
                                self.toggle_window(event_loop, WindowKind::Playlist);
                                return;
                            }
                            _ => {}
                        }
                        // Правый клик по строке — удалить её (или всё выделение,
                        // если кликнули по одной из выделенных строк).
                        let Some(state) = self.state_mut(window_id) else {
                            return;
                        };
                        let cursor = state.cursor;
                        let Some(index) = state.renderer.row_at_position(cursor) else {
                            return;
                        };
                        let already_selected = state.renderer.playlist_selection().contains(&index);
                        if !already_selected {
                            state.renderer.set_playlist_selection(vec![index]);
                        }
                        self.remove_selected();
                        if let Some(state) = self.state_mut(window_id) {
                            state.window.request_redraw();
                        }
                    }
                    return;
                }
                if button != MouseButton::Left {
                    return;
                }
                if button_state == ElementState::Pressed {
                    // Нажатие на кнопку-регулятор включает автоповтор: значения
                    // продолжают шагать, пока кнопка удерживается.
                    let outcome = {
                        let Some(state) = self.state_mut(window_id) else {
                            return;
                        };
                        let cursor = state.cursor;
                        let size = state.window.inner_size();
                        let dpi = state.window.scale_factor();
                        let in_zone = resize_zone(state.kind, size, state.scale, dpi, cursor);
                        let is_down = state.renderer.pointer_down(cursor);
                        let titlebar = !is_down
                            && in_zone.is_none()
                            && state.renderer.is_titlebar(cursor);
                        let hold_action = if is_down {
                            state.window.request_redraw();
                            state
                                .renderer
                                .pressed_action()
                                .filter(|action| HoldRepeat::is_repeatable(*action))
                        } else {
                            None
                        };
                        (is_down, in_zone, titlebar, hold_action)
                    };
                    let (is_down, in_zone, titlebar, hold_action) = outcome;
                    self.hold = hold_action.map(|action| HoldRepeat {
                        action,
                        window: window_id,
                        next: Instant::now() + HOLD_DELAY,
                        repeated: false,
                    });
                    if is_down {
                        // Состояние нажатия уже отрисовано в pointer_down.
                    } else if let Some(edge) = in_zone {
                        self.begin_window_resize(window_id, edge);
                    } else if titlebar {
                        self.begin_window_drag(window_id);
                    }
                } else {
                    // Если автоповтор уже срабатывал, шаг от самого клика не
                    // нужен — иначе значение прыгало бы на лишнюю ступень.
                    let repeated = self.hold.take().is_some_and(|hold| hold.repeated);
                    let dragging = self
                        .state_mut(window_id)
                        .is_some_and(|state| state.drag.is_some());
                    let resizing = self
                        .state_mut(window_id)
                        .is_some_and(|state| state.resize.is_some());
                    if dragging {
                        // Для кассеты вся поверхность — titlebar, поэтому
                        // каждый клик начинает drag. Клик без перемещения
                        // мыши обрабатываем как переключение на следующий трек.
                        let is_kassette_click = self
                            .states
                            .iter()
                            .find(|state| state.window.id() == window_id)
                            .is_some_and(|state| {
                                state.kind == WindowKind::Kassette
                                    && state.drag.as_ref().is_some_and(|d| !d.moved)
                            });
                        self.end_window_drag(window_id);
                        if is_kassette_click {
                            self.next_track();
                        }
                        if let Some(state) = self.state_mut(window_id) {
                            state.window.request_redraw();
                        }
                    } else if resizing {
                        self.end_window_resize(window_id);
                        if let Some(state) = self.state_mut(window_id) {
                            state.window.request_redraw();
                        }
                    } else {
                        let action = self
                            .state_mut(window_id)
                            .and_then(|state| state.renderer.pointer_up());
                        if let Some(action) = action {
                            if repeated {
                                // Значение уже догнал автоповтор — только
                                // перерисовываем отпущенную кнопку.
                                if let Some(state) = self.state_mut(window_id) {
                                    state.window.request_redraw();
                                }
                            } else {
                                self.handle_button_action(event_loop, window_id, action);
                            }
                        }
                        // Фиксируем положение ползунков в аудиодвижке.
                        self.sync_ui_to_audio(window_id, true);

                        let (activation, row_move) = self
                            .state_mut(window_id)
                            .map(|state| {
                                (
                                    state.renderer.take_row_activation(),
                                    state.renderer.take_row_move(),
                                )
                            })
                            .unwrap_or((None, None));

                        if let Some((from, to)) = row_move {
                            // Перетаскивание строки: меняем порядок и сохраняем выделение.
                            if self.playlist.move_entry(from, to) {
                                self.sync_playlist_ui();
                                if let Some(state) = self.state_mut(window_id) {
                                    state.renderer.select_row(to);
                                    state.window.request_redraw();
                                }
                                log::info!("Playlist: moved track {from} -> {to}");
                            }
                        } else if let Some(index) = activation {
                            // Одиночный клик по строке запускает трек.
                            log::info!("Playlist: click on track index {index}, starting playback");
                            self.open_entry(index, true);
                            if let Some(state) = self.state_mut(window_id) {
                                state.window.request_redraw();
                            }
                        }
                    }
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let amount = match delta {
                    MouseScrollDelta::LineDelta(_, vertical) => vertical,
                    MouseScrollDelta::PixelDelta(position) => (position.y / 40.0) as f32,
                };
                if amount.abs() < 0.01 {
                    return;
                }
                let kind = self
                    .states
                    .iter()
                    .find(|state| state.window.id() == window_id)
                    .map(|state| state.kind);
                if kind == Some(WindowKind::Playlist)
                    && let Some(state) = self.state_mut(window_id)
                {
                    let rows = if amount > 0.0 { -1 } else { 1 };
                    state.renderer.scroll_rows(rows);
                    state.window.request_redraw();
                }
            }
            WindowEvent::DroppedFile(path) => {
                // Референсный плеер принимает файлы и папки; папки разворачиваются рекурсивно.
                if is_audio_path(&path) || path.is_dir() {
                    self.pending_drops.push(path);
                    self.drop_deadline = Some(Instant::now() + DROP_DELAY);
                    if let Some(state) = self.state_mut(window_id) {
                        state.window.request_redraw();
                    }
                } else {
                    log::warn!("Ignoring dropped file: {}", path.display());
                }
            }
            WindowEvent::HoveredFileCancelled => {
                self.pending_drops.clear();
                self.drop_deadline = None;
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                self.modifiers = modifiers.state();
            }
            WindowEvent::Resized(size) => {
                if let Some(state) = self.state_mut(window_id) {
                    let dpi = state.window.scale_factor();
                    let [base_width, _base_height] = state.base_size;
                    // Масштаб определяем по ширине: высоту плейлиста можно
                    // менять отдельно нижней гранью, не затрагивая ширину.
                    let scale_x = size.width as f64 / (base_width as f64 * dpi);
                    state.scale = scale_x.clamp(SCALE_MIN, SCALE_MAX);
                    state.renderer.resize(size);
                    state.window.request_redraw();
                }
            }
            WindowEvent::RedrawRequested => {
                let Some(state) = self.state_mut(window_id) else {
                    return;
                };
                match state.renderer.render() {
                    Ok(()) => {}
                    Err(RenderError::Lost | RenderError::Outdated) => {
                        state.renderer.resize(state.window.inner_size());
                        state.window.request_redraw();
                    }
                    Err(error) => log::warn!("render error: {error:?}"),
                }
            }
            _ => {}
        }
    }
}

const PLAYLIST_SCALE: f64 = 0.7635; // высота плейлиста подогнана под вертикальный дизайн

fn window_layout(kind: WindowKind) -> (LogicalPosition<f64>, LogicalSize<f64>) {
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
        // Появляется поверх главного окна; точная позиция — в enter_kassette_mode.
        WindowKind::Kassette => (
            LogicalPosition::new(10.0, 10.0),
            LogicalSize::new(width as f64, height as f64),
        ),
    }
}

fn sprite_dir(kind: WindowKind) -> &'static str {
    match kind {
        WindowKind::Main => "assets/sprites/main_window",
        WindowKind::Playlist => "assets/sprites/playlist",
        WindowKind::Kassette => "assets/sprites/kassettes",
    }
}

const SNAP_DISTANCE: i32 = 12;

fn snap_candidates(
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

/// Попадание курсора в зону изменения размера.
/// Угол: max(16 * s * dpi_scale, 14) physical px (§5.1).
/// Нижняя грань доступна только плейлисту: высота меняется без ширины.
fn resize_zone(
    kind: WindowKind,
    size: PhysicalSize<u32>,
    scale: f64,
    dpi: f64,
    position: PhysicalPosition<f64>,
) -> Option<ResizeEdge> {
    let zone = (16.0 * scale * dpi).max(14.0);
    let in_corner =
        position.x >= size.width as f64 - zone && position.y >= size.height as f64 - zone;
    if in_corner {
        return Some(ResizeEdge::Corner);
    }
    if kind == WindowKind::Playlist && position.y >= size.height as f64 - zone {
        return Some(ResizeEdge::Bottom);
    }
    None
}

fn create_state(
    event_loop: &ActiveEventLoop,
    gpu: &GpuContext,
    kind: WindowKind,
) -> Result<WindowState> {
    let (position, size) = window_layout(kind);
    let attributes = Window::default_attributes()
        .with_title(kind.title())
        .with_inner_size(size)
        .with_position(position)
        .with_resizable(false)
        .with_decorations(false)
        .with_transparent(true) // фон с альфа-каналом: уголки окон прозрачные
        .with_visible(false);
    let window = Arc::new(
        event_loop
            .create_window(attributes)
            .with_context(|| format!("create {} window", kind.title()))?,
    );
    // Скругленные углы окна (Windows 11 DWM). Визуально дополняет
    // прозрачные уголки фонового спрайта.
    apply_rounded_corners(&window);
    let assets = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let background = assets.join(kind.background_asset());
    let sprites = assets.join(sprite_dir(kind));
    let renderer = Renderer::new(
        gpu,
        window.clone(),
        kind,
        &background,
        &sprites,
        window.inner_size(),
    )?;
    log::info!("{} ready: {}", kind.title(), background.display());
    // Вычисляем масштаб на основе фактического inner_size
    let dpi = window.scale_factor();
    let mut base = kind.base_size();
    let mut actual_scale = window.inner_size().width as f64 / (base[0] as f64 * dpi);
    if kind == WindowKind::Kassette {
        // Размер кассеты зависит от случайно выбранного скина.
        if let Some(cassette_base) = renderer.kassette_base_size() {
            base = cassette_base;
            let size = PhysicalSize::new(
                (base[0] as f64 * dpi).round().max(1.0) as u32,
                (base[1] as f64 * dpi).round().max(1.0) as u32,
            );
            let _ = window.request_inner_size(size);
        }
        actual_scale = 1.0;
    }
    let mut state = WindowState {
        kind,
        window,
        renderer,
        cursor: PhysicalPosition::new(0.0, 0.0),
        scale: 1.0,
        base_size: base,
        drag: None,
        resize: None,
        resize_hover: None,
    };
    state.scale = actual_scale;
    state.renderer.set_scale(actual_scale);
    Ok(state)
}

fn main() -> Result<()> {
    // Логирование в файл winplayer.log и в консоль.
    use std::io::Write;
    // Пытаемся создать лог рядом с exe, иначе — в temp.
    let log_file = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("winplayer.log")))
        .unwrap_or_else(|| std::env::temp_dir().join("winplayer.log"));

    // Пробуем создать логгер, пишущий и в файл, и в stdout.
    let log_target = match std::fs::File::create(&log_file) {
        Ok(mut file) => {
            let _ = writeln!(file, "=== winplayer started ===");
            let _ = writeln!(file, "Log file: {}", log_file.display());
            env_logger::Target::Pipe(Box::new(file))
        }
        Err(e) => {
            eprintln!("Cannot create log file {log_file:?}: {e}, logging to stdout only");
            env_logger::Target::Stdout
        }
    };

    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("wp=info,wp_ui=debug,wp_app=info"),
    )
    .target(log_target)
    .init();

    log::info!("=== winplayer started ===");
    log::info!("Log file: {}", log_file.display());

    // Event loop с пользовательскими событиями: диалоги выбора файлов работают
    // в фоновом потоке и возвращают результат через AppEvent, не блокируя
    // отрисовку и закрытие окон.
    let event_loop = EventLoop::<AppEvent>::with_user_event()
        .build()
        .context("create event loop")?;
    event_loop.set_control_flow(ControlFlow::Wait);
    let proxy = event_loop.create_proxy();

    // Единый GPU-контекст для всех окон: Instance, Adapter, Device, Queue
    // создаются один раз, чтобы не дублировать дорогую инициализацию WGPU.
    let gpu = {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        // compatible_surface: None — адаптер общий для всех окон,
        // поверхность для каждого окна создаётся отдельно в Renderer::new.
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        }))
        .context("request wgpu adapter")?;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("WINPLAYER device"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::default(),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
        }))
        .context("request wgpu device")?;
        log::info!(
            "GPU context ready: adapter={:?}",
            adapter.get_info().name
        );
        GpuContext {
            instance,
            adapter,
            device,
            queue,
        }
    };

    let startup_paths: Vec<PathBuf> = std::env::args_os()
        .skip(1)
        .map(PathBuf::from)
        .filter(|path| path.exists())
        .collect();
    let mut app = App::new(startup_paths, gpu, proxy);
    event_loop.run_app(&mut app).context("run event loop")?;
    Ok(())
}
