//! Обработчики winit: события окна, тики и пользовательские события.

use super::*;

/// Оценка остатка сепарации в секундах по прогрессу demix (`0.10..0.97`)
/// и времени, прошедшему с начала demix. `None` — достоверной оценки ещё
/// нет (загрузка модели, декодирование, запись кэша).
pub(crate) fn stem_remaining_estimate(elapsed_secs: f32, progress: f32) -> Option<f32> {
    if progress <= 0.11 {
        return None;
    }
    let done = (progress - 0.10).max(1e-4);
    let remaining = (0.97 - progress).max(0.0);
    Some((elapsed_secs * remaining / done).clamp(0.0, 999.0))
}

impl ApplicationHandler<AppEvent> for App {
    /// Результат диалога выбора файлов, пришедший из фонового потока.
    fn user_event(&mut self, _event_loop: &ActiveEventLoop, event: AppEvent) {
        match event {
            AppEvent::FilesChosen { paths, intent } => {
                self.dialog_open = false;
                log::info!("File dialog: {} path(s) chosen", paths.len());
                if let Some(first) = paths.first() {
                    self.remember_dialog_dir(first);
                }
                self.add_paths(&paths, intent);
                for state in &self.states {
                    state.window.request_redraw();
                }
            }
            AppEvent::PlaylistChosen(path) => {
                self.dialog_open = false;
                log::info!("Playlist dialog: {} chosen", path.display());
                self.remember_dialog_dir(&path);
                self.load_playlist_file(&path);
                for state in &self.states {
                    state.window.request_redraw();
                }
            }
            AppEvent::PlaylistSavePath(path) => {
                self.dialog_open = false;
                log::info!("Save dialog: {} chosen", path.display());
                self.remember_dialog_dir(&path);
                self.save_playlist_file(&path);
            }
            AppEvent::LibraryScanProgress { found, scanned } => {
                self.library_found = found;
                self.library_scanned = scanned;
                self.update_library_status();
            }
            AppEvent::LibraryScanDone { folders } => {
                self.library_scanning = false;
                self.library_found = folders.len();
                log::info!("Library scan done: {} folder(s)", folders.len());
                self.library = folders;
                save_library_cache(&self.library);
                self.sync_library_ui();
            }
            AppEvent::TracksAddProgress { done, total } => {
                self.add_done = done;
                self.add_total = total;
                self.update_library_status();
            }
            AppEvent::TracksPrepared {
                entries,
                intent,
                from_drop,
                restore,
            } => {
                self.apply_prepared_tracks(entries, intent, from_drop, restore);
                for state in &self.states {
                    state.window.request_redraw();
                }
            }
            AppEvent::DialogClosed => {
                self.dialog_open = false;
                log::info!("File dialog closed without selection");
            }
            AppEvent::MediaControl(command) => {
                log::info!("SMTC: {command:?}");
                match command {
                    // Play запускает текущий трек; Pause только ставит на
                    // паузу и не начинает воспроизведение с нуля.
                    MediaControl::Play => self.play_current(),
                    MediaControl::Pause => {
                        if self.audio.state() == AudioPlaybackState::Playing {
                            self.toggle_pause();
                        }
                    }
                    MediaControl::Stop => self.stop_playback(),
                    MediaControl::Next => self.next_track(),
                    MediaControl::Previous => self.previous_track(),
                    MediaControl::Seek(position) => self.seek_to(position),
                }
                for state in &self.states {
                    state.window.request_redraw();
                }
            }
        }
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if !self.states.is_empty() {
            return;
        }
        // При старте создаём главное окно, а сразу после него открываем
        // плейлист — плеер должен запускаться уже сложенным «стопкой».
        // Кассета по-прежнему инициализируется лениво.
        match create_state(event_loop, &self.gpu, WindowKind::Main) {
            Ok(mut state) => {
                if let Err(error) = state.render_frame() {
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
        // Системный оверлей Windows привязывается к HWND главного окна.
        // Недоступность WinRT/SMTC не фатальна: плеер просто работает без
        // мультимедийных клавиш и оверлея.
        self.smtc = self
            .states
            .iter()
            .find(|state| state.kind == WindowKind::Main)
            .and_then(|state| window_hwnd(&state.window))
            .and_then(|hwnd| Smtc::new(hwnd, self.proxy.clone()));
        if let Some(smtc) = self.smtc.as_mut() {
            // Восстановленные из сессии RANDOM/REPEAT должны сразу совпадать
            // с тем, что показывает оверлей.
            smtc.set_shuffle(self.playlist.shuffle());
            smtc.set_repeat(self.playlist.repeat());
        }
        let now = Instant::now();
        self.next_ticker = now + TICKER_INTERVAL;
        self.next_spectrum = now + SPECTRUM_INTERVAL;
        self.last_spectrum_tick = now;
        self.next_clock = now + CLOCK_INTERVAL;
        self.sync_playlist_ui();
        self.sync_track_ui();
        self.set_playback_ui();
        let startup_paths = std::mem::take(&mut self.startup_paths);
        let restore = self.pending_restore.take();
        // Файл из командной строки открывается с плейлистом: пользователь
        // явно просил показать трек, и прятать список из прошлой сессии
        // здесь неуместно.
        let playlist_visible = if startup_paths.is_empty() {
            restore
                .as_ref()
                .and_then(|session| session.playlist_visible)
                .unwrap_or(true)
        } else {
            true
        };
        if !startup_paths.is_empty() {
            // Явно открытые файлы важнее прошлой сессии: не смешиваем их со
            // старым плейлистом, чтобы «Открыть с помощью» давало ровно файл.
            // Первый трек загрузится в «деку» по правилу `was_empty` в
            // `apply_prepared_tracks`.
            self.add_paths(&startup_paths, FileIntent::AddOnly);
        } else if let Some(session) = restore
            && !session.tracks.is_empty()
        {
            self.restore_session_tracks(session.tracks, session.current, session.position_secs);
        }
        // Подсветка RANDOM должна соответствовать восстановленному режиму ещё
        // до первого клика.
        let shuffle = self.playlist.shuffle();
        for state in &mut self.states {
            state.renderer.set_shuffle(shuffle);
        }
        if playlist_visible {
            // Открываем плейлист под главным окном и центрируем всю группу.
            self.toggle_window(event_loop, WindowKind::Playlist);
        }
        self.arrange_startup_windows(event_loop);
        event_loop.set_control_flow(ControlFlow::WaitUntil(self.next_spectrum));
    }

    /// Сохраняет сессию перед выходом (закрытие окна, `event_loop.exit()`).
    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        self.save_session();
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        let mut redraw = false;

        self.process_dropped_files(now);
        // Катушки «Ноты» и пластинка «винила» рисуются только при непустом
        // плейлисте: состояние сверяется здесь, чтобы не расходиться с любым
        // способом его правки.
        self.sync_nota_tracks();
        self.sync_vinyl_tracks();
        self.handle_track_end();
        // Скретч «винила»: досылка позиции в аудиодвижок (при движении руки
        // или при столле) и проверка предусловий захвата. Идём после
        // `handle_track_end`: если трек кончился, игла уже снята с диска —
        // пластинка отпускается на этом же тике.
        self.tick_vinyl_scratch(now);
        self.tick_vinyl_dj_scratch(now);
        if self.poll_recording_result() {
            redraw = true;
        }
        if self.poll_stem_export_result() {
            redraw = true;
        }
        // Изменение размера применяется с троттлингом: доводим его до
        // последнего положения курсора, пока мышь ещё удерживается.
        let resizing = self.flush_window_resize();
        if resizing {
            // Мышь могла замереть на месте: `WM_PAINT` приходит только при
            // изменении размера окна, поэтому досылаем запрос кадра, когда
            // интервал [`RESIZE_FRAME`] истёк.
            for index in 0..self.states.len() {
                if self.states[index].resize.is_some() {
                    self.request_resize_frame(index);
                }
            }
        }
        // Отпускание мыши могло не дойти до окна (потеря фокуса посреди
        // ресайза): доделываем пересборку надписей, как только перетаскивание
        // перестало быть активным.
        for state in &mut self.states {
            if state.resize.is_none() && state.renderer.needs_text_rebake() {
                state.renderer.finalize_resize();
                state.window.request_redraw();
            }
        }

        // Анимация питания: пока прибор разгорается или гаснет, продвигаем
        // переход и просим следующий кадр, пока он не завершится.
        let power_dt = now
            .saturating_duration_since(self.last_power_tick)
            .as_secs_f32();
        self.last_power_tick = now;
        let mut power_busy = false;
        let mut power_settled = None;
        for state in &mut self.states {
            if state.kind == WindowKind::Main && state.renderer.power_animating() {
                state.renderer.advance_power(power_dt);
                power_busy = true;
                if !state.renderer.power_animating() {
                    power_settled = Some(state.renderer.power_state());
                }
            }
        }
        if power_busy {
            redraw = true;
        }
        if let Some(power) = power_settled {
            // Анимация питания закончилась: магнитофон узнаёт об этом первым,
            // чтобы подхватить ленту ровно в момент, когда прибор включился.
            // «Винил» вешает тонарм на защёлку и гасит лампу ON/OFF.
            self.sync_nota_power(power == PowerState::On);
            self.sync_vinyl_power(power == PowerState::On);
            if power == PowerState::On {
                self.nota_on_power_up();
            }
        }

        // Оверлей полноэкранного видео: плавное всплывание/скрытие идёт по
        // общим часам, а по истечении таймера управление прячется вместе с
        // курсором. Пока идёт затухание, цикл просыпается на каждый кадр.
        let mut fullscreen_busy = false;
        if self.video_fullscreen.is_some() {
            if let Some(until) = self.fullscreen_controls_until
                && now >= until
            {
                self.hide_fullscreen_controls();
            }
            let dt = now
                .saturating_duration_since(self.last_fullscreen_tick)
                .as_secs_f32()
                .min(FULLSCREEN_CONTROLS_FRAME.as_secs_f32() * 2.0);
            self.last_fullscreen_tick = now;
            if let Some(fullscreen) = self.video_fullscreen.as_mut()
                && fullscreen.surface.advance_controls(dt)
            {
                fullscreen.window.request_redraw();
                fullscreen_busy = true;
            }
        }

        // Автоповтор удержания кнопки: ступенчатые регуляторы продолжают
        // шагать (VOL/BALANCE/BASS/TREBLE), а NEXT/PREV перематывают трек.
        let mut repeat = None;
        if let Some(hold) = self.hold.as_mut()
            && let Some(next) = hold.next
            && now >= next
        {
            let interval = if HoldRepeat::is_seek(hold.action) {
                SEEK_HOLD_REPEAT
            } else {
                HOLD_REPEAT
            };
            hold.next = Some(now + interval);
            hold.repeated = true;
            repeat = Some((hold.window, hold.action));
        }
        if let Some((window, action)) = repeat {
            if HoldRepeat::is_seek(action) {
                self.seek_hold(window, action);
            } else {
                self.step_control(window, action);
            }
            redraw = true;
        }

        if now >= self.next_ticker {
            // Строку прокручивает только главное окно; короткий заголовок
            // помещается в поле целиком, и тогда перерисовки не нужны.
            let mut scrolled = false;
            for state in &mut self.states {
                if state.renderer.advance_ticker() {
                    scrolled = true;
                }
            }
            if scrolled {
                redraw = true;
            }
            self.next_ticker = now + TICKER_INTERVAL;
        }
        if now >= self.next_spectrum {
            let samples = self.audio.spectrum_samples(2048);
            let (vu_left, vu_right) = self.audio.vu_channels();
            // Во время записи стрелки «Ноты» показывают вход микрофона после
            // регуляторов «ЗАПИСЬ», а не (стоящий на паузе) playback.
            let (nota_vu_left, nota_vu_right) = if self.audio.is_recording() {
                self.audio.record_vu_channels()
            } else {
                (vu_left, vu_right)
            };
            if let Some(main) = self.main_mut()
                && main
                    .renderer
                    .update_audio_spectrum(&samples, vu_left, vu_right)
            {
                redraw = true;
            }
            // Катушки кассеты крутятся только во время воспроизведения,
            // «Ноты» — ещё и в записи; стрелки VU «Ноты» следуют за сигналом.
            let playing = self.audio.state() == AudioPlaybackState::Playing;
            // `dt` берём по фактическому времени, а не по номинальному
            // интервалу: если цикл проснулся позже срока (перетаскивание,
            // тяжёлый кадр), анимация не замедлится. Верхняя граница не даёт
            // катушкам прыгнуть после долгой спячки.
            let dt = now
                .saturating_duration_since(self.last_spectrum_tick)
                .as_secs_f32()
                .min(SPECTRUM_INTERVAL.as_secs_f32() * 2.0);
            self.last_spectrum_tick = now;
            if self.nota_rewind.is_some() && self.tick_nota_rewind(dt) {
                redraw = true;
            }
            // Фоновая сепарация стемов — свойство режима «Ноты»: обработка
            // идёт без звука (дека на паузе), катушки «кассеты» и «Ноты»
            // замирают — рендерер перестаёт грузить GPU кадрами катушек
            // ровно на время, когда их отбирает сепарация, — а счётчик
            // «Ноты» ведёт обратный отсчёт до готовности. Состояние
            // берётся из атомиков AudioDriver, тик 30 мс.
            let status = self.audio.stem_status();
            // Вернувшись на микс, пользователь снова слушает обычный трек:
            // фоновая сепарация может доделываться для кэша, но катушки и
            // счётчик её больше не ждут.
            let stem_preparing =
                status == StemStatus::Preparing && self.audio.stem_mode() != StemMode::Mix;
            let progress = self.audio.stem_progress();
            // Обратный отсчёт в секундах: из пройденной доли и темпа
            // восстанавливается остаток (demix идёт почти линейно, поэтому
            // оценка честная). Прогресс 0.03..0.10 — загрузка модели и
            // декодирование: до начала demix (0.10) оценку не строим, а
            // счётчик ждёт на месте. Дальше demix занимает 0.10..0.97.
            // До первого отчёта прогресса — потолок 999.
            if !stem_preparing || progress < 0.10 {
                self.stem_job_started = None;
            } else if self.stem_job_started.is_none() {
                self.stem_job_started = Some(Instant::now());
            }
            let stem_target = self.stem_job_started.and_then(|started| {
                stem_remaining_estimate(started.elapsed().as_secs_f32(), progress)
            });
            if self.stem_holds_playback {
                if stem_preparing {
                    // Команда `SetStemMode` дошла: пока нейросеть делит
                    // трек, дека стоит на паузе.
                    if !self.stem_paused_deck && self.audio.state() == AudioPlaybackState::Playing {
                        self.audio.pause();
                        self.stem_paused_deck = true;
                        self.set_playback_ui();
                    }
                } else if self.stem_paused_deck {
                    // Обработка закончилась (или упала): источник уже со
                    // стемами — снимаем деку с паузы.
                    self.stem_paused_deck = false;
                    self.stem_holds_playback = false;
                    log::info!("Stem: separation finished, resuming playback");
                    self.play_current();
                    // защёлку транспорта «Ноты» не ждём от часов: катушки
                    // должны ожить в этом же тике.
                    self.set_playback_ui();
                } else if status != StemStatus::Idle {
                    // Тёплый кэш: паузу не ставили, намерение отписано.
                    // `Idle` — команда ещё в очереди, ждём подтверждения.
                    self.stem_holds_playback = false;
                }
            }
            for state in &mut self.states {
                let changed = match state.kind {
                    WindowKind::Kassette => state.renderer.set_stem_preparing(stem_preparing),
                    WindowKind::Nota => state
                        .renderer
                        .set_nota_stem_preparing(stem_preparing, stem_target),
                    _ => false,
                };
                if changed {
                    redraw = true;
                }
            }
            for state in &mut self.states {
                if state.window.is_visible() != Some(true) {
                    continue;
                }
                let changed = match state.kind {
                    WindowKind::Kassette => state.renderer.advance_kassette(dt, playing),
                    WindowKind::Nota => state.renderer.tick_nota(dt, nota_vu_left, nota_vu_right),
                    // Пластинка «винила» крутится под музыку и на паузе, а
                    // тонарм плавно идёт к цели — кадр нужен каждый тик.
                    WindowKind::Vinyl | WindowKind::VinylDj => state.renderer.advance_vinyl(dt),
                    _ => false,
                };
                if changed {
                    redraw = true;
                }
            }
            let stem_counting = self.states.iter().any(|state| {
                state.window.is_visible() == Some(true) && state.renderer.nota_stem_counting()
            });
            // Счётчик подготовки стемов двигается как одометр: 16-мс кадр
            // даёт плавный ход лент, как у скретча «винила».
            self.next_spectrum = now
                + if stem_counting {
                    NOTA_STEM_FRAME
                } else {
                    SPECTRUM_INTERVAL
                };
        }
        // Удержание NEXT/PREV в мини-режиме «винил» ускоряет диск с
        // пластинкой до скорости перемотки; состояние актуально после
        // автоповтора выше и после отпускания кнопки.
        self.sync_vinyl_seek();
        // Запуск «винила» из очереди: как только тонарм коснулся пластинки,
        // начинается звук (и сразу же, если мини-режим уже покинут).
        self.pump_vinyl_pending_start();
        if now >= self.next_clock {
            let position = self.audio.position_secs();
            let duration = self.audio.duration_secs();
            let volume = self.audio.volume();
            let dj_volume = self.audio.dj_volume();
            let balance = self.audio.balance();
            // Часы идут 4 раза в секунду: пока трек играет, обновляется
            // позиция и стрелка seek, а на паузе показания не меняются.
            // Кадр просим только при реальном изменении табло.
            let mut clock_changed = false;
            if let Some(main) = self.main_mut() {
                clock_changed |= main.renderer.set_seek_from_audio(position, duration);
                clock_changed |= main.renderer.set_mix_from_audio(volume, balance);
                // Двоеточия времени мигают по тем же часам: 250-мс тик даёт
                // ровную смену фазы раз в полсекунды без отдельного таймера.
                clock_changed |= main
                    .renderer
                    .advance_lcd_blink(CLOCK_INTERVAL.as_secs_f32());
            }
            // Часы на панели времени плейлиста идут синхронно с аудио.
            for state in &mut self.states {
                if state.kind == WindowKind::Playlist
                    && state.renderer.set_playlist_position(position)
                {
                    clock_changed = true;
                }
                // Бегунки «винила» едут по шкале за своими уровнями из
                // аудиодвижка: основной — за громкостью трека (её меняют
                // главное окно и клавиатура), DJ — за своей громкостью «вжуха».
                if state.kind == WindowKind::Vinyl && state.renderer.set_vinyl_volume(volume) {
                    clock_changed = true;
                }
                if state.kind == WindowKind::VinylDj && state.renderer.set_vinyl_volume(dj_volume) {
                    clock_changed = true;
                }
            }
            // Обратная синхронизация тембра: значения могут меняться из
            // аудиопотока/клавиатуры — UI должен видеть актуальные ручки.
            clock_changed |= self.sync_audio_to_ui();
            // Обновляем playback state (Playing/Paused/Stopped) — без этого
            // UI-индикаторы (Play/Pause, VU‑метр) не реагируют на асинхронные
            // смены состояния аудиопотока.
            clock_changed |= self.set_playback_ui();
            if clock_changed {
                redraw = true;
            }
            // Таймеры оверлея полноэкранного видео идут по тем же часам.
            if self.video_fullscreen.is_some() {
                self.sync_fullscreen_controls();
            }
            self.next_clock = now + CLOCK_INTERVAL;
        }
        if now >= self.next_video {
            if self.refresh_video() {
                redraw = true;
            }
            // Следующий показ — не по фиксированной сетке, а к моменту, когда
            // следующий кадр станет актуальным. Для 59,94 fps это 16,68 мс:
            // шаг 16 мс «бьётся» с ним, очередь то опережает часы, то
            // отстаёт — отсюда рывки. Небольшой запас (3 мс) — на дрожание
            // таймера: `frame_at` допускает кадр за 5 мс до его времени.
            let playing = self.audio.state() == AudioPlaybackState::Playing;
            self.next_video = now
                + if playing {
                    self.video
                        .next_frame_delay()
                        .map(|secs| Duration::from_secs_f64((secs - 0.003).clamp(0.001, 0.040)))
                        .unwrap_or(VIDEO_INTERVAL)
                } else {
                    VIDEO_INTERVAL
                };
        }
        // Регулировка громкости/баланса прячет кадр на секунду: когда пауза
        // истекла, возвращаем последний кадр (текстура всё это время
        // обновлялась декодером).
        if let Some(until) = self.video_peek_until
            && now >= until
        {
            self.video_peek_until = None;
            log::info!("video: peek end, frame restored");
            if let Some(main) = self.main_mut() {
                main.renderer.set_video_suppressed(false);
                main.window.request_redraw();
            }
            redraw = true;
        }
        if redraw {
            for state in &self.states {
                state.window.request_redraw();
            }
        }
        let mut wake = self.next_ticker.min(self.next_clock);
        if self.spectrum_active() {
            // Спектр и стрелки двигаются только при воспроизведении и пока
            // затухают: в тишине тик 30 мс приложению не нужен.
            wake = wake.min(self.next_spectrum);
        }
        if let Some(deadline) = self.drop_deadline {
            wake = wake.min(deadline);
        }
        if let Some(hold) = self.hold.as_ref()
            && let Some(next) = hold.next
        {
            wake = wake.min(next);
        }
        if power_busy {
            wake = wake.min(Instant::now() + POWER_FRAME);
        }
        if let Some(until) = self.video_peek_until {
            // Пока кадр скрыт, будим цикл ровно к моменту возврата.
            wake = wake.min(until);
        }
        if let Some(until) = self.fullscreen_controls_until {
            // Управление прячется ровно к сроку, даже если мышь замерла.
            wake = wake.min(until);
        }
        if fullscreen_busy {
            // Идёт всплывание/затухание оверлея — следующий кадр анимации.
            wake = wake.min(Instant::now() + FULLSCREEN_CONTROLS_FRAME);
        }
        if self.video_live() {
            // Пока открыт файл с видео, кадры забираются 60 раз в секунду:
            // без этого `WaitUntil` спал бы до ближайшего тика часов (250 мс).
            wake = wake.min(self.next_video);
        }
        if resizing {
            // Пока окно тянется за угол, просыпаемся на каждый шаг троттлинга:
            // последнее положение курсора должно примениться без задержки.
            wake = wake.min(Instant::now() + RESIZE_STEP);
        }
        if self.vinyl_scratch.is_some() || self.vinyl_dj_scratch.is_some() {
            // Рука держит пластинку: скорость голоса пересчитывается чаще
            // общего тика индикаторов, даже если курсор на миг замер (тогда
            // скорость должна плавно уйти в ноль).
            wake = wake.min(Instant::now() + VINYL_SCRATCH_FRAME);
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(wake));
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        // Полноэкранное видео — отдельное окно без WindowState: у него свои
        // события (Esc/правый клик закрывают, resize меняет конфиг поверхности).
        if self
            .video_fullscreen
            .as_ref()
            .is_some_and(|fullscreen| fullscreen.window.id() == window_id)
        {
            self.fullscreen_event(event_loop, event);
            return;
        }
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

                // Действия списков, требующие &mut self.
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
                                // Enter — то же, что клик по строке: если трек
                                // играл, выбранный сразу начинает играть.
                                let was_playing = self.audio.state() == AudioPlaybackState::Playing;
                                self.open_entry(index, was_playing);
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
                // Enter в библиотеке добавляет отмеченные папки в плейлист.
                if kind == Some(WindowKind::Library)
                    && matches!(event.logical_key, Key::Named(NamedKey::Enter))
                {
                    self.add_library_selection();
                    return;
                }

                let step = 0.02f32;
                let key = event.logical_key.clone();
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
                        WindowKind::Playlist | WindowKind::Library => {
                            let rows = state.renderer.playlist_row_count();
                            // Шаг PageUp/PageDown — реально видимое число строк:
                            // у растянутого окна их больше, чем константа макета.
                            let page = state.renderer.page_rows().max(1) as i32;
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
                                    state.renderer.scroll_rows(-page);
                                    changed = true;
                                }
                                Key::Named(NamedKey::PageDown) => {
                                    state.renderer.scroll_rows(page);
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
                        // У «винила» есть бегунок громкости: клавиатура шагает
                        // им так же, как в главном окне.
                        WindowKind::Vinyl | WindowKind::VinylDj => match key {
                            Key::Named(NamedKey::ArrowUp) => {
                                state.renderer.nudge_volume(step);
                                changed = true;
                            }
                            Key::Named(NamedKey::ArrowDown) => {
                                state.renderer.nudge_volume(-step);
                                changed = true;
                            }
                            _ => {}
                        },
                        // В мини-режиме нет ползунков: только перетаскивание
                        // окна и изменение размера правым нижним углом.
                        WindowKind::Kassette | WindowKind::Nota => {}
                    }
                    state.window.request_redraw();
                }
                if changed || seek_changed {
                    self.sync_ui_to_audio(window_id, seek_changed);
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                // Скретч «винила»: левая кнопка удерживает пластинку, и её
                // движение ведёт диск и позицию звука. Жест важнее перетаскивания
                // окна, ресайза и подсказок курсора — обрабатываем первыми.
                if self.vinyl_scratch.is_some() {
                    if let Some(state) = self.state_mut(window_id) {
                        state.cursor = position;
                    }
                    self.move_vinyl_scratch(window_id);
                    return;
                }
                if self.vinyl_dj_scratch.is_some() {
                    if let Some(state) = self.state_mut(window_id) {
                        state.cursor = position;
                    }
                    self.move_vinyl_dj_scratch(window_id);
                    return;
                }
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
                    let mut knob_drag = false;
                    let mut vol_drag = false;
                    let mut pitch_drag = false;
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
                        knob_drag = state.renderer.nota_knob_dragging();
                        vol_drag = state.renderer.vinyl_volume_dragging();
                        pitch_drag = state.renderer.vinyl_pitch_dragging();
                    }
                    if redraw && let Some(state) = self.state_mut(window_id) {
                        state.window.request_redraw();
                    }
                    if knob_drag || vol_drag || pitch_drag {
                        // Регулятор «Ноты», бегунок громкости и ручка строуба
                        // «винила» в руке: значения уходят в звук на каждом
                        // движении мыши, иначе они менялись бы только после
                        // отпускания кнопки.
                        self.sync_ui_to_audio(window_id, false);
                    }
                }
            }
            WindowEvent::CursorLeft { .. } => {
                // Пластинка ушла из-под курсора вместе с захватом: скретч
                // заканчивается, позиция закрепляется последним seek'ом.
                if self.vinyl_scratch.is_some() {
                    self.end_vinyl_scratch(true);
                }
                if self.vinyl_dj_scratch.is_some() {
                    self.end_vinyl_dj_scratch();
                }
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
                            // Правый клик по кассете открывает проигрыватель
                            // виниловых дисков.
                            Some(WindowKind::Kassette) => {
                                self.open_vinyl_view(event_loop);
                                return;
                            }
                            // Правый клик по опорному диску открывает «Ноту-202»,
                            // как и раньше. Скретч переехал на удержание левой
                            // кнопки по бороздкам и правый клик не перехватывает.
                            Some(WindowKind::Vinyl) => {
                                let on_platter = self.state_mut(window_id).is_some_and(|state| {
                                    state.renderer.vinyl_platter_at(state.cursor)
                                });
                                if on_platter {
                                    self.open_nota_view(event_loop);
                                }
                                return;
                            }
                            // У DJ-окна нет перехода в «Ноту»: правый клик
                            // просто не обрабатываем.
                            Some(WindowKind::VinylDj) => return,
                            // Возврат к основному интерфейсу — правый клик по
                            // табличке «НОТА» на корпусе магнитофона.
                            Some(WindowKind::Nota) => {
                                let on_logo = self
                                    .state_mut(window_id)
                                    .is_some_and(|state| state.renderer.nota_logo_at(state.cursor));
                                if on_logo {
                                    self.exit_kassette_mode();
                                }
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
                        // Удаление правым кликом работает только в плейлисте:
                        // в библиотеке индексы строк — это папки, а не треки.
                        if kind != Some(WindowKind::Playlist) {
                            return;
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
                    // Скретч «винила»: удержание левой кнопки на кольце бороздок
                    // берёт пластинку в руку — жест важнее перетаскивания окна и
                    // обычных хит-тестов, поэтому проверяем его первым.
                    if self.start_vinyl_scratch(window_id) || self.start_vinyl_dj_scratch(window_id)
                    {
                        self.hold = None;
                        return;
                    }
                    // Двойной клик по видеополю разворачивает видео на весь
                    // экран (и не передаёт клик дальше как обычное нажатие).
                    if self.video_double_click(window_id) {
                        self.open_video_fullscreen(event_loop);
                        return;
                    }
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
                        let titlebar =
                            !is_down && in_zone.is_none() && state.renderer.is_titlebar(cursor);
                        let hold_action = if is_down {
                            state.window.request_redraw();
                            state
                                .renderer
                                .pressed_action()
                                .filter(|action| HoldRepeat::is_holdable(*action))
                        } else {
                            None
                        };
                        (is_down, in_zone, titlebar, hold_action)
                    };
                    let (is_down, in_zone, titlebar, hold_action) = outcome;
                    self.hold = hold_action.map(|action| HoldRepeat {
                        action,
                        window: window_id,
                        next: Some(Instant::now() + HOLD_DELAY),
                        repeated: false,
                    });
                    if is_down {
                        // Состояние нажатия уже отрисовано в pointer_down.
                        // «Нота» и «винил»: щелчок кнопки играем сразу на
                        // нажатии, а не на отпускании — иначе звук опаздывает
                        // за пальцем на всё время удержания. Действие остаётся
                        // за отпусканием.
                        let pressed =
                            self.state_mut(window_id)
                                .and_then(|state| match state.kind {
                                    WindowKind::Nota | WindowKind::Vinyl | WindowKind::VinylDj => {
                                        state
                                            .renderer
                                            .pressed_action()
                                            .map(|action| (state.kind, action))
                                    }
                                    _ => None,
                                });
                        match pressed {
                            Some((WindowKind::Nota, action)) => {
                                self.nota_press_down(window_id, action);
                            }
                            Some((WindowKind::Vinyl, _)) | Some((WindowKind::VinylDj, _)) => {
                                self.play_vinyl_button_sound();
                            }
                            _ => {}
                        }
                    } else if let Some(edge) = in_zone {
                        self.begin_window_resize(window_id, edge);
                    } else if titlebar {
                        self.begin_window_drag(window_id);
                    }
                } else {
                    // Отпущена левая кнопка, державшая пластинку: возвращаем её
                    // мотору; позиция уже догнана тиком, досылаем последнюю.
                    if self.vinyl_scratch.is_some() {
                        self.end_vinyl_scratch(true);
                        return;
                    }
                    if self.vinyl_dj_scratch.is_some() {
                        self.end_vinyl_dj_scratch();
                        return;
                    }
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
                            // Одиночный клик по строке выбирает и загружает трек.
                            // Если музыка уже играла, новый трек сразу продолжает
                            // играть; на паузе/остановке — только загружается.
                            let was_playing = self.audio.state() == AudioPlaybackState::Playing;
                            log::info!(
                                "Playlist: click on track index {index}, loading (autoplay: {was_playing})"
                            );
                            self.open_entry(index, was_playing);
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
                if kind.is_some_and(|kind| kind.is_list())
                    && let Some(state) = self.state_mut(window_id)
                {
                    let rows = if amount > 0.0 { -1 } else { 1 };
                    state.renderer.scroll_rows(rows);
                    state.window.request_redraw();
                }
            }
            WindowEvent::DroppedFile(path) => {
                // Референсный плеер принимает файлы и папки; папки разворачиваются рекурсивно.
                if is_media_path(&path) || path.is_dir() {
                    // Бросок только пополняет плейлист: текущий трек в «деке» не
                    // меняется, звук сам не включается — и на магнитофоне тоже
                    // (см. `process_dropped_files`).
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
            // Окно потеряло фокус посреди удержания пластинки (Alt+Tab):
            // отпускаем руку, чтобы скретч/«вжух» не застряли.
            WindowEvent::Focused(false) => {
                if self.vinyl_scratch.is_some() {
                    self.end_vinyl_scratch(true);
                }
                if self.vinyl_dj_scratch.is_some() {
                    self.end_vinyl_dj_scratch();
                }
            }
            WindowEvent::Resized(event_size) => {
                if let Some(state) = self.state_mut(window_id) {
                    // Размер берём у самого окна, а не из события: winit
                    // присылает `Resized` и для «стартового» размера окна по
                    // умолчанию (`CW_USEDEFAULT`, на 1920×1080 это 1440×759),
                    // к моменту обработки окно уже настоящего размера. По
                    // `event_size` поверхность и оконный регион настраивались
                    // бы под чужой размер, а регион больше окна — это
                    // вернувшиеся чёрные уголки.
                    let actual = state.window.inner_size();
                    let size = if actual.width == 0 || actual.height == 0 {
                        event_size
                    } else {
                        actual
                    };
                    let dpi = state.window.scale_factor();
                    let [base_width, _base_height] = state.base_size;
                    // Масштаб определяем по ширине: высоту плейлиста можно
                    // менять отдельно нижней гранью, не затрагивая ширину.
                    let scale_x = size.width as f64 / (base_width as f64 * dpi);
                    state.scale = scale_x.clamp(SCALE_MIN, SCALE_MAX);
                    let live = state.resize.is_some();
                    if live {
                        // Идёт перетаскивание: пересобираем только раскладку.
                        // Текстовая текстура пересоздаётся один раз в
                        // end_window_resize — иначе на каждый шаг мыши
                        // приходилась бы полная растеризация всех надписей.
                        state.renderer.resize_live(size);
                    } else {
                        state.renderer.resize(size);
                    }
                    // Контур окна пересчитывается вместе с размером: у
                    // плейлиста скошенные углы едут за нижней гранью. Пока
                    // окно тянут, регион задаётся без перерисовки: видимый
                    // результат всё равно даёт ближайший кадр, а
                    // инвалидация всего окна на каждый шаг мыши заставляла бы
                    // DWM перерисовывать его чаще, чем приложение успевает
                    // собрать кадр.
                    if let Some(spans) = state.renderer.window_shape() {
                        apply_window_shape(&state.window, &spans, !live);
                    }
                }
                if let Some(index) = self.state_index(window_id) {
                    self.request_resize_frame(index);
                }
            }
            WindowEvent::RedrawRequested => {
                let Some(index) = self.state_index(window_id) else {
                    return;
                };
                // Пока окно тянут за угол, `WM_PAINT` приходит на каждый
                // `SetWindowPos`, но рисовать полный кадр на каждый шаг нельзя:
                // пересоздание swapchain'а под новый размер, отрисовка и
                // `present` занимают очередь событий, и приложение перестаёт
                // успевать за курсором. Пропущенные кадры система показывает
                // растянутыми — контур окна при этом уже на месте.
                if !self.frame_due(index) {
                    return;
                }
                let state = &mut self.states[index];
                match state.render_frame() {
                    Ok(()) => {}
                    // `Validation` — невалидная текстура swapchain'а: так
                    // отвечает поверхность, когда GPU-устройство снято
                    // драйвером (TDR после тяжёлой сессии DirectML) и ждёт
                    // пересоздания. Лечится тем же resize; без него окно
                    // сыплет кадрами в мёртвую поверхность на каждом тике
                    // (спам в лог + подтормаживание анимации).
                    Err(RenderError::Lost | RenderError::Outdated | RenderError::Validation) => {
                        state.renderer.resize(state.window.inner_size());
                        state.window.request_redraw();
                    }
                }
            }
            _ => {}
        }
    }
}
