//! Окно библиотеки: открытие, размещение, скан и выбор папок.

use super::*;

impl App {
    /// Открывает библиотеку папок с музыкой (кнопка ADD TRACK плейлиста).
    ///
    /// Если кеш пуст, сразу запускается фоновый обход дисков; иначе
    /// показывается сохранённый список, а обновление — по кнопке RESCAN.
    pub(crate) fn open_library(&mut self, event_loop: &ActiveEventLoop) {
        self.show_window(event_loop, WindowKind::Library);
        self.place_library_window(event_loop);
        self.sync_library_ui();
        if self.library.is_empty() && !self.library_scanning {
            self.start_library_scan(true);
        }
    }

    /// Ставит библиотеку справа от плейлиста. Если окно не помещается на
    /// монитор (например, при масштабе 150 %), оно прижимается к правому
    /// краю и может частично перекрыть плейлист — за экран не уезжает.
    pub(crate) fn place_library_window(&mut self, event_loop: &ActiveEventLoop) {
        let Some(playlist) = self.rect_of(WindowKind::Playlist) else {
            return;
        };
        let Some(index) = self
            .states
            .iter()
            .position(|state| state.kind == WindowKind::Library)
        else {
            return;
        };
        let size = self.states[index].window.inner_size();
        let width = size.width as i32;
        let height = size.height as i32;
        let gap = 10;
        let mut x = playlist[2] + gap;
        let mut y = playlist[1];
        // Прижимаем окно к рабочей области, а не к габаритам монитора: иначе
        // нижний блок кнопок уезжает под панель задач и «ADD SELECTED»
        // становится недоступной.
        let monitor = self.states[index]
            .window
            .current_monitor()
            .or_else(|| event_loop.primary_monitor());
        if let Some(area) = monitor_work_area(&self.states[index].window).or_else(|| {
            monitor.map(|monitor| {
                let position = monitor.position();
                let size = monitor.size();
                [
                    position.x,
                    position.y,
                    position.x + size.width as i32,
                    position.y + size.height as i32,
                ]
            })
        }) {
            let [left, top, right, bottom] = area;
            if x + width > right {
                x = (right - width).max(left);
            }
            if y + height > bottom {
                y = (bottom - height).max(top);
            }
        }
        let state = &self.states[index];
        let current = state.window.outer_position().ok().map(|p| (p.x, p.y));
        if current != Some((x, y)) {
            move_window(&state.window, x, y);
        }
    }

    /// Запускает фоновый поиск папок с музыкой.
    ///
    /// `force` игнорирует уже загруженный кеш; без него повторный обход при
    /// непустом кеше не запускается.
    pub(crate) fn start_library_scan(&mut self, force: bool) {
        if self.library_scanning {
            log::info!("Library scan is already running");
            return;
        }
        if !force && !self.library.is_empty() {
            self.sync_library_ui();
            return;
        }
        self.library_scanning = true;
        self.library_found = 0;
        self.library_scanned = 0;
        self.update_library_status();
        let proxy = self.proxy.clone();
        std::thread::spawn(move || scan_library(proxy));
        log::info!("Library scan started");
    }

    /// Строка статуса в нижней панели библиотеки.
    pub(crate) fn library_status_text(&self) -> String {
        if self.library_scanning {
            if self.library_found > 0 {
                return format!(
                    "SCANNING… {} FOLDERS FOUND ({} DIRS)",
                    self.library_found, self.library_scanned
                );
            }
            return "SCANNING DISKS…".to_owned();
        }
        // Пока в фоне читаются теги добавленных файлов, показываем прогресс:
        // обход папок и lofty больше не блокируют окно, и без строки статуса
        // большая папка выглядела бы как «ничего не происходит».
        if self.add_pending > 0 {
            if self.add_total > 0 {
                return format!(
                    "ADDING… {}/{} FILES",
                    self.add_done.min(self.add_total),
                    self.add_total
                );
            }
            return "ADDING TRACKS…".to_owned();
        }
        if self.library.is_empty() {
            return "NO MUSIC FOLDERS — PRESS RESCAN".to_owned();
        }
        format!("{} FOLDERS — SELECT AND PRESS ADD", self.library.len())
    }

    /// Обновляет статусную строку в окне библиотеки (если оно открыто).
    pub(crate) fn update_library_status(&mut self) {
        let status = self.library_status_text();
        if let Some(state) = self
            .states
            .iter_mut()
            .find(|state| state.kind == WindowKind::Library)
        {
            state
                .renderer
                .set_library_status(&status, self.library_scanning);
            state.window.request_redraw();
        }
    }

    /// Передаёт найденные папки в окно библиотеки.
    pub(crate) fn sync_library_ui(&mut self) {
        let rows: Vec<PlaylistRow> = self
            .library
            .iter()
            .map(|folder| PlaylistRow {
                title: folder.path.display().to_string(),
                duration_secs: 0.0,
                detail: Some(format!("{} TRACKS", folder.tracks)),
            })
            .collect();
        let status = self.library_status_text();
        if let Some(state) = self
            .states
            .iter_mut()
            .find(|state| state.kind == WindowKind::Library)
        {
            state.renderer.set_playlist(rows, None, 0.0);
            state
                .renderer
                .set_library_status(&status, self.library_scanning);
            state.window.request_redraw();
        }
    }

    /// Добавляет в плейлист папки, отмеченные в библиотеке.
    pub(crate) fn add_library_selection(&mut self) {
        let indices = self
            .states
            .iter()
            .find(|state| state.kind == WindowKind::Library)
            .map(|state| state.renderer.playlist_selection().to_vec())
            .unwrap_or_default();
        if indices.is_empty() {
            log::info!("Library: no folders selected");
            return;
        }
        let mut paths = Vec::with_capacity(indices.len());
        for index in indices {
            if let Some(folder) = self.library.get(index) {
                paths.push(folder.path.clone());
            }
        }
        if paths.is_empty() {
            return;
        }
        log::info!("Library: adding {} folder(s)", paths.len());
        // Из библиотеки папки только добавляются: «дека» не трогается.
        self.add_paths(&paths, FileIntent::AddOnly);
        if let Some(state) = self
            .states
            .iter_mut()
            .find(|state| state.kind == WindowKind::Library)
        {
            state.renderer.set_playlist_selection(Vec::new());
            state.window.request_redraw();
        }
    }
}
