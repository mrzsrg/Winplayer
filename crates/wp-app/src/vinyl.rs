//! Мини-режим «винил»: открытие окна и синхронизация его состояния.
//!
//! Цепочка мини-режимов: «кассета → винил → нота». Правый клик по кассете
//! открывает проигрыватель виниловых дисков, правый клик по опорному диску —
//! катушечный магнитофон «Нота-202». Удержание левой кнопки мыши на чёрной
//! области с бороздками — «диджейский» скретч: пластинка берётся рукой, и
//! угол диска с позицией звука следуют за курсором (см. `start_vinyl_scratch`).

use std::f32::consts::{PI, TAU};

use super::*;

impl App {
    /// Открывает проигрыватель виниловых дисков поверх мини-режима.
    ///
    /// Вызывается правым кликом по кассете. Окно создаётся один раз и дальше
    /// только показывается/скрывается: так сохраняются угол диска, положение
    /// тонарма и название трека.
    pub(crate) fn open_vinyl_view(&mut self, event_loop: &ActiveEventLoop) {
        if !self
            .states
            .iter()
            .any(|state| state.kind == WindowKind::Vinyl)
        {
            match create_state(event_loop, &self.gpu, WindowKind::Vinyl) {
                Ok(state) => self.states.push(state),
                Err(error) => {
                    log::error!("failed to create vinyl window: {error:#}");
                    return;
                }
            }
        }

        let reference = self
            .rect_of(WindowKind::Kassette)
            .or_else(|| self.rect_of(WindowKind::Main));
        // Питание общее с главным окном: если прибор выключен, проигрыватель
        // открывается обесточенным — лампа ON/OFF не горит, диск не крутится,
        // тонарм защёлкнут (см. `sync_vinyl_power`).
        let power_on = self.is_power_on();
        // Диск надевается на шпиндель только при непустом плейлисте: пустой
        // плейлист — опорный диск без пластинки (см. `sync_vinyl_tracks`).
        let tracks = !self.playlist.is_empty();
        // Пока трек не загружен, у `TrackInfo` нет тегов: `display_title()`
        // дал бы заглушку «unknown». Этикетка в этом случае остаётся пустой.
        let title = if self.audio.has_track() {
            self.audio.track_info().display_title()
        } else {
            String::new()
        };
        // Положение ручки строуба переживает закрытие окна: при повторном
        // входе в «винил» звук должен идти с тем же темпом, что и пластинка.
        let pitch = self
            .states
            .iter()
            .find(|state| state.kind == WindowKind::Vinyl)
            .map(|state| state.renderer.vinyl_pitch())
            .unwrap_or(1.0);
        let Some(state) = self
            .states
            .iter_mut()
            .find(|state| state.kind == WindowKind::Vinyl)
        else {
            return;
        };
        state.renderer.set_vinyl_power(power_on);
        state.renderer.set_vinyl_tracks(tracks);
        state.renderer.set_vinyl_title(&title);
        // Музыка могла играть ещё до входа в мини-режим: тонарм и подсветка
        // подтягиваются к плееру.
        state.renderer.set_playback(match self.audio.state() {
            AudioPlaybackState::Playing => wp_ui::PlaybackState::Playing,
            AudioPlaybackState::Paused => wp_ui::PlaybackState::Paused,
            AudioPlaybackState::Stopped => wp_ui::PlaybackState::Stopped,
        });
        // Если музыка уже играет, тонарм не должен начинать ход из штатного
        // положения: игла и диск должны быть на месте сразу.
        state.renderer.vinyl_snap_mechanics();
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
        if let Some(rect) = reference {
            let x = rect[0] + ((rect[2] - rect[0]) - width as i32) / 2;
            let y = rect[1] + ((rect[3] - rect[1]) - height as i32) / 2;
            state.window.set_outer_position(PhysicalPosition::new(x, y));
        }
        state.window.set_visible(true);
        state.window.focus_window();
        state.window.request_redraw();
        // Вход в мини-режим: темп звука подтягивается к ручке строуба
        // (обычно 1.0). Так после «Ноты» с лентой 9,53 см/с винил не играет
        // вполовину медленнее.
        self.audio.set_speed(pitch);
        // В мини-режиме остаётся видимым только одно окно.
        for other in &self.states {
            if other.kind != WindowKind::Vinyl {
                other.window.set_visible(false);
            }
        }
        // Кнопка KASSETTE в главном окне остаётся подсвеченной, пока мини-режим
        // включён (винил — его часть).
        if let Some(main) = self.main_mut() {
            main.renderer.set_kassette_mode(true);
            main.window.request_redraw();
        }
        log::info!("vinyl mode: on");
    }

    /// Синхронизирует наличие пластинки с плейлистом (по образцу
    /// `sync_nota_tracks`): пустой плейлист — опорный диск без диска.
    pub(crate) fn sync_vinyl_tracks(&mut self) {
        let tracks = !self.playlist.is_empty();
        for state in &mut self.states {
            if state.kind == WindowKind::Vinyl && state.renderer.set_vinyl_tracks(tracks) {
                state.window.request_redraw();
            }
        }
    }

    /// Питание «винила» повторяет питание прибора: вызывается при переключении
    /// и по завершении анимации питания (по образцу `sync_nota_power`).
    pub(crate) fn sync_vinyl_power(&mut self, on: bool) {
        for state in &mut self.states {
            if state.kind == WindowKind::Vinyl && state.renderer.set_vinyl_power(on) {
                state.window.request_redraw();
            }
        }
    }

    /// Название трека на этикетке (вызывается из `sync_track_ui`).
    pub(crate) fn sync_vinyl_title(&mut self, title: &str) {
        for state in &mut self.states {
            if state.kind == WindowKind::Vinyl && state.renderer.set_vinyl_title(title) {
                state.window.request_redraw();
            }
        }
    }

    /// Индекс видимого окна «винил», если мини-режим сейчас открыт.
    pub(crate) fn vinyl_view_index(&self) -> Option<usize> {
        self.states.iter().position(|state| {
            state.kind == WindowKind::Vinyl && state.window.is_visible() == Some(true)
        })
    }

    /// Ставит запуск воспроизведения «винила» в очередь: тонарм едет на
    /// пластинку, а звук прозвучит только после того, как игла коснётся
    /// диска. Возвращает `true`, если запуск поставлен в очередь (вызывающему
    /// не нужно вызывать `audio.play()`).
    ///
    /// Вне мини-режима или когда тонарм уже на пластинке, возвращает `false`:
    /// воспроизведение начинается сразу, как прежде.
    pub(crate) fn cue_vinyl_start(&mut self) -> bool {
        let Some(index) = self.vinyl_view_index() else {
            return false;
        };
        if self.states[index].renderer.vinyl_tonearm_on_record() {
            return false;
        }
        self.vinyl_pending_start = true;
        self.states[index].renderer.cue_vinyl_tonearm();
        log::info!("vinyl: tonearm moving to the record, playback queued");
        true
    }

    /// Отменяет поставленный в очередь запуск: тонарм уезжает на штатное
    /// место, звук не начинается.
    pub(crate) fn cancel_vinyl_pending_start(&mut self) {
        if !self.vinyl_pending_start {
            return;
        }
        self.vinyl_pending_start = false;
        if let Some(index) = self.vinyl_view_index() {
            self.states[index].renderer.cancel_vinyl_tonearm();
        }
    }

    /// Направление активной перемотки удержанием NEXT/PREV в окне «винил»:
    /// `+1` — вперёд, `-1` — назад, `0` — удержания нет.
    ///
    /// Диск ускоряется только после первого срабатывания автоповтора
    /// (`repeated`): короткое нажатие — переключение трека, а не перемотка,
    /// и раскручивать пластинку ради клика нельзя. Повтор, снятый на границе
    /// плейлиста (`next` — `None`), позицию больше не двигает, поэтому и
    /// ускорения нет.
    fn vinyl_seek_direction(&self) -> i8 {
        let Some(hold) = self.hold.as_ref() else {
            return 0;
        };
        if !HoldRepeat::is_seek(hold.action) || !hold.repeated || hold.next.is_none() {
            return 0;
        }
        // Ускорение включает только удержание в самом окне «винил»: кнопки
        // NEXT/PREV главного окна перемотку диска не показывают.
        let on_vinyl = self
            .states
            .iter()
            .any(|state| state.window.id() == hold.window && state.kind == WindowKind::Vinyl);
        if !on_vinyl {
            return 0;
        }
        match hold.action {
            ButtonAction::Next => 1,
            ButtonAction::Previous => -1,
            _ => 0,
        }
    }

    /// Синхронизирует «перемотку» винила: пока NEXT/PREV удерживаются в
    /// мини-режиме, опорный диск с пластинкой ускоряется до скорости
    /// перемотки в направлении удержания (см. [`Self::vinyl_seek_direction`]).
    /// Вызывается на каждом тике цикла событий — состояние удержания меняется
    /// в обработчиках мыши и в автоповторе, а тик после каждого из них.
    pub(crate) fn sync_vinyl_seek(&mut self) {
        let dir = self.vinyl_seek_direction();
        for state in &mut self.states {
            if state.kind == WindowKind::Vinyl && state.renderer.set_vinyl_seek(dir) {
                state.window.request_redraw();
            }
        }
    }

    /// Щелчок кнопки панели «винила» (`audio_vinyl/vinyl_btn.mp3`).
    pub(crate) fn play_vinyl_button_sound(&self) {
        self.audio.play_effect(
            &self.assets.join(VINYL_AUDIO_DIR).join("vinyl_btn.mp3"),
            false,
        );
    }

    /// Начинает поставленный в очередь запуск, когда тонарм коснулся
    /// пластинки. Вызывается на каждом тике цикла событий: если мини-режим
    /// уже покинут, звук начинается сразу, не дожидаясь иглы.
    pub(crate) fn pump_vinyl_pending_start(&mut self) {
        if !self.vinyl_pending_start {
            return;
        }
        match self.vinyl_view_index() {
            // Мини-режим закрыт: тонарм уже не виден, звук играет обычно.
            None => {
                self.vinyl_pending_start = false;
                self.audio.play();
                self.set_playback_ui();
            }
            Some(index) if self.states[index].renderer.vinyl_tonearm_on_record() => {
                self.vinyl_pending_start = false;
                self.audio.play();
                self.set_playback_ui();
                log::info!("vinyl: tonearm on the record, playback started");
            }
            // Игла ещё в пути: ждём следующего тика.
            Some(_) => {}
        }
    }

    // ── Скретч «винила» («диджейский» режим) ─────────────────────────────

    /// Удержание левой кнопки мыши на кольце бороздок: рука берёт пластинку
    /// («диджейский» скретч). Угол диска и позиция звука дальше следуют за
    /// курсором, пока кнопка нажата. Возвращает `true`, если захват случился —
    /// тогда вызывающий не должен обрабатывать нажатие как перетаскивание окна
    /// или обычный клик.
    ///
    /// Захват возможен только на надетый диск с опущенным тонармом: по
    /// пустому шпинделю и с поднятой иглой пластинку не схватишь (левая
    /// кнопка там, как раньше, тянет окно за собой).
    pub(crate) fn start_vinyl_scratch(&mut self, window_id: WindowId) -> bool {
        if self.vinyl_scratch.is_some() {
            return false;
        }
        if !self.is_power_on() || self.playlist.is_empty() {
            return false;
        }
        let Some(index) = self
            .states
            .iter()
            .position(|state| state.window.id() == window_id && state.kind == WindowKind::Vinyl)
        else {
            return false;
        };
        let cursor = self.states[index].cursor;
        if !self.states[index].renderer.vinyl_scratch_at(cursor)
            || !self.states[index].renderer.vinyl_tonearm_on_record()
        {
            return false;
        }
        let angle = self.states[index].renderer.vinyl_scratch_angle(cursor);
        let disc_angle = self.states[index].renderer.vinyl_disk_angle();
        let base = self.audio.position_secs();
        if !self.states[index].renderer.vinyl_scratch_begin() {
            return false;
        }
        let now = Instant::now();
        self.vinyl_scratch = Some(VinylScratch {
            last_angle: angle,
            accumulated: 0.0,
            disc_angle,
            base_position: base,
            pending: base,
            last_sent: base,
            last_move: now,
            last_seek: now,
        });
        self.states[index].window.set_cursor(CursorIcon::Grabbing);
        self.states[index].window.request_redraw();
        log::info!("vinyl: scratch — record in hand");
        true
    }

    /// Движение руки с пластинкой: угол курсора разворачивается в накопленный
    /// поворот, пластинка ставится под этим углом. Позиция звука пересчитывается,
    /// но в аудиодвижок уходит не здесь, а на тике — с троттлингом
    /// (см. `tick_vinyl_scratch`): движения мыши приходят чаще, чем звук
    /// успевает переключаться.
    pub(crate) fn move_vinyl_scratch(&mut self, window_id: WindowId) {
        let angle = {
            let Some(state) = self
                .states
                .iter()
                .find(|state| state.window.id() == window_id)
            else {
                return;
            };
            state.renderer.vinyl_scratch_angle(state.cursor)
        };
        let Some(scratch) = self.vinyl_scratch.as_mut() else {
            return;
        };
        // Развёртка угла через границу ±π: рука, обогнувшая ось, не должна
        // «перепрыгивать» на пол-оборота.
        let mut delta = angle - scratch.last_angle;
        if delta > PI {
            delta -= TAU;
        } else if delta < -PI {
            delta += TAU;
        }
        scratch.accumulated += delta;
        scratch.last_angle = angle;
        // Один оборот руки — одна секунда музыки, делённая на темп строуба:
        // пластинка и звук движутся вместе (паритет с PWA: `vinylScratchPosition`).
        let pitch = self
            .states
            .iter()
            .find(|state| state.window.id() == window_id)
            .map_or(1.0, |state| state.renderer.vinyl_pitch()) as f64;
        let limit = (self.audio.duration_secs() - VINYL_SCRATCH_END_MARGIN).max(0.0);
        let mapped = (scratch.base_position
            + scratch.accumulated as f64 / (VINYL_DISK_SPEED as f64 * pitch))
            .clamp(0.0, limit);
        scratch.pending = mapped;
        scratch.last_move = Instant::now();
        if let Some(state) = self
            .states
            .iter_mut()
            .find(|state| state.window.id() == window_id)
            && state
                .renderer
                .vinyl_scratch_set(scratch.disc_angle + scratch.accumulated)
        {
            state.window.request_redraw();
        }
    }

    /// Отпускание пластинки: последняя позиция уходит в аудиодвижок, мотор
    /// снова правит вращением. `seek` — слать ли позицию: при потере
    /// предусловий (стоп, обесточивание) позиция уже сброшена — досылать
    /// нечего; на паузе позиция сохранена, и seek её закрепляет.
    pub(crate) fn end_vinyl_scratch(&mut self, seek: bool) {
        let Some(scratch) = self.vinyl_scratch.take() else {
            return;
        };
        if seek {
            self.audio.seek_secs(scratch.pending);
        }
        if let Some(state) = self
            .states
            .iter_mut()
            .find(|state| state.kind == WindowKind::Vinyl)
        {
            state.renderer.vinyl_scratch_end();
            state.window.set_cursor(CursorIcon::Default);
            state.window.request_redraw();
        }
        log::info!("vinyl: scratch — record released");
    }

    /// Тик скретча (вызывается на каждом `about_to_wait`): досылает позицию
    /// в аудиодвижок с троттлингом, а при замершей руке закрепляет её —
    /// столл: звук так же замирает, как пластинка под рукой. Если предусловия
    /// захвата потеряны (стоп, обесточивание, смена трека), отпускает
    /// пластинку.
    ///
    /// В веб-«Ноте-203» на iPhone тот же тик, кроме досылки позиции, ведёт
    /// скорость руки (`vinylScratchRateStep`) и шлёт её в `playbackRate`
    /// буферного источника — это намеренное расхождение: Windows-версия
    /// движет звук только seek'ами.
    pub(crate) fn tick_vinyl_scratch(&mut self, now: Instant) {
        if self.vinyl_scratch.is_none() {
            return;
        }
        // Предусловия захвата: питание, надетый диск и тонарм на пластинке.
        // Стоп/пауза/обесточивание снимают иглу с диска — пластинку пора отпустить.
        let healthy = self.is_power_on()
            && !self.playlist.is_empty()
            && self.states.iter().any(|state| {
                state.kind == WindowKind::Vinyl && state.renderer.vinyl_tonearm_on_record()
            });
        if !healthy {
            let paused = self.audio.state() == AudioPlaybackState::Paused;
            self.end_vinyl_scratch(paused);
            return;
        }
        // Позиция уходит в аудиодвижок не чаще VINYL_SCRATCH_SEEK_INTERVAL:
        // и при движении руки (звук следует за ней), и при замершей руке —
        // тот же кусок позиции повторяется, и звук замирает вместе с пластинкой.
        let Some(scratch) = self.vinyl_scratch.as_mut() else {
            return;
        };
        let idle = now.duration_since(scratch.last_move) >= VINYL_SCRATCH_STALL_DELAY;
        let due = now.duration_since(scratch.last_seek) >= VINYL_SCRATCH_SEEK_INTERVAL;
        if due && (idle || scratch.pending != scratch.last_sent) {
            scratch.last_seek = now;
            scratch.last_sent = scratch.pending;
            self.audio.seek_secs(scratch.pending);
        }
    }
}
