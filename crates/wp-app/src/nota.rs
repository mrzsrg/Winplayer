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
        let press = {
            let Some(state) = self.state_mut(window_id) else {
                return;
            };
            if state.kind != WindowKind::Nota {
                return;
            }
            state.renderer.nota_press(action)
        };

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
            ButtonAction::NotaStop
            | ButtonAction::NotaPrev
            | ButtonAction::NotaPlay
            | ButtonAction::NotaNext => self.nota_apply_transport(press.status),
            // Запись и маленькие клавиши — только защёлки и щелчки, звук не
            // трогаем.
            _ => {}
        }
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

    pub(crate) fn nota_sound_path(&self, name: &str) -> PathBuf {
        self.assets.join(NOTA_AUDIO_DIR).join(name)
    }

    pub(crate) fn play_nota_sound(&self, name: &str, looped: bool) {
        self.audio.play_effect(&self.nota_sound_path(name), looped);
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
        log::info!("Power: {}", if on { "on" } else { "off" });
        if !on {
            // На выключенном приборе не должно быть слышно музыки. Короткие
            // щелчки не глушим: нажатие «СЕТЬ» само играет `off_powered_btn.mp3`,
            // и оно должно дозвучать.
            self.cancel_nota_rewind(false);
            self.audio.pause();
            // Кадр видео гаснет вместе с табло: иначе последний кадр
            // остаётся поверх окна и закрывает выключение.
            self.hide_video();
        }
        self.set_playback_ui();
    }

    /// Приводит питание окна «Ноты» к состоянию прибора.
    pub(crate) fn sync_nota_power(&mut self, on: bool) {
        for state in &mut self.states {
            if state.kind == WindowKind::Nota && state.renderer.set_nota_power(on) {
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
            if status.paused {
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
            self.cancel_nota_rewind(true);
            self.audio.pause();
            self.set_playback_ui();
            return;
        }
        match status.transport {
            NotaTransport::Play => {
                self.cancel_nota_rewind(false);
                if status.paused {
                    self.audio.pause();
                } else {
                    self.play_current();
                }
            }
            NotaTransport::Prev => self.begin_nota_rewind(-1),
            NotaTransport::Next => self.begin_nota_rewind(1),
            NotaTransport::None => {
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
    pub(crate) fn cancel_nota_rewind(&mut self, pause: bool) {
        self.nota_rewind = None;
        self.audio.clear_looped_effects();
        if pause {
            self.audio.pause();
        }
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
            // Пересекли границу трека: открываем соседний, но не запускаем
            // его — перемотка продолжает двигать позицию через seek.
            self.open_entry(index, false);
        }
        self.audio.seek_secs(local);
        self.video.seek(local);
        self.last_seek = Instant::now();
        true
    }
}
