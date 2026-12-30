//! Мини-режим «кассета» и переход в «Ноту-202».

use super::*;

impl App {
    /// Переключает минималистичный режим: все окна скрываются, показывается
    /// кассета. Повторный вызов (кнопка KASSETTE) возвращает всё как было;
    /// правый клик по кассете открывает «винил», правый клик по его диску —
    /// «Ноту-202», а правый клик по её логотипу возвращает главное окно.
    /// Скретч «винила» — удержание левой кнопки на бороздках.
    pub(crate) fn toggle_kassette_mode(&mut self, event_loop: &ActiveEventLoop) {
        let active = self.states.iter().any(|state| {
            matches!(
                state.kind,
                WindowKind::Kassette | WindowKind::Nota | WindowKind::Vinyl | WindowKind::VinylDj
            ) && state.window.is_visible() == Some(true)
        });
        if active {
            self.exit_kassette_mode();
        } else {
            self.enter_kassette_mode(event_loop);
        }
    }

    pub(crate) fn enter_kassette_mode(&mut self, event_loop: &ActiveEventLoop) {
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

    /// Открывает катушечный магнитофон «Нота-202» поверх мини-режима.
    ///
    /// Вызывается правым кликом по кассете. Окно создаётся один раз и дальше
    /// только показывается/скрывается: так сохраняются углы катушек, питание
    /// и выбранная скорость.
    pub(crate) fn open_nota_view(&mut self, event_loop: &ActiveEventLoop) {
        if !self
            .states
            .iter()
            .any(|state| state.kind == WindowKind::Nota)
        {
            match create_state(event_loop, &self.gpu, WindowKind::Nota) {
                Ok(state) => self.states.push(state),
                Err(error) => {
                    log::error!("failed to create nota window: {error:#}");
                    return;
                }
            }
        }

        let reference = self
            .rect_of(WindowKind::Kassette)
            .or_else(|| self.rect_of(WindowKind::Main));
        // Питание у магнитофона то же, что у главного окна: если прибор
        // выключен, мини-режим открывается тёмным — лампа, шкалы и катушки
        // обесточены, пока не нажата «СЕТЬ».
        let power_on = self.is_power_on();
        // Лента на магнитофоне есть только при непустом плейлисте: катушки и
        // плёнка появляются вместе с первым треком (см. `sync_nota_tracks`).
        let tracks = !self.playlist.is_empty();
        let Some(state) = self
            .states
            .iter_mut()
            .find(|state| state.kind == WindowKind::Nota)
        else {
            return;
        };
        let dpi = state.window.scale_factor();
        let window_id = state.window.id();
        state.renderer.set_nota_power(power_on);
        if state.renderer.set_nota_tracks(tracks) {
            refresh_nota_shape(state);
        }
        // Вход в режим «Ноты» — всегда обычный микс: защёлки «1-4»/«3-2»
        // отжимаются, движок возвращается на полный микс, а идущая
        // сепарация (её могли оставить с прошлого захода) отменяется.
        state.renderer.nota_reset_stem();
        self.audio.cancel_stem_job();
        self.audio.set_stem_mode(StemMode::Mix);
        self.stem_holds_playback = false;
        self.stem_paused_deck = false;
        // Музыка могла играть ещё до входа в мини-режим: защёлки «Ноты»
        // подтягиваются к плееру, иначе катушки стоят под музыку, а клавиша
        // Play не подсвечена.
        state.renderer.set_playback(match self.audio.state() {
            AudioPlaybackState::Playing => wp_ui::PlaybackState::Playing,
            AudioPlaybackState::Paused => wp_ui::PlaybackState::Paused,
            AudioPlaybackState::Stopped => wp_ui::PlaybackState::Stopped,
        });
        // На выключенном приборе пауза плеера — это следствие выключения, а не
        // нажатая клавиша паузы: защёлки не трогаем, иначе включение «СЕТИ»
        // оставило бы магнитолу молчащей с подсвеченной паузой.
        if power_on {
            state.renderer.sync_nota_playback();
        }
        let nota_status = state.renderer.nota_status();
        let width = (state.base_size[0] as f64 * dpi * state.scale)
            .round()
            .max(1.0) as u32;
        let height = (state.base_size[1] as f64 * dpi * state.scale)
            .round()
            .max(1.0) as u32;
        let _ = state
            .window
            .request_inner_size(PhysicalSize::new(width, height));
        if let Some(rect) = reference {
            let x = rect[0] + ((rect[2] - rect[0]) - width as i32) / 2;
            let y = rect[1] + ((rect[3] - rect[1]) - height as i32) / 2;
            state.window.set_outer_position(PhysicalPosition::new(x, y));
        }
        state.window.set_visible(true);
        state.window.focus_window();
        state.window.request_redraw();
        // Окно помнит выбранную скорость: приводим к ней темп плеера, иначе
        // после выхода из мини-режима трек играл бы быстрее, чем показывают
        // катушки (и наоборот).
        if let Some(status) = nota_status {
            self.audio
                .set_speed(if status.speed_19 { 1.0 } else { 0.5 });
        }
        // Регуляторы «СПРОИЗВЕДЕНИЕ» — уровни каналов: звук приводим к тому,
        // что нарисовано на панели, чтобы окно открывалось с теми же уровнями,
        // которые остались с прошлого раза.
        self.sync_ui_to_audio(window_id, false);
        // В мини-режиме остаётся видимым только одно окно.
        for other in &self.states {
            if other.kind != WindowKind::Nota {
                other.window.set_visible(false);
            }
        }
        if let Some(main) = self.main_mut() {
            main.renderer.set_kassette_mode(true);
            main.window.request_redraw();
        }
        log::info!("nota mode: on");
    }

    pub(crate) fn exit_kassette_mode(&mut self) {
        // Уход из мини-режима отпускает взятые в руку пластинки: иначе голос
        // скретча/«вжуха» остался бы звучать у скрытого окна.
        self.end_vinyl_scratch(true);
        self.end_vinyl_dj_scratch();
        // «Нота» — отдельный аппарат: вне мини-режима трек играет с обычной
        // скоростью (19,05 см/с).
        self.audio.set_speed(1.0);
        // Разделение — свойство режима «Ноты»: выход отменяет идущую задачу
        // и возвращает обычный микс; деку, поставленную на паузу ради
        // обработки, снова запускаем.
        self.audio.cancel_stem_job();
        self.audio.set_stem_mode(StemMode::Mix);
        let resume = self.stem_paused_deck;
        self.stem_holds_playback = false;
        self.stem_paused_deck = false;
        for state in &mut self.states {
            if state.kind == WindowKind::Nota && state.renderer.nota_reset_stem() {
                state.window.request_redraw();
            }
        }
        if resume {
            self.play_current();
        }
        // Регуляторы каналов есть только у магнитофона: в главном окне их нет,
        // поэтому убранный в ноль канал остался бы приглушённым навсегда.
        // Возвращаем полный проход; нарисованные положения ручек запоминаются,
        // и при следующем открытии «Ноты» уровень снова уйдёт в звук.
        self.audio.set_channel_levels(1.0, 1.0);
        // СШП — тоже тракт магнитофона: вне мини-режима она не звучит. Защёлка
        // и положение регулятора запоминаются и вернутся вместе с окном.
        self.audio.set_noise_reduction(false, 1.0);
        // Перемотка «Ноты» не должна продолжать звучать после выхода из
        // мини-режима: снимаем её зацикленный эффект.
        self.cancel_nota_rewind(false);
        for state in &mut self.states {
            if matches!(
                state.kind,
                WindowKind::Kassette | WindowKind::Nota | WindowKind::Vinyl | WindowKind::VinylDj
            ) {
                state.window.set_visible(false);
            }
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
}
