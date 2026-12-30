//! Хит-тест кнопок и заголовка окна.

use super::*;

impl Renderer {
    /// Точка попадает в зону перетаскивания окна?
    ///
    /// В главном окне перехватывают клики только кнопки (`pointer_down`
    /// обрабатывает их раньше), поэтому тянуть можно за любую свободную
    /// область прибора — узкая полоска в 145 design-единиц (≈36 px) у верхней
    /// кромки была слишком мелкой целью. В списках зона ограничена шапкой:
    /// ниже начинаются строки треков и прокрутка, которые забирают клики себе.
    pub fn is_titlebar(&self, position: PhysicalPosition<f64>) -> bool {
        let point = self.design_point(position);
        let limit = match self.kind {
            WindowKind::Main => f32::INFINITY,
            // Строки списка начинаются с `PL_ROW_RECT[1]` — выше только шапка.
            WindowKind::Playlist | WindowKind::Library => PL_ROW_RECT[1],
            // Всё окно кассеты можно тянуть (кроме зоны ресайза).
            WindowKind::Kassette => f32::INFINITY,
            // «Ноту» тоже тянем за любое свободное место: кнопки
            // обрабатываются раньше, поэтому клик по ним не начинает drag.
            WindowKind::Nota => f32::INFINITY,
            // «Винил» и DJ-вертушку тянем за любое свободное место: бегунок
            // громкости, ручка строуба и кнопки обрабатываются раньше.
            WindowKind::Vinyl | WindowKind::VinylDj => f32::INFINITY,
        };
        point[1] < limit
    }

    pub(crate) fn button_active(&self, button: &ButtonSpec) -> bool {
        match button.action {
            // Мини-транспорт плейлиста подсвечивается по текущему состоянию.
            ButtonAction::Play => self.playback == PlaybackState::Playing,
            ButtonAction::Pause => self.playback == PlaybackState::Paused,
            ButtonAction::TogglePlayPause => self.playback == PlaybackState::Playing,
            ButtonAction::Stop => self.playback == PlaybackState::Stopped,
            // У «Ноты» фиксируются запись, транспорт, пауза, скорость и питание.
            ButtonAction::NotaPower => self.nota.as_ref().is_some_and(|nota| nota.power_on),
            ButtonAction::NotaRecord => self.nota.as_ref().is_some_and(|nota| nota.recording),
            ButtonAction::NotaPrev => self
                .nota
                .as_ref()
                .is_some_and(|nota| nota.transport == NotaTransport::Prev),
            ButtonAction::NotaPlay => self
                .nota
                .as_ref()
                .is_some_and(|nota| nota.transport == NotaTransport::Play),
            ButtonAction::NotaNext => self
                .nota
                .as_ref()
                .is_some_and(|nota| nota.transport == NotaTransport::Next),
            ButtonAction::NotaPause => self.nota.as_ref().is_some_and(|nota| nota.paused),
            ButtonAction::NotaSpeed9 => self.nota.as_ref().is_some_and(|nota| !nota.speed_19),
            ButtonAction::NotaSpeed19 => self.nota.as_ref().is_some_and(|nota| nota.speed_19),
            ButtonAction::NotaNoise => self.nota.as_ref().is_some_and(|nota| nota.noise_on),
            ButtonAction::NotaKey(NotaKey::OneFour) => self
                .nota
                .as_ref()
                .is_some_and(|nota| nota.stem == NotaStem::Vocals),
            ButtonAction::NotaKey(NotaKey::ThreeTwo) => self
                .nota
                .as_ref()
                .is_some_and(|nota| nota.stem == NotaStem::Instrumental),
            _ => false,
        }
    }

    pub(crate) fn button_texture(&self, index: usize) -> Option<&'static str> {
        let button = self.buttons.get(index)?;
        if self.pressed_button == Some(index) {
            Some(button.pressed)
        } else if self.button_active(button) {
            Some(button.hover)
        } else {
            Some(button.normal)
        }
    }

    /// Горит ли «лампочка» (`backlighting_on`) под кнопкой.
    ///
    /// Подсветка показывает активность кнопки: наведение и нажатие мыши, а
    /// также устойчивые состояния — включённый RANDOM, открытый плейлист,
    /// кассетный режим и идущее воспроизведение.
    pub(crate) fn button_lit(&self, index: usize) -> bool {
        let Some(button) = self.buttons.get(index) else {
            return false;
        };
        // У «Ноты» нет спрайта подсветки под кнопками: нажатие видно по
        // самому слою кнопки (нормальный/нажатый PNG).
        if self.kind == WindowKind::Nota {
            return false;
        }
        // Питание «винила» общее с главным окном: приложение синхронизирует
        // его в состояние окна (`Renderer::set_vinyl_power`), поэтому у этого
        // рендерера поле `power` всегда Off — берём состояние из vinyl.
        let powered = match self.kind {
            WindowKind::Vinyl | WindowKind::VinylDj => {
                self.vinyl.as_ref().is_some_and(|vinyl| vinyl.power_on)
            }
            _ => self.power_is_on(),
        };
        // На выключенном приборе горит только лампочка самой кнопки питания:
        // остальная индикация обесточена.
        if !powered && !matches!(button.action, ButtonAction::Power) {
            return false;
        }
        if self.pressed_button == Some(index) || self.hovered_button == Some(index) {
            return true;
        }
        match button.action {
            ButtonAction::Play | ButtonAction::TogglePlayPause => {
                self.playback == PlaybackState::Playing
            }
            ButtonAction::Pause => self.playback == PlaybackState::Paused,
            ButtonAction::ToggleShuffle => self.shuffle,
            ButtonAction::TogglePlaylist => self.playlist_visible,
            ButtonAction::ToggleKassette => self.kassette_mode,
            // Кнопка питания горит, пока прибор включён.
            ButtonAction::Power => powered,
            _ => false,
        }
    }
}
