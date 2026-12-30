//! «Нота-202»: питание, транспорт, перемотка и звуки клавиш.

use super::*;

impl App {
    /// Обрабатывает нажатие механической клавиши «Ноты».
    ///
    /// `nota_press` меняет защёлки; по его результату здесь звучат эффекты,
    /// а затем аудиодвижок приводится в соответствие с новым состоянием:
    /// Play запускает трек, Prev/Next включают перемотку, Stop и выключение
    /// питания ставят звук на паузу.
    pub(crate) fn handle_nota_action(&mut self, window_id: WindowId, action: ButtonAction) {
        // Щелчок клавиши уже прозвучал в момент нажатия (`nota_press_down`),
        // поэтому при отпускании берём результат защёлок оттуда. Программное
        // нажатие (например, Stop при загрузке ленты) играет звук здесь же.
        let press = match self.nota_pending_press.take() {
            Some((pending_action, press)) if pending_action == action => press,
            _ => {
                // Метка нажатия для замера задержки звукового эффекта (см. `latency`).
                wp_audio::latency::mark_press();
                let Some(state) = self.state_mut(window_id) else {
                    return;
                };
                if state.kind != WindowKind::Nota {
                    return;
                }
                let press = state.renderer.nota_press(action);
                if press.changed {
                    // REC на пустом плейлисте сразу заправляет ленту: силуэт
                    // окна должен расшириться под катушки тем же нажатием.
                    refresh_nota_shape(state);
                }
                self.play_nota_press_sounds(&press);
                press
            }
        };

        // Повторное нажатие уже защёлкнутой клавиши обычно молчит и ничего не
        // меняет. Play — исключение: трек могли загрузить уже после того, как
        // клавиша защёлкнулась (пустой плейлист), и повторное нажатие должно
        // запустить звук.
        let retrigger_play = action == ButtonAction::NotaPlay;
        if !press.changed
            && !press.stop
            && !press.on_powered
            && !press.off_powered
            && !retrigger_play
        {
            return;
        }

        match action {
            ButtonAction::NotaPower => self.nota_apply_power(press.status),
            ButtonAction::NotaPause => self.nota_apply_pause(press.status),
            ButtonAction::NotaSpeed9 | ButtonAction::NotaSpeed19 => {
                self.nota_apply_speed(press.status)
            }
            ButtonAction::NotaNoise => self.nota_apply_noise(window_id),
            ButtonAction::NotaKey(NotaKey::OneFour | NotaKey::ThreeTwo) => {
                self.nota_apply_stem(press.status)
            }
            ButtonAction::NotaKey(NotaKey::ZeroZero) => self.nota_save_stems(),
            ButtonAction::NotaStop
            | ButtonAction::NotaPrev
            | ButtonAction::NotaPlay
            | ButtonAction::NotaNext => self.nota_apply_transport(press.status),
            ButtonAction::NotaRecord => self.nota_apply_record(press.status),
            // Маленькие клавиши — только защёлки и щелчки, звук не трогаем.
            _ => {}
        }
    }

    /// Запись с микрофона: стартует по защёлке REC, поставив воспроизведение
    /// на паузу. Само воспроизведение после остановки записи не возобновляется.
    pub(crate) fn nota_apply_record(&mut self, status: NotaStatus) {
        if !status.power_on || !status.record {
            return;
        }
        if self.record_requested {
            return;
        }
        // Звук ленты на время записи стоит, но катушки в REC идут вперёд.
        self.cancel_nota_rewind(false);
        self.audio.pause();
        self.set_playback_ui();
        let dir = recordings_dir();
        self.audio.start_recording(&dir);
        self.record_requested = true;
        self.record_outstanding += 1;
        log::info!("Nota: record started ({})", dir.display());
        self.next_spectrum = Instant::now();
    }

    /// Просит аудиодвижок остановить запись (файл дописывается в фоне).
    pub(crate) fn stop_nota_recording(&mut self) {
        if self.record_requested || self.audio.is_recording() {
            self.record_requested = false;
            self.audio.stop_recording();
            log::info!("Nota: record stop requested");
        }
    }

    /// Снимает защёлку REC во всех окнах «Ноты» (ошибка записи, системный стоп).
    pub(crate) fn clear_nota_record_latch(&mut self) {
        for state in &mut self.states {
            if state.kind == WindowKind::Nota && state.renderer.set_nota_recording(false) {
                refresh_nota_shape(state);
                state.window.request_redraw();
            }
        }
    }

    /// Забирает результат завершённой записи: успешную запись сразу ставит
    /// в плейлист, ошибку показывает сообщением и снимает защёлку REC.
    pub(crate) fn poll_recording_result(&mut self) -> bool {
        let Some(result) = self.audio.take_recording_result() else {
            return false;
        };
        // Ошибка могла прийти от прошлой записи, когда пользователь уже начал
        // новую: её защёлку чужой результат снимать не должен.
        let another_recording = self.record_outstanding > 1;
        self.record_outstanding = self.record_outstanding.saturating_sub(1);
        if !another_recording {
            self.record_requested = false;
        }
        if let Some(error) = result.error {
            log::error!("Nota: recording failed: {error}");
            if !another_recording {
                self.clear_nota_record_latch();
                self.audio.pause();
                self.set_playback_ui();
            }
            show_message(
                "WINPLAYER — запись",
                &format!("Не удалось записать: {error}"),
            );
            return true;
        }
        let Some(path) = result.path else {
            let error = "запись не сохранилась".to_owned();
            log::error!("Nota: recording failed: {error}");
            if !another_recording {
                self.clear_nota_record_latch();
                self.audio.pause();
                self.set_playback_ui();
            }
            show_message(
                "WINPLAYER — запись",
                &format!("Не удалось записать: {error}"),
            );
            return true;
        };
        log::info!(
            "Nota: recording saved: {} ({:.2}s)",
            path.display(),
            result.duration_secs
        );
        let title = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(str::to_owned);
        self.playlist.append_entries(vec![PlaylistEntry {
            path,
            title,
            artist: None,
            duration_secs: result.duration_secs.max(0.0),
        }]);
        self.sync_playlist_ui();
        self.sync_nota_tracks();
        self.set_playback_ui();
        for state in &self.states {
            state.window.request_redraw();
        }
        true
    }

    /// Скорость ленты «Ноты»: 19,05 см/с — обычный темп (1.0x), 9,53 —
    /// вдвое медленнее (0.5x, звук на октаву ниже).
    pub(crate) fn nota_apply_speed(&mut self, status: NotaStatus) {
        self.audio
            .set_speed(if status.speed_19 { 1.0 } else { 0.5 });
    }

    /// СШП: передаёт защёлку клавиши и глубину регулятора в аудиодвижок.
    ///
    /// Фильтр живёт в DSP-цепочке (`wp-audio`), поэтому трек не переоткрывается
    /// и щелчок клавиши звучит поверх музыки. Лог пишется строкой `Nota: noise
    /// reduction on/off` — по ней e2e-скрипт проверяет, что нажатие дошло.
    pub(crate) fn nota_apply_noise(&mut self, window_id: WindowId) {
        let Some((on, level)) = self
            .states
            .iter()
            .find(|state| state.window.id() == window_id)
            .map(|state| state.renderer.nota_noise())
        else {
            return;
        };
        self.audio.set_noise_reduction(on, f64::from(level));
        log::info!(
            "Nota: noise reduction {} (level {level:.2})",
            if on { "on" } else { "off" }
        );
    }

    /// Клавиши дорожек «1-4» (вокал) и «3-2» (инструментал): передаёт
    /// выбранный стем в аудиодвижок.
    ///
    /// Если стемы ещё не готовы, движок запускает фоновое разделение, а
    /// деку на время обработки ставит на паузу тиковый синхронизатор
    /// (`stem_holds_playback`): намерение подтверждается по `Preparing`,
    /// по готовности дека снимается с паузы. Лог `Nota: stem ...` — по нему e2e-скрипт проверяет,
    /// что нажатие дошло.
    pub(crate) fn nota_apply_stem(&mut self, status: NotaStatus) {
        let mode = match status.stem {
            NotaStem::Mix => StemMode::Mix,
            NotaStem::Vocals => StemMode::Vocals,
            NotaStem::Instrumental => StemMode::Instrumental,
        };
        self.audio.set_stem_mode(mode);
        if mode != StemMode::Mix {
            // Обработка идёт без звука: паузу поставит тиковый
            // синхронизатор, как только движок заявит `Preparing`.
            self.stem_holds_playback = true;
        } else {
            // Вернулись на микс до готовности: идущая сепарация продолжается
            // в фоне (результат попадёт в кэш), но деку больше не держим.
            self.stem_holds_playback = false;
            if self.stem_paused_deck {
                self.stem_paused_deck = false;
                log::info!("Stem: back to mix, resuming playback");
                self.play_current();
                self.set_playback_ui();
            }
        }
        log::info!(
            "Nota: stem {}",
            match mode {
                StemMode::Mix => "mix",
                StemMode::Vocals => "vocals",
                StemMode::Instrumental => "instrumental",
            }
        );
    }

    /// Клавиша «00» под «1-4»/«3-2»: сохраняет обработанные стемы текущего
    /// трека (вокал и инструментал) в папку «Загрузки» без диалога.
    ///
    /// Если разделение ещё идёт, движок сам дождётся готовности и сохранит
    /// файлы; если для трека его ещё не запускали — запустит и сохранит.
    /// Ошибка сохранения приходит из аудиопотока и показывается сообщением
    /// (`poll_stem_export_result`).
    pub(crate) fn nota_save_stems(&mut self) {
        let dir = downloads_dir();
        log::info!("Nota: save stems to {}", dir.display());
        self.audio.export_stems(&dir);
    }

    /// Забирает итоги фонового сохранения стемов в «Загрузки»: успех
    /// остаётся в журнале, ошибка показывается пользователю сообщением.
    pub(crate) fn poll_stem_export_result(&mut self) -> bool {
        let Some(result) = self.audio.take_stem_export_result() else {
            return false;
        };
        if let Some(error) = result.error {
            log::error!("Nota: stems save failed: {error}");
            show_message(
                "WINPLAYER — сохранение стемов",
                &format!("Не удалось сохранить стемы: {error}"),
            );
        } else {
            let files = result
                .files
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            log::info!("Nota: stems saved: {files}");
        }
        true
    }

    pub(crate) fn nota_sound_path(&self, name: &str) -> PathBuf {
        self.assets.join(NOTA_AUDIO_DIR).join(name)
    }

    pub(crate) fn play_nota_sound(&self, name: &str, looped: bool) {
        self.audio.play_effect(&self.nota_sound_path(name), looped);
    }

    /// Звуки, которые щёлкает результат нажатия клавиши «Ноты».
    fn play_nota_press_sounds(&self, press: &NotaPress) {
        if press.stop {
            self.play_nota_sound("stop.mp3", false);
        }
        if press.pressed {
            self.play_nota_sound("pressed.mp3", false);
        }
        if press.on_powered {
            self.play_nota_sound("on_powered_btn.mp3", false);
        }
        if press.off_powered {
            self.play_nota_sound("off_powered_btn.mp3", false);
        }
    }

    /// Нажатие клавиши «Ноты»: щелчок звучит сразу, защёлка включается здесь.
    ///
    /// Раньше звук играл на отпускании кнопки: щелчок опаздывал за пальцем на
    /// всё время удержания (обычно 50–150 мс) — это доминировало над задержкой
    /// аудиопути. Теперь на pointer_down проигрывается щелчок, а результат
    /// защёлок запоминается: при отпускании `handle_nota_action` применяет
    /// побочные эффекты (питание, транспорт, перемотку) без повторного звука.
    pub(crate) fn nota_press_down(&mut self, window_id: WindowId, action: ButtonAction) {
        wp_audio::latency::mark_press();
        let press = {
            let Some(state) = self.state_mut(window_id) else {
                return;
            };
            if state.kind != WindowKind::Nota {
                return;
            }
            let press = state.renderer.nota_press(action);
            if press.changed {
                // Защёлка REC могла заправить или убрать ленту на пустом
                // плейлисте — силуэт окна меняется вместе с катушками.
                refresh_nota_shape(state);
            }
            press
        };
        self.play_nota_press_sounds(&press);
        self.nota_pending_press = Some((action, press));
    }

    /// Питание «Ноты» — это сеть всего прибора.
    ///
    /// Клавиша «СЕТЬ» на магнитофоне включает и выключает ту же сеть, что и
    /// кнопка питания главного окна: главное окно проходит свою анимацию
    /// включения (в мини-режиме оно скрыто), а лампа, шкалы и мотор
    /// магнитофона реагируют сразу. Звук появляется, когда питание поднимется
    /// (см. [`App::nota_on_power_up`]).
    pub(crate) fn nota_apply_power(&mut self, status: NotaStatus) {
        self.set_app_power(status.power_on);
        // Прибор мог быть уже включён (защёлки разошлись): тогда ленту
        // досводим сразу, не дожидаясь конца анимации.
        if status.power_on && self.is_power_on() {
            self.nota_on_power_up();
        }
    }

    /// Включает или выключает прибор целиком.
    ///
    /// Сеть одна на все окна, поэтому здесь же приводится к ней питание
    /// магнитофона. Выключение сразу снимает перемотку и ставит трек на
    /// паузу; короткие щелчки дозвучивают.
    pub(crate) fn set_app_power(&mut self, on: bool) {
        let current = self
            .main_mut()
            .map(|state| state.renderer.power_state())
            .unwrap_or(PowerState::Off);
        let is_on = matches!(current, PowerState::On | PowerState::Booting);
        if on == is_on {
            return;
        }
        let toggled = self
            .main_mut()
            .is_some_and(|state| state.renderer.toggle_power());
        if !toggled {
            return;
        }
        if let Some(main) = self.main_mut() {
            main.window.request_redraw();
        }
        self.last_power_tick = Instant::now();
        self.sync_nota_power(on);
        // «Винил» тоже на этой сети: лампа ON/OFF, вращение и защёлка
        // тонарма повторяют питание прибора.
        self.sync_vinyl_power(on);
        log::info!("Power: {}", if on { "on" } else { "off" });
        if !on {
            // На выключенном приборе не должно быть слышно музыки. Короткие
            // щелчки не глушим: нажатие «СЕТЬ» само играет `off_powered_btn.mp3`,
            // и оно должно дозвучать.
            self.cancel_nota_rewind(false);
            // sync_nota_power(false) выше уже остановил запись.
            // Очередь запуска «винила» отменяется: тонарм защёлкивается,
            // а звук при включении снова начнётся по кнопке Play.
            self.cancel_vinyl_pending_start();
            self.audio.pause();
            // Кадр видео гаснет вместе с табло: иначе последний кадр
            // остаётся поверх окна и закрывает выключение.
            self.hide_video();
        }
        self.set_playback_ui();
    }

    /// Приводит питание окна «Ноты» к состоянию прибора.
    pub(crate) fn sync_nota_power(&mut self, on: bool) {
        if !on {
            self.stop_nota_recording();
        }
        for state in &mut self.states {
            if state.kind == WindowKind::Nota && state.renderer.set_nota_power(on) {
                // Обесточивание снимает защёлку REC, а с ней на пустом
                // плейлисте исчезает и лента — силуэт окна снова уже.
                refresh_nota_shape(state);
                state.window.request_redraw();
            }
        }
    }

    /// Сообщает окну «Ноты», заправлена ли лента: есть ли треки в плейлисте.
    ///
    /// На пустом плейлисте магнитофон стоит без катушек и плёнки — это
    /// состояние ведёт приложение, потому что катушки рисует только `wp-ui`
    /// (см. `Renderer::set_nota_tracks`). Проверка дешёвая, поэтому она
    /// выполняется на каждом витке цикла событий: так состояние не разойдётся
    /// ни с добавлением треков, ни с очисткой плейлиста.
    pub(crate) fn sync_nota_tracks(&mut self) {
        let tracks = !self.playlist.is_empty();
        for state in &mut self.states {
            if state.kind == WindowKind::Nota && state.renderer.set_nota_tracks(tracks) {
                // Вместе с лентой меняется и силуэт окна: катушки свисают за
                // корпус, и без них оконный регион должен стать уже.
                refresh_nota_shape(state);
                state.window.request_redraw();
            }
        }
    }

    /// Останавливает магнитофон, если у него нажата клавиша транспорта.
    ///
    /// Нужен, когда лента на приборе появилась: крутить пустой магнитофон
    /// больше нечего, защёлка транспорта должна отщёлкнуться, а механика —
    /// опуститься. Нажатие идёт тем же путём, что и клик по Stop, поэтому
    /// звучит щелчок, а аудио приводится в соответствие с новой защёлкой.
    pub(crate) fn stop_nota_transport(&mut self) {
        let Some(window_id) = self
            .states
            .iter()
            .find(|state| {
                state.kind == WindowKind::Nota
                    && state
                        .renderer
                        .nota_status()
                        .is_some_and(|status| status.transport != NotaTransport::None)
            })
            .map(|state| state.window.id())
        else {
            return;
        };
        log::info!("Nota: tape loaded, transport stops");
        self.handle_nota_action(window_id, ButtonAction::NotaStop);
        if let Some(state) = self.state_mut(window_id) {
            state.window.request_redraw();
        }
    }

    /// Питание поднялось: магнитофон досводит ленту.
    ///
    /// Запускается уже вставшая под головки лента, если на магнитофоне
    /// защёлкнут Play. Нажатая пауза уважается: Play с паузой остаётся
    /// молчащим.
    pub(crate) fn nota_on_power_up(&mut self) {
        if self.audio.is_recording() {
            return;
        }
        let Some(state) = self.states.iter().find(|state| {
            state.kind == WindowKind::Nota && state.window.is_visible() == Some(true)
        }) else {
            return;
        };
        let Some(status) = state.renderer.nota_status() else {
            return;
        };
        match status.transport {
            NotaTransport::Play if !status.paused => {
                log::info!("Nota: power up, tape starts");
                self.play_current();
            }
            NotaTransport::Prev => self.begin_nota_rewind(-1),
            NotaTransport::Next => self.begin_nota_rewind(1),
            _ => {}
        }
    }

    /// Пауза управляет только защёлкой Play и не отжимает её.
    pub(crate) fn nota_apply_pause(&mut self, status: NotaStatus) {
        if status.power_on && status.transport == NotaTransport::Play {
            if status.paused || status.record || self.audio.is_recording() {
                self.audio.pause();
            } else {
                self.play_current();
            }
            self.set_playback_ui();
        }
    }

    /// Stop/Prev/Play/Next: приводит аудио к новой защёлке транспорта.
    pub(crate) fn nota_apply_transport(&mut self, status: NotaStatus) {
        if !status.power_on {
            self.stop_nota_recording();
            self.cancel_nota_rewind(true);
            self.audio.pause();
            self.set_playback_ui();
            return;
        }
        if !status.record {
            self.stop_nota_recording();
        }
        match status.transport {
            NotaTransport::Play => {
                let rewind = self.nota_rewind.take();
                self.audio.clear_looped_effects();
                if status.record {
                    // Во время записи воспроизведение не запускается поверх
                    // микрофона, даже если защёлкнули Play.
                    self.audio.pause();
                } else {
                    match (rewind, status.paused) {
                        // Play сразу после перемотки: продолжаем с позиции ленты.
                        // Открытие, seek и запуск уходят в аудиопоток одной
                        // упорядоченной последовательностью команд.
                        (Some(rewind), false) => self.start_nota_playback_at(rewind.position),
                        // Пауза во время перемотки маловероятна (клавиша работает
                        // только при защёлкнутом Play), но позицию применяем.
                        (Some(rewind), true) => {
                            self.apply_nota_rewind_position(rewind.position);
                            self.audio.pause();
                        }
                        (None, false) => self.play_current(),
                        (None, true) => self.audio.pause(),
                    }
                }
            }
            NotaTransport::Prev => {
                if status.record {
                    self.audio.pause();
                } else {
                    self.begin_nota_rewind(-1);
                }
            }
            NotaTransport::Next => {
                if status.record {
                    self.audio.pause();
                } else {
                    self.begin_nota_rewind(1);
                }
            }
            NotaTransport::None => {
                // Stop: намерение «пауза ради сепарации» отписывается, чтобы
                // готовая дека не снимала паузу насильно. Сама сепарация
                // (если шла) доделывается в фоне и попадёт в кэш.
                self.stem_holds_playback = false;
                self.stem_paused_deck = false;
                self.cancel_nota_rewind(false);
                self.audio.pause();
            }
        }
        // Любая смена защёлки — повод перерисовать катушки сразу, не дожидаясь
        // очередного тика индикаторов: иначе между нажатием и первым кадром
        // вращения (или кивком после Stop) виден простой.
        self.next_spectrum = Instant::now();
        self.last_spectrum_tick = self.next_spectrum;
        self.set_playback_ui();
    }

    /// Останавливает перемотку и снимает зацикленный `rewind.mp3`.
    ///
    /// Позиция ленты применяется здесь: во время перемотки трек не
    /// переоткрывался (см. [`Self::tick_nota_rewind`]), поэтому конечный
    /// файл и место на нём доводятся до деки одним заходом.
    pub(crate) fn cancel_nota_rewind(&mut self, pause: bool) {
        let rewind = self.nota_rewind.take();
        self.audio.clear_looped_effects();
        if let Some(rewind) = rewind {
            self.apply_nota_rewind_position(rewind.position);
        }
        if pause {
            self.audio.pause();
        }
    }

    /// Открывает трек, содержащий позицию перемотки, и ставит её в звук.
    ///
    /// Вызывается уже после снятия зацикленного `rewind.mp3`: переоткрытие
    /// устройства (WASAPI exclusive пересоздаётся) слышно как паузу только в
    /// звуке перемотки, которого к этому моменту уже нет.
    fn apply_nota_rewind_position(&mut self, position: f64) {
        let total = self.playlist.total_duration_secs().max(0.0);
        if total <= 0.0 {
            return;
        }
        let position = position.clamp(0.0, total);
        let (index, local) = self.nota_split_position(position);
        let path_matches = self.playlist.entries().get(index).is_some_and(|entry| {
            self.audio.current_path().as_deref() == Some(entry.path.as_path())
        });
        if path_matches {
            // дека уже на нужном файле — достаточно переставить позицию;
            self.audio.seek_secs(local);
        } else {
            // Соседний файл открывается здесь, один раз за перемотку.
            self.open_entry(index, false);
            self.audio.seek_secs(local);
        }
        self.video.seek(local);
        self.last_seek = Instant::now();
    }

    /// Запускает воспроизведение с позиции ленты после перемотки.
    ///
    /// Отличается от [`Self::play_current`] тем, что знает позицию: дека
    /// может стоять не на том треке, и повторный `Open` сбросил бы её в ноль.
    /// Здесь открытие, перемотка и запуск идут одной очерёдностью команд.
    fn start_nota_playback_at(&mut self, position: f64) {
        let total = self.playlist.total_duration_secs().max(0.0);
        if total <= 0.0 {
            self.play_current();
            return;
        }
        let position = position.clamp(0.0, total);
        let (index, local) = self.nota_split_position(position);
        let path_matches = self.playlist.entries().get(index).is_some_and(|entry| {
            self.audio.current_path().as_deref() == Some(entry.path.as_path())
        });
        if path_matches {
            self.audio.seek_secs(local);
            self.play_current();
        } else {
            // autoplay=true: если у файла нет звуковой дорожки (видео), тишина
            // и запуск доделает `refresh_video` по флагу `silent_autoplay`.
            self.open_entry(index, true);
            self.audio.seek_secs(local);
        }
        self.video.seek(local);
        self.last_seek = Instant::now();
    }

    /// Начинает быструю перемотку в заданную сторону.
    pub(crate) fn begin_nota_rewind(&mut self, direction: i8) {
        // Перемотка идёт без звука трека: ставим его на паузу с сохранением
        // позиции. Эффект мотора живёт в отдельном микшере и слышен на паузе.
        self.audio.pause();
        self.audio.clear_looped_effects();
        self.set_playback_ui();
        let position = self.nota_timeline_position();
        self.nota_rewind = Some(NotaRewind {
            direction,
            position,
        });
        self.play_nota_sound("rewind.mp3", true);
    }

    /// Текущая позиция на общем таймлайне плейлиста (секунды).
    pub(crate) fn nota_timeline_position(&self) -> f64 {
        // Во время перемотки позиция живёт в `nota_rewind`: позиция аудиотрека
        // устарела (дека намеренно не переоткрывается), и смена направления
        // Prev/Next должна продолжить именно с неё.
        if let Some(rewind) = &self.nota_rewind {
            return rewind.position;
        }
        let entries = self.playlist.entries();
        if entries.is_empty() {
            return 0.0;
        }
        let index = self
            .playlist
            .current_index()
            .unwrap_or(0)
            .min(entries.len() - 1);
        let before: f64 = entries[..index]
            .iter()
            .map(|entry| entry.duration_secs.max(0.0))
            .sum();
        let duration = entries[index].duration_secs.max(0.0);
        let within = if self.audio.has_track() {
            self.audio.position_secs().clamp(0.0, duration)
        } else {
            0.0
        };
        before + within
    }

    /// Раскладывает позицию таймлайна на индекс трека и локальное время.
    pub(crate) fn nota_split_position(&self, position: f64) -> (usize, f64) {
        let entries = self.playlist.entries();
        if entries.is_empty() {
            return (0, 0.0);
        }
        let mut before = 0.0;
        for (index, entry) in entries.iter().enumerate() {
            let duration = entry.duration_secs.max(0.0);
            if position < before + duration || index + 1 == entries.len() {
                // Не встаём ровно на конец: иначе трек тут же сообщит
                // о завершении и обработчик конца переключит плейлист.
                let local = (position - before).clamp(0.0, (duration - 0.05).max(0.0));
                return (index, local);
            }
            before += duration;
        }
        let last = entries.len() - 1;
        (last, entries[last].duration_secs.max(0.0))
    }

    /// Продвигает перемотку по таймлайну.
    ///
    /// Возвращает `true`, если позиция изменилась и окно нужно перерисовать.
    pub(crate) fn tick_nota_rewind(&mut self, dt_secs: f32) -> bool {
        let Some(rewind) = self.nota_rewind.as_ref() else {
            return false;
        };
        let total = self.playlist.total_duration_secs().max(0.0);
        if total <= 0.0 {
            return false;
        }
        let delta = rewind.direction as f64 * NOTA_REWIND_SPEED * dt_secs as f64;
        let position = (rewind.position + delta).clamp(0.0, total);
        let (index, local) = self.nota_split_position(position);
        let current = self.playlist.current_index();
        if let Some(rewind) = self.nota_rewind.as_mut() {
            rewind.position = position;
        }

        if Some(index) != current && index < self.playlist.entries().len() {
            // Пересекли границу трека: меняем только выбор в плейлисте. Трек
            // здесь не переоткрываем: reopen останавливает exclusive-вывод и
            // пересоздаёт устройство (~0.5–1 с), а зацикленный `rewind.mp3`
            // живёт в этом же рендер-цикле — на время reopen перемотка
            // замолкала бы на каждой границе. Файл и позиция применятся при
            // отпускании клавиши (`cancel_nota_rewind`).
            self.playlist.select(index);
            self.sync_playlist_ui();
        }
        // Seek в звук имеет смысл только если дека уже стоит на этом треке;
        // для соседнего он будет применён вместе с открытием.
        let deck_matches = self.playlist.entries().get(index).is_some_and(|entry| {
            self.audio.current_path().as_deref() == Some(entry.path.as_path())
        });
        if deck_matches {
            self.audio.seek_secs(local);
        }
        self.video.seek(local);
        self.last_seek = Instant::now();
        true
    }
}
