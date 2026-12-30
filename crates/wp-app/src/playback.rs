//! Воспроизведение, плейлист и файловые диалоги.

use super::*;

impl App {
    pub(crate) fn current_index(&self) -> Option<usize> {
        self.playlist
            .current_index()
            .or_else(|| (!self.playlist.is_empty()).then_some(0))
    }

    /// Включён ли прибор (питание полностью поднялось). Пока идёт анимация
    /// включения, воспроизведение ещё не запускаем: пользователь должен
    /// сначала включить плеер и нажать Play.
    pub(crate) fn is_power_on(&self) -> bool {
        self.states
            .iter()
            .find(|state| state.kind == WindowKind::Main)
            .is_some_and(|state| state.renderer.power_state() == PowerState::On)
    }

    /// Открывает трек по индексу плейлиста.
    pub(crate) fn open_entry(&mut self, index: usize, autoplay: bool) {
        let Some(entry) = self.playlist.entries().get(index).cloned() else {
            log::warn!("open_entry: index {index} out of bounds");
            return;
        };
        // Добавление/выбор трека на выключенном приборе только загружает его:
        // звук должен появиться лишь после включения и нажатия Play.
        let autoplay = autoplay && self.is_power_on();
        log::info!("open_entry: index={index} path={}", entry.path.display());
        self.playlist.select(index);
        // Новый трек: тишина для видео без звука (если понадобится) ещё не
        // запрошена, а автозапуск должен пережить неудачное открытие звука.
        self.silence_requested = false;
        self.silent_autoplay = autoplay;
        // Стемы не переносим на новый трек: движок уходит на обычный микс
        // (команда встаёт в очередь перед `Open`, который и сбросит задачу
        // разделения), защёлки «1-4»/«3-2» «Ноты» отжимаются, а пауза ради
        // сепарации — отписывается.
        self.audio.set_stem_mode(StemMode::Mix);
        self.stem_holds_playback = false;
        self.stem_paused_deck = false;
        for state in &mut self.states {
            if state.kind == WindowKind::Nota && state.renderer.nota_reset_stem() {
                state.window.request_redraw();
            }
        }
        // Отправляем асинхронную команду на аудиопоток.
        self.audio.open(&entry.path);
        // Видео декодируется отдельным потоком: SourceReader сам решит,
        // есть ли в файле видеопоток (для mp3 просто ничего не покажет).
        self.video.open(&entry.path);
        // Пояснение «нет декодера» относилось к прошлому файлу: новый трек
        // может открыться нормально, и баннер не должен мигать, пока воркер
        // ещё не ответил.
        self.video_notice = false;
        if let Some(main) = self.main_mut() {
            main.renderer.set_video_notice(None);
        }
        // Новый файл начинается с нуля: номер кадра и позиция звука относятся
        // к прошлому треку. Без сброса «страховка» в `refresh_video`
        // перематывает только что открытый декодер в конец старого файла
        // (в журнале — `seek to 3170s failed: 0xC00D36E5`, кадры теряются).
        self.video_seq = 0;
        self.video.set_clock(0.0);
        self.last_logged_path = None; // Сбрасываем, чтобы залогировать при смене трека.
        if autoplay && !self.cue_vinyl_start() {
            self.audio.play();
            log::info!("Playback started for {}", entry.display_title());
        }
        self.sync_playlist_ui();
        self.sync_track_ui();
        self.set_playback_ui();
    }

    pub(crate) fn play_current(&mut self) {
        if !self.is_power_on() {
            return;
        }
        let Some(index) = self.current_index() else {
            return;
        };
        let path = self.playlist.entries()[index].path.clone();
        // Видео без звуковой дорожки: обычный `audio.play()` ничего не
        // сделает, пока не подставлена тишина-часы.
        if self.audio.open_failed() {
            self.start_silent_playback();
            return;
        }
        if self.audio.has_track() && self.audio.current_path().as_deref() == Some(path.as_path()) {
            // В мини-режиме «винил» звук ждёт, пока тонарм коснётся
            // пластинки: запуск ставится в очередь, игла едет на диск.
            if self.cue_vinyl_start() {
                return;
            }
            self.audio.play();
            self.set_playback_ui();
        } else {
            self.open_entry(index, true);
        }
    }

    /// Подставляет тишину для текущего видео без звука и запускает его.
    ///
    /// Если видео ещё открывается и длительность неизвестна, установку
    /// доделает [`Self::refresh_video`], а флаг `silent_autoplay` запомнит,
    /// что трек нужно сразу запустить.
    pub(crate) fn start_silent_playback(&mut self) {
        let Some(path) = self.audio.current_path() else {
            return;
        };
        if let Some(duration) = self.video.duration_secs() {
            self.silence_requested = true;
            self.silent_autoplay = false;
            self.audio.open_silence(&path, duration);
            self.audio.play();
            self.set_playback_ui();
        } else {
            self.silent_autoplay = true;
        }
    }

    pub(crate) fn toggle_pause(&mut self) {
        if !self.is_power_on() {
            return;
        }
        // Поставленный в очередь запуск отменяется нажатием: тонарм уезжает
        // на штатное место, а звук не начинается.
        if self.vinyl_pending_start {
            self.cancel_vinyl_pending_start();
            return;
        }
        match self.audio.state() {
            AudioPlaybackState::Playing => self.audio.pause(),
            AudioPlaybackState::Paused | AudioPlaybackState::Stopped => self.play_current(),
        }
        self.set_playback_ui();
    }

    pub(crate) fn stop_playback(&mut self) {
        // Очередь запуска отменяется: тонарм уезжает домой, диск выбегает.
        self.cancel_vinyl_pending_start();
        self.audio.stop();
        self.video.stop();
        let duration = self.audio.duration_secs();
        self.set_playback_ui();
        if let Some(main) = self.main_mut() {
            main.renderer.set_seek_from_audio(0.0, duration);
        }
    }

    /// Минимальный интервал между переключениями треков (защита от спама кликами в кассетном режиме).
    const TRACK_CHANGE_MIN_INTERVAL_MS: u64 = 150;

    pub(crate) fn next_track(&mut self) {
        if !self.is_power_on() || self.playlist.is_empty() {
            return;
        }
        // Защита от быстрых повторных кликов в режиме кассеты.
        if self.last_track_change.elapsed().as_millis() < Self::TRACK_CHANGE_MIN_INTERVAL_MS as u128
        {
            return;
        }
        self.last_track_change = Instant::now();
        // Переключение продолжает воспроизведение только если трек уже
        // играл: в остановленном/паузном состоянии кнопка лишь загружает
        // следующий трек, а запуск остаётся за Play.
        let was_playing = self.audio.state() == AudioPlaybackState::Playing;
        let advanced = self.playlist.next_manual().is_some();
        if advanced {
            let index = self.playlist.current_index().unwrap_or(0);
            self.open_entry(index, was_playing);
        } else {
            self.stop_playback();
        }
    }

    pub(crate) fn previous_track(&mut self) {
        if !self.is_power_on() {
            return;
        }
        // Защита от быстрых повторных кликов в режиме кассеты.
        if self.last_track_change.elapsed().as_millis() < Self::TRACK_CHANGE_MIN_INTERVAL_MS as u128
        {
            return;
        }
        self.last_track_change = Instant::now();
        let was_playing = self.audio.state() == AudioPlaybackState::Playing;
        // Как в референсном плеере: если трек играет дольше 3 секунд — начинаем его заново.
        if self.audio.has_track() && self.audio.position_secs() > 3.0 {
            if was_playing {
                self.audio.restart();
            } else {
                self.audio.seek_secs(0.0);
            }
            self.video.seek(0.0);
            self.set_playback_ui();
            return;
        }
        let moved = self.playlist.prev_manual().is_some();
        if moved {
            let index = self.playlist.current_index().unwrap_or(0);
            self.open_entry(index, was_playing);
        } else if was_playing {
            self.audio.restart();
            self.video.seek(0.0);
            self.set_playback_ui();
        } else {
            self.audio.seek_secs(0.0);
            self.video.seek(0.0);
            self.set_playback_ui();
        }
    }

    /// Перемотка удержанием NEXT/PREV. Один шаг — [`SEEK_HOLD_STEP_SECS`]
    /// вперёд для NEXT и назад для PREV; вызывается автоповтором удержания.
    ///
    /// На границе трека перемотка не останавливается: NEXT открывает
    /// следующий трек и продолжает движение от его начала, PREV — предыдущий
    /// и продолжает от его конца. Так удержание работает, пока его не отпустят
    /// или пока не кончится плейлист.
    pub(crate) fn seek_hold(&mut self, window_id: WindowId, action: ButtonAction) {
        if !self.is_power_on() {
            return;
        }
        let direction = match action {
            ButtonAction::Next => 1.0,
            ButtonAction::Previous => -1.0,
            _ => return,
        };
        // Пока дека открывает новый файл, `current_path`, позиция и
        // длительность ещё относятся к прошлому треку. Перематывать в этот
        // момент нельзя: seek с координатами старого файла уйдёт в новый
        // декодер и может сразу перебросить его в конец.
        if self.audio.opening() || !self.deck_on_current_track() || !self.audio.has_track() {
            return;
        }
        let duration = self.audio.duration_secs();
        if duration <= 0.0 {
            return;
        }
        let position = self.audio.position_secs();
        match seek_hold_step(position, duration, direction, SEEK_HOLD_STEP_SECS) {
            SeekHoldStep::Within(target) => self.seek_hold_to(window_id, target, duration),
            SeekHoldStep::NextTrack(overshoot) => {
                self.seek_hold_change_track(window_id, true, overshoot);
            }
            SeekHoldStep::PreviousTrack(distance) => {
                self.seek_hold_change_track(window_id, false, distance);
            }
        }
    }

    /// Совпадает ли файл в деке с выбранным треком плейлиста.
    ///
    /// `open_entry` сначала меняет выбор, а команда `Open` идёт в аудиопоток
    /// асинхронно. Пока `current_path` не догнал выбор, позиция и длительность
    /// принадлежат прошлому файлу — по ним нельзя ни перематывать, ни решать,
    /// что трек закончился.
    fn deck_on_current_track(&self) -> bool {
        self.playlist
            .current()
            .is_some_and(|entry| self.audio.current_path().as_deref() == Some(entry.path.as_path()))
    }

    /// Ставит позицию перемотки и обновляет табло.
    fn seek_hold_to(&mut self, window_id: WindowId, target: f64, duration: f64) {
        self.audio.seek_secs(target);
        self.video.seek(target);
        self.last_seek = Instant::now();
        if let Some(main) = self.main_mut() {
            main.renderer.set_seek_from_audio(target, duration);
            main.window.request_redraw();
        }
        if let Some(state) = self.state_mut(window_id) {
            state.window.request_redraw();
        }
        self.sync_smtc_position();
    }

    /// Переводит удержание перемотки на соседний трек.
    fn seek_hold_change_track(&mut self, window_id: WindowId, forward: bool, offset: f64) {
        let was_playing = self.audio.state() == AudioPlaybackState::Playing;
        let advanced = if forward {
            self.playlist.next_manual().is_some()
        } else {
            self.playlist.prev_manual().is_some()
        };
        if !advanced {
            // Дальше плейлиста некуда: NEXT в конце списка доводит текущий
            // трек до конца (дальше сработает обычный обработчик окончания),
            // PREV в начале просто упирается в нулевую позицию. Автоповтор
            // снимаем: иначе после остановки на конце трека удержание
            // продолжило бы шагать уже от нулевой позиции.
            if let Some(hold) = self.hold.as_mut() {
                hold.next = None;
            }
            let position = self.audio.position_secs();
            let duration = self.audio.duration_secs();
            if forward && position < duration {
                self.seek_hold_to(window_id, duration, duration);
            } else if !forward && position > 0.0 {
                self.seek_hold_to(window_id, 0.0, duration);
            }
            return;
        }

        let index = self.playlist.current_index().unwrap_or(0);
        self.last_track_change = Instant::now();
        // Вперёд перелёт за конец становится позицией от начала нового трека.
        // Назад такая же недостача отмеряется от конца предыдущего: движение
        // продолжается в ту же сторону, а не начинается с его начала.
        let local = if forward {
            offset
        } else {
            let duration = self
                .playlist
                .entries()
                .get(index)
                .map(|entry| entry.duration_secs)
                .unwrap_or(0.0);
            (duration - offset).max(0.0)
        };
        self.open_entry(index, was_playing);
        // `Open` уже отправлен, `Seek` встанет в очередь за ним и применится
        // к новому файлу; табло обновится по часам после открытия.
        if local > 0.0 {
            self.audio.seek_secs(local);
            self.video.seek(local);
            self.last_seek = Instant::now();
            self.sync_smtc_position();
        }
        if let Some(state) = self.state_mut(window_id) {
            state.window.request_redraw();
        }
    }

    /// Перемотка на `delta` секунд (стрелки в полноэкранном видео).
    ///
    /// Полноэкранное окно — отдельное, поэтому обычные клавиши главного окна
    /// до него не доходят; здесь тот же путь: аудио и видео переставляются
    /// вместе, а шкала главного окна обновляется сразу.
    pub(crate) fn seek_by(&mut self, delta: f64) {
        if !self.is_power_on() || !self.audio.has_track() {
            return;
        }
        let duration = self.audio.duration_secs();
        if duration <= 0.0 {
            return;
        }
        let target = (self.audio.position_secs() + delta).clamp(0.0, duration);
        self.audio.seek_secs(target);
        self.video.seek(target);
        self.last_seek = Instant::now();
        if let Some(main) = self.main_mut() {
            main.renderer.set_seek_from_audio(target, duration);
            main.window.request_redraw();
        }
        self.sync_smtc_position();
    }

    /// Перемотка в абсолютную позицию (полоса перемотки системного оверлея).
    pub(crate) fn seek_to(&mut self, target: f64) {
        if !self.is_power_on() || !self.audio.has_track() {
            return;
        }
        let duration = self.audio.duration_secs();
        if duration <= 0.0 {
            return;
        }
        let target = target.clamp(0.0, duration);
        self.audio.seek_secs(target);
        self.video.seek(target);
        self.last_seek = Instant::now();
        if let Some(main) = self.main_mut() {
            main.renderer.set_seek_from_audio(target, duration);
            main.window.request_redraw();
        }
        self.sync_smtc_position();
    }

    /// Передаёт текущую позицию в системный оверлей (SMTC).
    pub(crate) fn sync_smtc_position(&mut self) {
        if let Some(smtc) = self.smtc.as_mut() {
            smtc.update_position(self.audio.position_secs(), self.audio.duration_secs());
        }
    }

    pub(crate) fn eject_file(&mut self) {
        // В окне «Открытие» можно выделить несколько треков (Ctrl/Shift):
        // первый сразу загружается в «деку», остальные добавляются в плейлист.
        // Воспроизведение не запускается — звук появляется по кнопке Play при
        // включённом приборе, но играет уже новый файл, а не прежний.
        self.pick_files_async(FileIntent::LoadFirst);
    }

    /// Стартовая папка для системных диалогов.
    ///
    /// Без явного `set_directory` Windows открывает проводник в последней
    /// папке, запомненной системой, — из-за этого «Добавить треки» могло
    /// открыться в случайном пустом каталоге. Выбираем по порядку:
    /// последняя папка этой сессии, папка текущего трека, папка первого
    /// трека плейлиста, стандартная папка «Музыка».
    pub(crate) fn dialog_start_dir(&self) -> Option<PathBuf> {
        if let Some(dir) = &self.dialog_dir
            && dir.is_dir()
        {
            return Some(dir.clone());
        }
        if let Some(dir) = self
            .audio
            .current_path()
            .and_then(|path| path.parent().map(Path::to_path_buf))
            && dir.is_dir()
        {
            return Some(dir);
        }
        if let Some(dir) = self
            .playlist
            .entries()
            .first()
            .and_then(|entry| entry.path.parent().map(Path::to_path_buf))
            && dir.is_dir()
        {
            return Some(dir);
        }
        music_folder()
    }

    /// Запоминает папку, из которой пользователь только что выбирал файлы.
    pub(crate) fn remember_dialog_dir(&mut self, path: &Path) {
        let dir = if path.is_dir() {
            path.to_path_buf()
        } else {
            match path.parent() {
                Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
                _ => return,
            }
        };
        if dir.is_dir() {
            self.dialog_dir = Some(dir);
        }
    }

    /// Открывает системное окно выбора папок с музыкой.
    ///
    /// Пользователь может отметить несколько каталогов; после подтверждения
    /// каждый из них рекурсивно сканируется на поддерживаемые аудиофайлы и
    /// найденные треки добавляются в плейлист.
    pub(crate) fn pick_folders_async(&mut self) {
        if self.dialog_open {
            log::info!("Folder dialog is already open, ignoring request");
            return;
        }
        self.dialog_open = true;
        let start_dir = self.dialog_start_dir();
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let mut dialog = rfd::FileDialog::new().set_title("Add music folders");
            if let Some(dir) = start_dir {
                dialog = dialog.set_directory(dir);
            }
            let picked = dialog.pick_folders();
            let event = match picked {
                Some(paths) => AppEvent::FilesChosen {
                    paths,
                    intent: FileIntent::AddOnly,
                },
                None => AppEvent::DialogClosed,
            };
            if proxy.send_event(event).is_err() {
                log::warn!("Failed to send folder dialog result: event loop is closed");
            }
        });
    }

    /// Открывает диалог выбора сохранённого плейлиста (M3U/M3U8).
    pub(crate) fn load_playlist_async(&mut self) {
        if self.dialog_open {
            log::info!("Playlist dialog is already open, ignoring request");
            return;
        }
        self.dialog_open = true;
        let start_dir = self.dialog_start_dir();
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let mut dialog = rfd::FileDialog::new()
                .set_title("Add saved playlist")
                .add_filter("Playlist", &["m3u", "m3u8"]);
            if let Some(dir) = start_dir {
                dialog = dialog.set_directory(dir);
            }
            let picked = dialog.pick_file();
            let event = match picked {
                Some(path) => AppEvent::PlaylistChosen(path),
                None => AppEvent::DialogClosed,
            };
            if proxy.send_event(event).is_err() {
                log::warn!("Failed to send playlist dialog result: event loop is closed");
            }
        });
    }

    /// Открывает диалог сохранения текущего плейлиста.
    pub(crate) fn save_playlist_async(&mut self) {
        if self.dialog_open {
            log::info!("Save dialog is already open, ignoring request");
            return;
        }
        if self.playlist.is_empty() {
            log::info!("Playlist is empty, nothing to save");
            return;
        }
        self.dialog_open = true;
        let start_dir = self.dialog_start_dir();
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let mut dialog = rfd::FileDialog::new()
                .set_title("Save playlist as")
                .set_file_name("playlist.m3u8")
                .add_filter("Playlist", &["m3u8", "m3u"]);
            if let Some(dir) = start_dir {
                dialog = dialog.set_directory(dir);
            }
            let picked = dialog.save_file();
            let event = match picked {
                Some(path) => AppEvent::PlaylistSavePath(path),
                None => AppEvent::DialogClosed,
            };
            if proxy.send_event(event).is_err() {
                log::warn!("Failed to send save dialog result: event loop is closed");
            }
        });
    }

    /// Читает M3U/M3U8 и добавляет найденные треки в плейлист.
    pub(crate) fn load_playlist_file(&mut self, path: &Path) {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) => {
                log::warn!("Failed to read playlist {}: {error}", path.display());
                return;
            }
        };
        let text = String::from_utf8_lossy(&bytes);
        let base = path.parent().unwrap_or_else(|| Path::new(""));
        let mut paths = Vec::new();
        for line in text.lines() {
            let line = line.trim().trim_start_matches('\u{feff}');
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let entry = PathBuf::from(line);
            let entry = if entry.is_absolute() {
                entry
            } else {
                base.join(entry)
            };
            if entry.is_file() {
                paths.push(entry);
            } else {
                log::warn!(
                    "Playlist {}: track not found: {}",
                    path.display(),
                    entry.display()
                );
            }
        }
        if paths.is_empty() {
            log::info!("Playlist {} contained no playable tracks", path.display());
            return;
        }
        log::info!(
            "Playlist {}: adding {} track(s)",
            path.display(),
            paths.len()
        );
        self.add_paths(&paths, FileIntent::AddOnly);
    }

    /// Сохраняет текущий плейлист в формате M3U8.
    pub(crate) fn save_playlist_file(&self, path: &Path) {
        let mut target = path.to_path_buf();
        if target.extension().is_none() {
            target.set_extension("m3u8");
        }
        let mut text = String::from("#EXTM3U\n");
        for entry in self.playlist.entries() {
            text.push_str(&format!(
                "#EXTINF:{:.0},{}\n{}\n",
                entry.duration_secs,
                entry.display_title(),
                entry.path.display()
            ));
        }
        match std::fs::write(&target, text) {
            Ok(()) => log::info!(
                "Playlist saved: {} ({} track(s))",
                target.display(),
                self.playlist.len()
            ),
            Err(error) => log::warn!("Failed to save playlist {}: {error}", target.display()),
        }
    }

    /// Открывает системный диалог выбора файлов в фоновом потоке.
    ///
    /// Раньше диалог вызывался синхронно на потоке event loop: пока он был
    /// открыт, окно не перерисовывалось и не закрывалось (плеер «зависал»).
    /// Теперь результат приходит событием [`AppEvent`], а цикл событий
    /// продолжает работать.
    pub(crate) fn pick_files_async(&mut self, intent: FileIntent) {
        if self.dialog_open {
            log::info!("File dialog is already open, ignoring request");
            return;
        }
        self.dialog_open = true;
        let start_dir = self.dialog_start_dir();
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let mut dialog = rfd::FileDialog::new().add_filter("Media files", MEDIA_EXTENSIONS);
            if let Some(dir) = start_dir {
                dialog = dialog.set_directory(dir);
            }
            let picked = dialog.pick_files();
            let event = match picked {
                Some(paths) => AppEvent::FilesChosen { paths, intent },
                None => AppEvent::DialogClosed,
            };
            if proxy.send_event(event).is_err() {
                log::warn!("Failed to send file dialog result: event loop is closed");
            }
        });
    }

    /// Ставит пути в очередь фонового добавления.
    pub(crate) fn add_paths(&mut self, paths: &[PathBuf], intent: FileIntent) {
        self.add_paths_from(paths, intent, false);
    }

    /// То же, что [`Self::add_paths`], но помечает партию как пришедшую
    /// перетаскиванием: когда она станет первым содержимым плейлиста,
    /// транспорт «Ноты» останавливается (крутившаяся пустая лента).
    pub(crate) fn add_paths_from(
        &mut self,
        paths: &[PathBuf],
        intent: FileIntent,
        from_drop: bool,
    ) {
        if paths.is_empty() {
            return;
        }
        let count = paths.len();
        self.begin_background_add();
        spawn_track_loader(paths.to_vec(), intent, from_drop, None, self.proxy.clone());
        log::info!("Adding {count} path(s) in background");
    }

    /// Восстанавливает плейлист прошлой сессии в фоновом потоке.
    pub(crate) fn restore_session_tracks(
        &mut self,
        tracks: Vec<PathBuf>,
        current: Option<PathBuf>,
        position_secs: f64,
    ) {
        if tracks.is_empty() {
            return;
        }
        let count = tracks.len();
        self.begin_background_add();
        spawn_track_loader(
            tracks,
            FileIntent::AddOnly,
            false,
            Some(RestoreSelection {
                current,
                position_secs,
            }),
            self.proxy.clone(),
        );
        log::info!("Restoring {count} track(s) from session in background");
    }

    /// Общий учёт фоновой задачи: счётчик и строка статуса библиотеки.
    fn begin_background_add(&mut self) {
        self.add_pending += 1;
        self.add_done = 0;
        self.add_total = 0;
        self.update_library_status();
    }

    /// Применяет готовые записи, прочитанные в фоновом потоке.
    ///
    /// Новые строки только появляются в списке: текущий трек в «деке» не
    /// меняется и звук не включается. Исключения — пустой плейлист (первому
    /// добавленному треку нужно быть готовым к Play), открытие через
    /// EJECT/OPEN (`FileIntent::LoadFirst`) и восстановление сессии.
    pub(crate) fn apply_prepared_tracks(
        &mut self,
        entries: Vec<PlaylistEntry>,
        intent: FileIntent,
        from_drop: bool,
        restore: Option<RestoreSelection>,
    ) {
        self.add_pending = self.add_pending.saturating_sub(1);
        if entries.is_empty() {
            log::info!("Background add finished: no playable tracks");
            self.update_library_status();
            return;
        }
        let was_empty = self.playlist.is_empty();
        let indices = self.playlist.append_entries(entries);
        let Some(&first) = indices.first() else {
            self.update_library_status();
            return;
        };
        if let Some(restore) = restore {
            self.restore_selection(restore, first);
            self.update_library_status();
            return;
        }
        // EJECT/OPEN загружает выбранный трек в «деку»: иначе там оставался
        // прежний файл и Play запускал его вместо только что открытого.
        if intent == FileIntent::LoadFirst || was_empty {
            // Список был пуст: первый добавленный трек становится текущим и
            // загружается (но не играет), Play запустит именно его.
            self.open_entry(first, false);
        } else {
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
        // Перетаскивание в пустой плейлист останавливает «Ноту», крутившую
        // пустую ленту: трек появился, но в деку не заправляется.
        if from_drop && was_empty {
            self.stop_nota_transport();
        }
        log::info!("Background add finished: {} track(s)", indices.len());
        self.update_library_status();
    }

    /// Загружает восстановленный текущий трек и ставит сохранённую позицию.
    fn restore_selection(&mut self, restore: RestoreSelection, fallback: usize) {
        // Ищем по пути, а не по сохранённому индексу: часть файлов могла
        // исчезнуть, и индексы успешных записей сместились.
        let index = restore
            .current
            .as_ref()
            .and_then(|path| {
                self.playlist
                    .entries()
                    .iter()
                    .position(|entry| &entry.path == path)
            })
            .unwrap_or(fallback);
        let duration = self
            .playlist
            .entries()
            .get(index)
            .map(|entry| entry.duration_secs)
            .unwrap_or(0.0);
        self.open_entry(index, false);
        if restore.position_secs > 0.0 {
            let position = if duration > 0.0 {
                restore.position_secs.min(duration - 0.5).max(0.0)
            } else {
                restore.position_secs
            };
            self.audio.seek_secs(position);
            self.video.seek(position);
        }
        if let Some(state) = self
            .states
            .iter_mut()
            .find(|state| state.kind == WindowKind::Playlist)
        {
            state.renderer.select_row(index);
        }
        log::info!(
            "Session restored: track {index} at {:.1}s",
            restore.position_secs
        );
    }

    pub(crate) fn remove_selected(&mut self) {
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
        self.playlist.remove_many(&indices);
        if self.playlist.is_empty() {
            // Плейлист пуст: гасим звук и полностью очищаем экран, иначе
            // бегущая строка продолжает показывать удалённый трек.
            self.audio.unload();
            self.clear_track_ui();
        } else {
            // Если текущий трек был удалён (или его больше нет в списке),
            // загружаем оставшийся, но не запускаем его.
            let current_path = self.audio.current_path();
            let still_present = current_path.as_ref().is_some_and(|path| {
                self.playlist
                    .entries()
                    .iter()
                    .any(|entry| &entry.path == path)
            });
            if !still_present {
                self.audio.stop();
                let index = self.playlist.current_index().unwrap_or(0);
                self.open_entry(index, false);
            }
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

    /// Полностью очищает плейлист по кнопке CLEAR: убирает все треки,
    /// останавливает и выгружает текущий звук, гасит экран текущего трека.
    pub(crate) fn clear_playlist(&mut self) {
        if self.playlist.is_empty() {
            return;
        }
        self.playlist.clear();
        self.audio.unload();
        self.clear_track_ui();
        self.sync_playlist_ui();
        if let Some(state) = self
            .states
            .iter_mut()
            .find(|state| state.kind == WindowKind::Playlist)
        {
            state.renderer.set_playlist_selection(Vec::new());
            state.window.request_redraw();
        }
        self.set_playback_ui();
        log::info!("Playlist cleared");
    }

    pub(crate) fn toggle_shuffle(&mut self) {
        let next = !self.playlist.shuffle();
        self.playlist.set_shuffle(next);
        // Подсветка кнопки RANDOM должна показывать реальное состояние
        // случайного порядка, поэтому флаг пробрасываем во все окна.
        for state in &mut self.states {
            state.renderer.set_shuffle(next);
            state.window.request_redraw();
        }
        if let Some(smtc) = self.smtc.as_mut() {
            smtc.set_shuffle(next);
        }
        log::info!("Shuffle: {}", if next { "on" } else { "off" });
    }

    pub(crate) fn cycle_repeat(&mut self) {
        let mode = self.playlist.repeat().cycle();
        self.playlist.set_repeat(mode);
        if let Some(smtc) = self.smtc.as_mut() {
            smtc.set_repeat(mode);
        }
        log::info!("Repeat: {mode:?}");
    }

    pub(crate) fn sync_playlist_ui(&mut self) {
        let rows: Vec<PlaylistRow> = self
            .playlist
            .entries()
            .iter()
            .map(|entry| PlaylistRow {
                title: entry.display_title(),
                duration_secs: entry.duration_secs,
                detail: None,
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

    pub(crate) fn sync_track_ui(&mut self) {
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
            main.renderer
                .set_tone_from_audio(bass as f64, treble as f64);
        }
        if let Some(state) = self
            .states
            .iter_mut()
            .find(|state| state.kind == WindowKind::Playlist)
        {
            state.renderer.set_playlist_position(position);
        }
        // Системный оверлей Windows: заголовок берём из тегов, а если их нет —
        // из строки «Исполнитель - Название» или имени файла. Пустая «дека»
        // очищает оверлей, чтобы там не висел прошлый трек.
        if let Some(smtc) = self.smtc.as_mut() {
            if self.audio.has_track() {
                // У видео и файлов без тегов `TrackInfo` пуст: в оверлее
                // показываем имя файла, а не «unknown».
                let path_title = self.audio.current_path().and_then(|path| {
                    path.file_stem()
                        .and_then(|stem| stem.to_str())
                        .map(str::to_owned)
                });
                let media_title = info
                    .title
                    .as_deref()
                    .filter(|value| !value.is_empty())
                    .or(path_title.as_deref())
                    .unwrap_or(title.as_str());
                let media_artist = info.artist.as_deref().filter(|value| !value.is_empty());
                let media_duration = if duration > 0.0 {
                    duration
                } else {
                    info.duration_secs
                };
                smtc.update_track(media_title, media_artist, media_duration);
            } else {
                smtc.clear();
            }
        }
        self.sync_kassette_title(&title);
        // Этикетка «винила» — только реальное название: без загруженного
        // трека `display_title()` вернул бы заглушку «unknown».
        let vinyl_title = if self.audio.has_track() {
            title.as_str()
        } else {
            ""
        };
        self.sync_vinyl_title(vinyl_title);
    }

    /// Полностью очищает отображение текущего трека (бегущая строка, формат,
    /// время, этикетка кассеты), когда воспроизводить больше нечего.
    pub(crate) fn clear_track_ui(&mut self) {
        if let Some(main) = self.main_mut() {
            main.renderer.set_ticker_text("");
            main.renderer.set_track_info("", 0, 0, 0);
            main.renderer.set_seek_from_audio(0.0, 0.0);
        }
        for state in &mut self.states {
            if state.kind == WindowKind::Playlist {
                state.renderer.set_playlist_position(0.0);
            }
        }
        if let Some(smtc) = self.smtc.as_mut() {
            smtc.clear();
        }
        self.sync_kassette_title("");
        self.sync_vinyl_title("");
    }

    /// Обновляет название трека на этикетке кассеты. Если трек сменился,
    /// визуализация кассеты выбирается случайно, а окно подгоняется под
    /// пропорции нового скина.
    pub(crate) fn sync_kassette_title(&mut self, title: &str) {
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

    pub(crate) fn set_playback_ui(&mut self) -> bool {
        let audio_state = self.audio.state();
        let state = match audio_state {
            AudioPlaybackState::Playing => wp_ui::PlaybackState::Playing,
            AudioPlaybackState::Paused => wp_ui::PlaybackState::Paused,
            AudioPlaybackState::Stopped => wp_ui::PlaybackState::Stopped,
        };
        let mut changed = false;
        for window in &mut self.states {
            if window.renderer.set_playback(state) {
                changed = true;
            }
        }
        if state == wp_ui::PlaybackState::Stopped {
            let duration = self.audio.duration_secs();
            if let Some(main) = self.main_mut()
                && main.renderer.set_seek_from_audio(0.0, duration)
            {
                changed = true;
            }
        }
        // Статус и позиция уходят в системный оверлей на каждом тике часов;
        // внутри SMTC есть троттлинг, поэтому лишних вызовов WinRT нет.
        if let Some(smtc) = self.smtc.as_mut() {
            smtc.set_status(audio_state);
            smtc.update_position(self.audio.position_secs(), self.audio.duration_secs());
        }
        changed
    }

    /// Автоматический переход после окончания трека (repeat/shuffle).
    pub(crate) fn handle_track_end(&mut self) {
        // Во время перемотки «Ноты» трек специально открыт на паузе, и
        // пересечение конца файла не должно переключать плейлист.
        if self.nota_rewind.is_some() {
            return;
        }
        // Во время скретча «винила» пластинка в руке: конец файла не должен
        // переключать плейлист — рука может держать её у самого конца дорожки
        // (позиция ограничена с запасом), а автопереход случится после
        // отпускания пластинки.
        if self.vinyl_scratch.is_some() {
            return;
        }
        // Переключение уже начато, но дека ещё доигрывает прошлый файл.
        // Его «конец» не должен запускать второй автопереход: иначе удержание
        // NEXT на границе трека перепрыгивало бы сразу через один трек.
        if !self.deck_on_current_track() {
            return;
        }
        if !self.is_power_on() || !self.audio.finished() {
            return;
        }
        log::info!("Track ended, handling repeat/shuffle");
        // Обработанный стем-трек закончился: «Нота» жмёт Stop — защёлка
        // транспорта отщёлкивается со щелчком, механика опускается. Стем
        // на следующий трек не переносится: плейлист идёт обычным миксом.
        if self.audio.stem_mode() != StemMode::Mix {
            log::info!("Stem: track ended, stopping nota transport");
            self.stem_holds_playback = false;
            self.stem_paused_deck = false;
            self.audio.set_stem_mode(StemMode::Mix);
            self.stop_nota_transport();
        }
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

    pub(crate) fn process_dropped_files(&mut self, now: Instant) {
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
        // Перетаскивание только добавляет треки в плейлист: ни автозапуска, ни
        // подмены текущего трека в «деке» нет. Магнитофон «Нота» не исключение:
        // брошенный на него файл просто пополняет список, ленту в деку кладёт
        // пользователь (EJECT/OPEN или выбор строки). Остановку пустой ленты
        // делает `apply_prepared_tracks`, когда партия реально появится.
        self.add_paths_from(&paths, FileIntent::AddOnly, true);
    }
}

/// Фоновое чтение метаданных: обход папок + lofty, затем событие в UI.
///
/// Общая точка для обычного добавления и восстановления сессии: тяжёлая
/// работа всегда уходит с потока цикла событий, а результат приходит
/// `AppEvent::TracksPrepared`.
fn spawn_track_loader(
    paths: Vec<PathBuf>,
    intent: FileIntent,
    from_drop: bool,
    restore: Option<RestoreSelection>,
    proxy: EventLoopProxy<AppEvent>,
) {
    std::thread::spawn(move || {
        // Обход папок и чтение тегов lofty — тяжёлая часть: выполняем её
        // вне цикла событий, чтобы окно продолжало перерисовываться и
        // закрываться даже на большой папке.
        let files = expand_media_paths(&paths);
        let total = files.len();
        let mut entries = Vec::with_capacity(total);
        for (index, file) in files.iter().enumerate() {
            match PlaylistEntry::from_path(file) {
                Ok(entry) => entries.push(entry),
                Err(error) => log::warn!("Skipping {}: {error:#}", file.display()),
            }
            // Прогресс шлём порциями: событие на каждый файл забило бы
            // очередь цикла при добавлении тысяч треков.
            if total > 0 && ((index + 1) % 16 == 0 || index + 1 == total) {
                let event = AppEvent::TracksAddProgress {
                    done: index + 1,
                    total,
                };
                if proxy.send_event(event).is_err() {
                    return;
                }
            }
        }
        let event = AppEvent::TracksPrepared {
            entries,
            intent,
            from_drop,
            restore,
        };
        if proxy.send_event(event).is_err() {
            log::warn!("Failed to send prepared tracks: event loop is closed");
        }
    });
}
