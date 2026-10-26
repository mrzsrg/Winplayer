use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::{CursorIcon, Window, WindowId};

use wp_audio::{AudioPlayer, AudioPlaylist, PlaybackState as AudioPlaybackState, RepeatMode};
use wp_core::WindowKind;
use wp_ui::{ButtonAction, PlaylistRow, RenderError, Renderer};

const TICKER_INTERVAL: Duration = Duration::from_millis(400);
const SPECTRUM_INTERVAL: Duration = Duration::from_millis(30);
/// Минимальный интервал между синхронизациями EQ из UI в аудио (защита от фризов).
const EQ_SYNC_INTERVAL: Duration = Duration::from_millis(33); // ~30 Hz
const CLOCK_INTERVAL: Duration = Duration::from_millis(250);
const DROP_DELAY: Duration = Duration::from_millis(120);
const SEEK_THROTTLE: Duration = Duration::from_millis(100);

/// Сколько строк плейлиста помещается в окне (совпадает с wp-ui).
const PL_VISIBLE_ROWS: usize = 14;

/// Встроенные пресеты эквалайзера (как в Референс): имя, 10 полос в дБ, preamp в дБ.
const EQ_PRESETS: [(&str, [f32; EQ_BAND_COUNT], f32); 8] = [
    ("Flat", [0.0; EQ_BAND_COUNT], 0.0),
    (
        "Rock",
        [5.0, 4.0, 2.5, 1.0, -1.0, -1.5, 0.5, 2.0, 3.5, 4.5],
        -1.5,
    ),
    (
        "Pop",
        [-1.5, -1.0, 0.0, 2.0, 4.0, 4.0, 2.0, 0.0, -1.0, -1.5],
        0.0,
    ),
    (
        "Jazz",
        [3.0, 2.0, 1.0, 2.0, -1.0, -1.0, 0.0, 1.0, 2.0, 3.0],
        0.0,
    ),
    (
        "Classical",
        [4.0, 3.0, 2.0, 1.0, -0.5, -0.5, 0.0, 1.5, 2.5, 3.5],
        0.0,
    ),
    (
        "Vocal",
        [-2.0, -1.0, 0.0, 2.0, 4.0, 4.0, 2.0, 0.0, -1.0, -2.0],
        0.0,
    ),
    (
        "Bass",
        [6.0, 5.0, 4.0, 2.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        -1.0,
    ),
    (
        "Treble",
        [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 2.0, 4.0, 5.0, 6.0],
        -1.0,
    ),
];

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
    audio: AudioPlayer,
    playlist: AudioPlaylist,
    pending_drops: Vec<PathBuf>,
    drop_deadline: Option<Instant>,
    /// Пути из командной строки, добавляются после создания окон.
    startup_paths: Vec<PathBuf>,
    last_seek: Instant,
    eq_preset: usize,
}

struct WindowState {
    kind: WindowKind,
    window: Arc<Window>,
    renderer: Renderer,
    selected_band: usize,
    cursor: PhysicalPosition<f64>,
    scale: f64,
    drag: Option<WindowDrag>,
    resize: Option<WindowResize>,
    resize_hover: bool,
}

#[derive(Clone)]
struct WindowDrag {
    last_cursor: PhysicalPosition<i32>,
    attached: Vec<WindowKind>,
    moved: bool,
}

#[derive(Clone)]
struct WindowResize {
    start_cursor: PhysicalPosition<i32>,
    start_outer: PhysicalPosition<i32>,
    start_size: PhysicalSize<u32>,
    start_scale: f64,
    attached: Vec<(WindowKind, PhysicalPosition<i32>)>,
}

impl App {
    fn new(startup_paths: Vec<PathBuf>) -> Self {
        let now = Instant::now();
        Self {
            states: Vec::new(),
            next_ticker: now + TICKER_INTERVAL,
            next_spectrum: now + SPECTRUM_INTERVAL,
            next_clock: now + CLOCK_INTERVAL,
            modifiers: ModifiersState::default(),
            audio: AudioPlayer::new().expect("audio player init"),
            playlist: AudioPlaylist::new(),
            pending_drops: Vec::new(),
            drop_deadline: None,
            startup_paths,
            last_seek: Instant::now(),
            eq_preset: 0,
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
            ButtonAction::Minimize => {
                if let Some(state) = self.state_mut(window_id) {
                    state.window.set_minimized(true);
                }
            }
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
            ButtonAction::ToggleEqualizer => self.toggle_window(WindowKind::Equalizer),
            ButtonAction::TogglePlaylist => self.toggle_window(WindowKind::Playlist),
            ButtonAction::Play => self.play_current(),
            ButtonAction::Pause => self.toggle_pause(),
            ButtonAction::Stop => self.stop_playback(),
            ButtonAction::Previous => self.previous_track(),
            ButtonAction::Next => self.next_track(),
            ButtonAction::Eject => self.eject_file(),
            ButtonAction::PlAdd => self.add_files(),
            ButtonAction::PlRemove => self.remove_selected(),
            ButtonAction::PlSelect => self.select_all(),
            ButtonAction::PlMisc => {
                self.playlist.sort_by_title();
                self.sync_playlist_ui();
                log::info!("Playlist: sorted by title");
            }
            ButtonAction::Shuffle => self.toggle_shuffle(),
            ButtonAction::Repeat => self.cycle_repeat(),
            ButtonAction::EqOn => {
                if let Some(state) = self.state_mut(window_id) {
                    state.renderer.toggle_eq_on();
                    let on = state.renderer.eq_on();
                    self.audio.set_eq_enabled(on);
                }
            }
            ButtonAction::EqAuto => {
                if let Some(state) = self.state_mut(window_id) {
                    state.renderer.toggle_eq_auto();
                }
                log::info!("EQ: auto-gain toggle (not implemented)");
            }
            ButtonAction::EqPresets => self.cycle_preset(),
            ButtonAction::PlListOptions => {
                log::info!("Playlist: list options menu is not implemented yet");
            }
            ButtonAction::PlShade => {
                log::info!("Playlist: shade mode is not implemented yet");
            }
            ButtonAction::Settings => {
                log::info!("Settings dialog is not implemented yet");
            }
        }
        for state in &self.states {
            state.window.request_redraw();
        }
    }

    /// Применяет изменения UI к аудиодвижку (громкость, баланс, seek, EQ).
    fn sync_ui_to_audio(&mut self, window_id: WindowId, force_seek: bool) {
        let can_seek = force_seek || self.last_seek.elapsed() >= SEEK_THROTTLE;
        let (kind, volume, balance, seek, bands, preamp, eq_on) = {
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
            let bands = state.renderer.eq_bands_normalized();
            let preamp = state.renderer.preamp_normalized();
            let eq_on = state.renderer.eq_on();
            (kind, volume, balance, seek, bands, preamp, eq_on)
        };
        match kind {
            WindowKind::Main => {
                self.audio.set_volume(volume);
                self.audio.set_balance(balance);
                if let Some(seek) = seek {
                    let duration = self.audio.duration_secs();
                    self.audio.seek_secs(seek as f64 * duration);
                    self.last_seek = Instant::now();
                }
            }
            WindowKind::Equalizer => {
                for (index, value) in bands.iter().enumerate() {
                    self.audio
                        .set_eq_band_gain(index, (value * 2.0 - 1.0) * 12.0);
                }
                self.audio.set_eq_preamp((preamp * 2.0 - 1.0) * 12.0);
                self.audio.set_eq_enabled(eq_on);
            }
            WindowKind::Playlist => {}
        }
    }

    /// Синхронизирует параметры эквалайзера из аудиодвижка обратно в UI.
    ///
    /// Это необходимо потому что `sync_ui_to_audio` односторонний (UI→Audio),
    /// поэтому если EQ параметры были изменены через `cycle_preset` или другие
    /// пути, UI никогда не узнает об этом.
    fn sync_audio_to_ui(&mut self) {
        let gains = self.audio.eq_band_gains_db();
        let preamp = self.audio.eq_preamp_db();
        let eq_on = self.audio.eq_enabled();
        for state in &mut self.states {
            if state.kind == WindowKind::Equalizer {
                state.renderer.set_eq_bands_db(&gains);
                state.renderer.set_preamp_db(preamp);
                state.renderer.set_eq_on(eq_on);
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
        match self.audio.open(&entry.path) {
            Ok(info) => {
                log::info!(
                    "Opened: {} ({} kbps, {} Hz, {} ch, {})",
                    entry.display_title(),
                    info.bitrate_kbps,
                    info.sample_rate_hz,
                    info.channels,
                    info.format.to_uppercase(),
                );
                if autoplay {
                    self.audio.play();
                    log::info!("Playback started for {}", entry.display_title());
                }
                self.sync_playlist_ui();
                self.sync_track_ui();
                self.set_playback_ui();
            }
            Err(error) => {
                log::error!("Failed to open {}: {error:#}", entry.path.display());
                self.audio.stop();
                self.set_playback_ui();
            }
        }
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

    fn next_track(&mut self) {
        if self.playlist.is_empty() {
            return;
        }
        let advanced = self.playlist.next_manual().is_some();
        if advanced {
            let index = self.playlist.current_index().unwrap_or(0);
            self.open_entry(index, true);
        } else {
            self.stop_playback();
        }
    }

    fn previous_track(&mut self) {
        // Как в Референс: если трек играет дольше 3 секунд — начинаем его заново.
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
        if let Some(path) = rfd::FileDialog::new()
            .add_filter(
                "Audio files",
                &["mp3", "flac", "wav", "ogg", "opus", "m4a", "aac"],
            )
            .pick_file()
        {
            self.add_paths(&[path], true);
        }
    }

    fn add_files(&mut self) {
        if let Some(paths) = rfd::FileDialog::new()
            .add_filter(
                "Audio files",
                &["mp3", "flac", "wav", "ogg", "opus", "m4a", "aac"],
            )
            .pick_files()
        {
            self.add_paths(&paths, false);
        }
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
        // Удаляем только явно выделенные строки. Раньше при пустом выделении
        // удалялся текущий трек — повторные нажатия REM стирали весь плейлист.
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
        if let Some(main) = self.main_mut() {
            main.renderer.set_shuffle(next);
        }
        log::info!("Shuffle: {}", if next { "on" } else { "off" });
    }

    fn cycle_repeat(&mut self) {
        let mode = self.playlist.repeat().cycle();
        self.playlist.set_repeat(mode);
        if let Some(main) = self.main_mut() {
            main.renderer.set_repeat(mode.is_on());
        }
        log::info!("Repeat: {mode:?}");
    }

    fn cycle_preset(&mut self) {
        self.eq_preset = (self.eq_preset + 1) % EQ_PRESETS.len();
        let (name, bands, preamp) = EQ_PRESETS[self.eq_preset];
        if let Some(state) = self
            .states
            .iter_mut()
            .find(|state| state.kind == WindowKind::Equalizer)
        {
            state.renderer.set_eq_bands_db(&bands);
            state.renderer.set_preamp_db(preamp);
            state.renderer.set_eq_on(true);
        }
        for (index, gain) in bands.iter().enumerate() {
            self.audio.set_eq_band_gain(index, *gain);
        }
        self.audio.set_eq_preamp(preamp);
        self.audio.set_eq_enabled(true);
        log::info!("EQ preset: {name}");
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
        }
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

    fn toggle_window(&mut self, kind: WindowKind) {
        if let Some(state) = self.states.iter_mut().find(|state| state.kind == kind) {
            let show = state.window.is_visible() != Some(true);
            state.window.set_visible(show);
            if show {
                state.window.request_redraw();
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
        let [base_width, base_height] = state.kind.base_size();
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

    fn begin_window_resize(&mut self, window_id: WindowId) {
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
        let start_scale = self.states[index].scale;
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
            start_cursor,
            start_outer: outer,
            start_size,
            start_scale,
            attached,
        });
        self.states[index].window.focus_window();
        self.states[index].window.set_cursor(CursorIcon::NwseResize);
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
        let scale = Self::dragged_scale(
            resize.start_size.width,
            resize.start_size.height,
            dx,
            dy,
            resize.start_scale,
        );
        let kind = self.states[index].kind;
        let dpi = self.states[index].window.scale_factor();
        let [base_width, base_height] = kind.base_size();
        let width = (base_width as f64 * dpi * scale).round().max(1.0) as u32;
        let height = (base_height as f64 * dpi * scale).round().max(1.0) as u32;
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
        self.states[index].window.set_cursor(CursorIcon::Default);
        self.states[index].window.request_redraw();
    }

    /// Новый масштаб при перетаскивании нижнего правого угла.
    /// Соотношение сторон фиксировано (§5.1): меняется только s.
    fn dragged_scale(
        start_width: u32,
        start_height: u32,
        dx: i32,
        dy: i32,
        start_scale: f64,
    ) -> f64 {
        let rel_x = dx as f64 / start_width.max(1) as f64;
        let rel_y = dy as f64 / start_height.max(1) as f64;
        let rel = (rel_x + rel_y) / 2.0;
        (start_scale * (1.0 + rel)).clamp(SCALE_MIN, SCALE_MAX)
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

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if !self.states.is_empty() {
            return;
        }
        for kind in [
            WindowKind::Main,
            WindowKind::Equalizer,
            WindowKind::Playlist,
        ] {
            match create_state(event_loop, kind) {
                Ok(mut state) => {
                    if let Err(error) = state.renderer.render() {
                        log::warn!("first render for {} failed: {error:?}", kind.title());
                    }
                    state.window.set_visible(true);
                    state.window.request_redraw();
                    self.states.push(state);
                }
                Err(error) => log::error!("failed to create {}: {error:#}", kind.title()),
            }
        }
        if self.states.is_empty() {
            event_loop.exit();
            return;
        }
        let now = Instant::now();
        self.next_ticker = now + TICKER_INTERVAL;
        self.next_spectrum = now + SPECTRUM_INTERVAL;
        self.next_clock = now + CLOCK_INTERVAL;
        self.audio.set_eq_enabled(true);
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

        if now >= self.next_ticker {
            for state in &mut self.states {
                state.renderer.advance_ticker();
            }
            redraw = true;
            self.next_ticker = now + TICKER_INTERVAL;
        }
        if now >= self.next_spectrum {
            let samples = self.audio.spectrum_samples(2048);
            let vu = self.audio.vu();
            if let Some(main) = self.main_mut() {
                main.renderer.update_audio_spectrum(&samples, vu);
            }
            redraw = true;
            self.next_spectrum = now + SPECTRUM_INTERVAL;
        }
        // UI→Audio sync: сразу после ticker/spectrum checks, ПЕРЕД Audio→UI sync.
        // Throttled, чтобы не причинять фризов аудиопотока при частых тиках.
        // Важен порядок: UI→Audio sync идёт раньше Audio→UI sync, иначе
        // sync_audio_to_ui перезапишет значения EQ обратно в UI.
        let has_dragging = self
            .states
            .iter()
            .any(|state| state.renderer.is_dragging_slider());
        let pending: Vec<WindowId> = self
            .states
            .iter_mut()
            .filter_map(|state| {
                if state.renderer.take_pending_sync_throttled(EQ_SYNC_INTERVAL) {
                    Some(state.window.id())
                } else {
                    None
                }
            })
            .collect();
        for window_id in pending {
            self.sync_ui_to_audio(window_id, false);
            redraw = true;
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
            // Обратная синхронизация EQ: параметры могут меняться через
            // `cycle_preset()` или другие окна; UI должен видеть актуальные значения.
            // Пропускаем, если пользователь сейчас тащит ползунок — иначе UI
            // «проскальзывает» обратно к старому значению.
            if !has_dragging {
                self.sync_audio_to_ui();
            }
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

                // Глобальные горячие клавиши Референс.
                if !control {
                    if let Key::Character(text) = &event.logical_key {
                        let key = text.to_lowercase();
                        match key.as_str() {
                            "v" => {
                                self.play_current();
                                return;
                            }
                            "c" => {
                                self.toggle_pause();
                                return;
                            }
                            "x" => {
                                self.stop_playback();
                                return;
                            }
                            "z" => {
                                self.previous_track();
                                return;
                            }
                            "b" => {
                                self.next_track();
                                return;
                            }
                            "l" => {
                                self.eject_file();
                                return;
                            }
                            "s" => {
                                self.toggle_shuffle();
                                return;
                            }
                            "r" => {
                                self.cycle_repeat();
                                return;
                            }
                            "e" => {
                                self.toggle_window(WindowKind::Equalizer);
                                return;
                            }
                            _ => {}
                        }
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
                        WindowKind::Equalizer => {
                            let band = state.selected_band;
                            match key {
                                Key::Named(NamedKey::ArrowLeft) => {
                                    state.selected_band = (band + 9) % EQ_BAND_COUNT;
                                }
                                Key::Named(NamedKey::ArrowRight) => {
                                    state.selected_band = (band + 1) % EQ_BAND_COUNT;
                                }
                                Key::Named(NamedKey::ArrowUp) if shift => {
                                    state.renderer.nudge_preamp(step);
                                    changed = true;
                                }
                                Key::Named(NamedKey::ArrowDown) if shift => {
                                    state.renderer.nudge_preamp(-step);
                                    changed = true;
                                }
                                Key::Named(NamedKey::ArrowUp) => {
                                    state.renderer.nudge_eq_band(band, step);
                                    changed = true;
                                }
                                Key::Named(NamedKey::ArrowDown) => {
                                    state.renderer.nudge_eq_band(band, -step);
                                    changed = true;
                                }
                                Key::Named(NamedKey::Home) => {
                                    state.renderer.nudge_eq_band(band, -1.0);
                                    changed = true;
                                }
                                Key::Named(NamedKey::End) => {
                                    state.renderer.nudge_eq_band(band, 1.0);
                                    changed = true;
                                }
                                _ => {}
                            }
                        }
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
                    let mut dragging_slider = false;
                    if let Some(state) = self.state_mut(window_id) {
                        let size = state.window.inner_size();
                        let dpi = state.window.scale_factor();
                        let in_corner = is_resize_zone(size, state.scale, dpi, position);
                        if in_corner != state.resize_hover {
                            state.resize_hover = in_corner;
                            state.window.set_cursor(if in_corner {
                                CursorIcon::NwseResize
                            } else {
                                CursorIcon::Default
                            });
                        }
                        redraw = state.renderer.pointer_move(position);
                        dragging_slider = state.renderer.is_dragging_slider();
                    }
                    // Громкость/баланс/seek/EQ применяются на лету.
                    if dragging_slider {
                        self.sync_ui_to_audio(window_id, false);
                    }
                    if redraw && let Some(state) = self.state_mut(window_id) {
                        state.window.request_redraw();
                    }
                }
            }
            WindowEvent::CursorLeft { .. } => {
                if let Some(state) = self.state_mut(window_id)
                    && state.drag.is_none()
                    && state.resize.is_none()
                {
                    if state.resize_hover {
                        state.resize_hover = false;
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
                    // Правый клик по строке — удалить её (или всё выделение,
                    // если кликнули по одной из выделенных строк).
                    if button_state == ElementState::Pressed {
                        let Some(state) = self.state_mut(window_id) else {
                            return;
                        };
                        let cursor = state.cursor;
                        let Some(index) = state.renderer.row_at_position(cursor) else {
                            return;
                        };
                        let already_selected =
                            state.renderer.playlist_selection().contains(&index);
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
                    let Some(state) = self.state_mut(window_id) else {
                        return;
                    };
                    let cursor = state.cursor;
                    let size = state.window.inner_size();
                    let dpi = state.window.scale_factor();
                    let in_zone = is_resize_zone(size, state.scale, dpi, cursor);
                    let is_down = state.renderer.pointer_down(cursor);
                    if is_down {
                        state.window.request_redraw();
                    } else if in_zone {
                        self.begin_window_resize(window_id);
                    } else if state.renderer.is_titlebar(cursor) {
                        self.begin_window_drag(window_id);
                    }
                } else {
                    let dragging = self
                        .state_mut(window_id)
                        .is_some_and(|state| state.drag.is_some());
                    let resizing = self
                        .state_mut(window_id)
                        .is_some_and(|state| state.resize.is_some());
                    if dragging {
                        self.end_window_drag(window_id);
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
                            self.handle_button_action(event_loop, window_id, action);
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
                // Референс принимает файлы и папки; папки разворачиваются рекурсивно.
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
                    let [base_width, base_height] = state.kind.base_size();
                    let scale_x = size.width as f64 / (base_width as f64 * dpi);
                    let scale_y = size.height as f64 / (base_height as f64 * dpi);
                    state.scale = ((scale_x + scale_y) / 2.0).clamp(SCALE_MIN, SCALE_MAX);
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

const EQ_BAND_COUNT: usize = 10;
const PLAYLIST_SCALE: f64 = 0.78;

fn window_layout(kind: WindowKind) -> (LogicalPosition<f64>, LogicalSize<f64>) {
    let [width, height] = kind.base_size();
    match kind {
        WindowKind::Main => (
            LogicalPosition::new(10.0, 50.0),
            LogicalSize::new(width as f64, height as f64),
        ),
        WindowKind::Equalizer => (
            LogicalPosition::new(10.0, 390.0),
            LogicalSize::new(width as f64, height as f64),
        ),
        WindowKind::Playlist => (
            LogicalPosition::new(770.0, 10.0),
            LogicalSize::new(
                width as f64 * PLAYLIST_SCALE,
                height as f64 * PLAYLIST_SCALE,
            ),
        ),
    }
}

fn sprite_dir(kind: WindowKind) -> &'static str {
    match kind {
        WindowKind::Main => "assets/sprites/main_window",
        WindowKind::Equalizer => "assets/sprites/equalizer",
        WindowKind::Playlist => "assets/sprites/playlist",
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

/// Попадание курсора в зону болтика (нижний правый угол).
/// Размер зоны по §5.1: max(16 * s * dpi_scale, 14) physical px.
fn is_resize_zone(
    size: PhysicalSize<u32>,
    scale: f64,
    dpi: f64,
    position: PhysicalPosition<f64>,
) -> bool {
    let zone = (16.0 * scale * dpi).max(14.0);
    position.x >= size.width as f64 - zone && position.y >= size.height as f64 - zone
}

fn create_state(event_loop: &ActiveEventLoop, kind: WindowKind) -> Result<WindowState> {
    let (position, size) = window_layout(kind);
    let attributes = Window::default_attributes()
        .with_title(kind.title())
        .with_inner_size(size)
        .with_position(position)
        .with_resizable(false)
        .with_decorations(false)
        .with_visible(false);
    let window = Arc::new(
        event_loop
            .create_window(attributes)
            .with_context(|| format!("create {} window", kind.title()))?,
    );
    let assets = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let background = assets.join(kind.background_asset());
    let sprites = assets.join(sprite_dir(kind));
    let renderer = Renderer::new(
        window.clone(),
        kind,
        &background,
        &sprites,
        window.inner_size(),
    )?;
    log::info!("{} ready: {}", kind.title(), background.display());
    // Вычисляем масштаб на основе фактического inner_size
    let dpi = window.scale_factor();
    let base = kind.base_size();
    let actual_scale = window.inner_size().width as f64 / (base[0] as f64 * dpi);
    let mut state = WindowState {
        kind,
        window,
        renderer,
        selected_band: 0,
        cursor: PhysicalPosition::new(0.0, 0.0),
        scale: 1.0,
        drag: None,
        resize: None,
        resize_hover: false,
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

    let event_loop = EventLoop::new().context("create event loop")?;
    event_loop.set_control_flow(ControlFlow::Wait);
    let startup_paths: Vec<PathBuf> = std::env::args_os()
        .skip(1)
        .map(PathBuf::from)
        .filter(|path| path.exists())
        .collect();
    let mut app = App::new(startup_paths);
    event_loop.run_app(&mut app).context("run event loop")?;
    Ok(())
}
