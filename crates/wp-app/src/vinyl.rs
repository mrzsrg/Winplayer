//! Мини-режим «винил»: открытие окна и синхронизация его состояния.
//!
//! Цепочка мини-режимов: «кассета → винил → нота». Правый клик по кассете
//! открывает проигрыватель виниловых дисков, правый клик по опорному диску —
//! катушечный магнитофон «Нота-202». Удержание левой кнопки мыши на чёрной
//! области с бороздками — «диджейский» скретч: пластинка берётся рукой, и
//! угол диска с позицией звука следуют за курсором (см. `start_vinyl_scratch`).
//!
//! Звук скретча на Windows ведёт отдельный голос [`AudioPlayer`] с переменной
//! скоростью руки (включая реверс) поверх заранее декодированного буфера
//! трека — как буферный источник на iPhone. Скорость руки оценивается по
//! производной позиции (`vinyl_scratch_rate_step`) и каждый тик уходит в
//! голос; у краёв трека скорость душится в самом голосе. Пока буфера нет
//! (трек длиннее лимита или ещё декодируется), остаётся запасной путь:
//! шаги seek с троттлингом и заморозка вывода (`scratch_tick_action`,
//! `AudioCmd::SetScratchFreeze`), чтобы не крутить один и тот же кусок по
//! кругу («вжух-вжух»). DJ-вертушка ведёт свой отдельный голос по тому же
//! буферу текущего трека (`vinyl_dj_rate_step`) и основной вывод не трогает.

use std::f32::consts::{PI, TAU};

use super::*;

/// Принадлежит ли окно семейству «винила» (основное или DJ).
fn is_vinyl_kind(kind: WindowKind) -> bool {
    matches!(kind, WindowKind::Vinyl | WindowKind::VinylDj)
}

impl App {
    /// Открывает проигрыватель виниловых дисков поверх мини-режима.
    ///
    /// Вызывается правым кликом по кассете. Окно создаётся один раз и дальше
    /// только показывается/скрывается: так сохраняются угол диска, положение
    /// тонарма и название трека.
    pub(crate) fn open_vinyl_view(&mut self, event_loop: &ActiveEventLoop) {
        for kind in [WindowKind::Vinyl, WindowKind::VinylDj] {
            if !self.states.iter().any(|state| state.kind == kind) {
                match create_state(event_loop, &self.gpu, kind) {
                    Ok(state) => self.states.push(state),
                    Err(error) => {
                        log::error!("failed to create {} window: {error:#}", kind.title());
                        return;
                    }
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
        let (pitch, pitch_level) = self
            .states
            .iter()
            .find(|state| state.kind == WindowKind::Vinyl)
            .map(|state| {
                (
                    state.renderer.vinyl_pitch(),
                    state.renderer.vinyl_pitch_level(),
                )
            })
            .unwrap_or((1.0, wp_ui::VINYL_PITCH_NEUTRAL));
        let playback = match self.audio.state() {
            AudioPlaybackState::Playing => wp_ui::PlaybackState::Playing,
            AudioPlaybackState::Paused => wp_ui::PlaybackState::Paused,
            AudioPlaybackState::Stopped => wp_ui::PlaybackState::Stopped,
        };
        let volume = self.audio.volume();
        let dj_volume = self.audio.dj_volume();
        let mut main_position = None;
        for state in &mut self.states {
            if !is_vinyl_kind(state.kind) {
                continue;
            }
            state.renderer.set_vinyl_power(power_on);
            state.renderer.set_vinyl_tracks(tracks);
            state.renderer.set_vinyl_title(&title);
            // Музыка могла играть ещё до входа в мини-режим: тонарм и подсветка
            // подтягиваются к плееру.
            state.renderer.set_playback(playback);
            state.renderer.set_vinyl_pitch_level(pitch_level);
            // Громкость у окон независимая: основной «винил» показывает
            // громкость трека, DJ-вертушка — свою громкость голоса DJ.
            if state.kind == WindowKind::Vinyl {
                state.renderer.set_vinyl_volume(volume);
            } else {
                state.renderer.set_vinyl_volume(dj_volume);
            }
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
            let position = if state.kind == WindowKind::Vinyl {
                let (x, y) = reference
                    .map(|rect| {
                        (
                            rect[0] + ((rect[2] - rect[0]) - width as i32) / 2,
                            rect[1] + ((rect[3] - rect[1]) - height as i32) / 2,
                        )
                    })
                    .unwrap_or_else(|| {
                        state
                            .window
                            .outer_position()
                            .map(|pos| (pos.x, pos.y))
                            .unwrap_or((10, 10))
                    });
                main_position = Some((x, y, width as i32, height as i32));
                Some((x, y))
            } else if let Some((x, y, width, _height)) = main_position {
                // DJ-вертушка примыкает вплотную к основному окну: вместе они
                // выглядят как одна установка и перетаскиваются как группа.
                Some((x + width, y))
            } else {
                None
            };
            if let Some((x, y)) = position {
                state.window.set_outer_position(PhysicalPosition::new(x, y));
            }
            state.window.set_visible(true);
            if state.kind == WindowKind::Vinyl {
                state.window.focus_window();
            }
            state.window.request_redraw();
        }
        // Вход в мини-режим: темп звука подтягивается к ручке строуба
        // (обычно 1.0). Так после «Ноты» с лентой 9,53 см/с винил не играет
        // вполовину медленнее.
        self.audio.set_speed(pitch);
        // В мини-режиме остаются видимыми только окна «винила» (основной и DJ).
        for other in &self.states {
            if !is_vinyl_kind(other.kind) {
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
            if is_vinyl_kind(state.kind) && state.renderer.set_vinyl_tracks(tracks) {
                state.window.request_redraw();
            }
        }
    }

    /// Питание «винила» повторяет питание прибора: вызывается при переключении
    /// и по завершении анимации питания (по образцу `sync_nota_power`).
    pub(crate) fn sync_vinyl_power(&mut self, on: bool) {
        for state in &mut self.states {
            if is_vinyl_kind(state.kind) && state.renderer.set_vinyl_power(on) {
                state.window.request_redraw();
            }
        }
    }

    /// Название трека на этикетке (вызывается из `sync_track_ui`).
    pub(crate) fn sync_vinyl_title(&mut self, title: &str) {
        for state in &mut self.states {
            if is_vinyl_kind(state.kind) && state.renderer.set_vinyl_title(title) {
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
            .any(|state| state.window.id() == hold.window && is_vinyl_kind(state.kind));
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
        // До первой команды скорости пластинка «идёт» с темпа строуба — звук
        // входит в скретч без рывка (паритет с iPhone: `playbackRate`).
        let rate = self.states[index]
            .renderer
            .vinyl_pitch()
            .clamp(-VINYL_SCRATCH_RATE_MAX, VINYL_SCRATCH_RATE_MAX);
        let voice = self.audio.scratch_ready();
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
            stalled: false,
            frozen: !voice,
            rate,
            last_tick: now,
            last_tick_position: base,
            voice,
        });
        // Взятая рукой пластинка сразу умолкает: с готовым буфером звук
        // перехватывает голос скретча, а запасной путь замораживает основной
        // вывод, чтобы трек не доигрывал под пальцем.
        if voice {
            self.audio.scratch_begin(base, rate);
        } else {
            self.audio.set_scratch_freeze(true);
        }
        self.states[index].window.set_cursor(CursorIcon::Grabbing);
        self.states[index].window.request_redraw();
        log::info!("vinyl: scratch — record in hand (voice={voice})");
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
        let duration = self.audio.duration_secs();
        let limit = if duration > VINYL_SCRATCH_END_MARGIN {
            duration - VINYL_SCRATCH_END_MARGIN
        } else {
            // Длительность ещё неизвестна: позицию не уводим в никуда.
            scratch.base_position
        };
        let mapped = (scratch.base_position
            + scratch.accumulated as f64 / (VINYL_DISK_SPEED as f64 * pitch))
            .clamp(0.0, limit.max(0.0));
        scratch.pending = mapped;
        scratch.last_move = Instant::now();
        // Рука снова движется: столл снят, а замороженный вывод разморозит
        // тик вместе с ближайшим seek'ом (см. `tick_vinyl_scratch`).
        scratch.stalled = false;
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
        if scratch.voice {
            // Голос коротко затухает, а основной вывод «приклеивается» к его
            // фактической позиции (если рука отпустила голос рядом с ней) или
            // переходит на позицию руки — всё решает аудиодвижок.
            self.audio.scratch_end(scratch.pending, seek);
        } else {
            if seek {
                self.audio.seek_secs(scratch.pending);
            }
            // Сначала seek на последнюю позицию, затем снятие заморозки: иначе
            // вывод успел бы доиграть старый кусок до перемотки.
            if scratch.frozen {
                self.audio.set_scratch_freeze(false);
            }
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

    // ── Ручное вращение DJ-пластинки: голос скретча текущего трека ────────

    /// Удержание левой кнопки на бороздках DJ-пластинки: берём её в руку.
    /// В отличие от основного «винила», здесь нет позиции руки для основного
    /// трека: DJ-голос читает тот же буфер текущего трека с текущей позиции
    /// и переменной скоростью, не останавливая и не сбивая основной вывод.
    pub(crate) fn start_vinyl_dj_scratch(&mut self, window_id: WindowId) -> bool {
        if self.vinyl_dj_scratch.is_some() {
            return false;
        }
        if !self.is_power_on() || self.playlist.is_empty() {
            return false;
        }
        let Some(index) = self
            .states
            .iter()
            .position(|state| state.window.id() == window_id && state.kind == WindowKind::VinylDj)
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
        if !self.states[index].renderer.vinyl_scratch_begin() {
            return false;
        }
        let now = Instant::now();
        let base = self.audio.position_secs();
        let voice = self.audio.scratch_ready();
        self.vinyl_dj_scratch = Some(VinylDjScratch {
            last_angle: angle,
            accumulated: 0.0,
            disc_angle,
            rate: 0.0,
            last_tick: now,
            last_tick_angle: 0.0,
            voice,
        });
        if voice {
            self.audio.dj_scratch_start(base, 0.0);
        }
        let state = &mut self.states[index];
        state.window.set_cursor(CursorIcon::Grabbing);
        state.window.request_redraw();
        log::info!("vinyl dj: scratch — record in hand (voice={voice})");
        true
    }

    /// Движение руки с DJ-пластинкой: накапливаем поворот и ставим диск под
    /// этим углом. Голос DJ обновляется на тике (`tick_vinyl_dj_scratch`).
    pub(crate) fn move_vinyl_dj_scratch(&mut self, window_id: WindowId) {
        let angle =
            {
                let Some(state) = self.states.iter().find(|state| {
                    state.window.id() == window_id && state.kind == WindowKind::VinylDj
                }) else {
                    return;
                };
                state.renderer.vinyl_scratch_angle(state.cursor)
            };
        let Some(scratch) = self.vinyl_dj_scratch.as_mut() else {
            return;
        };
        let mut delta = angle - scratch.last_angle;
        if delta > PI {
            delta -= TAU;
        } else if delta < -PI {
            delta += TAU;
        }
        scratch.accumulated += delta;
        scratch.last_angle = angle;
        if let Some(state) = self
            .states
            .iter_mut()
            .find(|state| state.window.id() == window_id && state.kind == WindowKind::VinylDj)
            && state
                .renderer
                .vinyl_scratch_set(scratch.disc_angle + scratch.accumulated)
        {
            state.window.request_redraw();
        }
    }

    /// Отпускание DJ-пластинки: её голос коротко затухает, диск остаётся под
    /// последним углом (мотора у DJ-вертушки нет).
    pub(crate) fn end_vinyl_dj_scratch(&mut self) {
        if self.vinyl_dj_scratch.take().is_none() {
            return;
        }
        self.audio.dj_scratch_end();
        if let Some(state) = self
            .states
            .iter_mut()
            .find(|state| state.kind == WindowKind::VinylDj)
        {
            state.renderer.vinyl_scratch_end();
            state.window.set_cursor(CursorIcon::Default);
            state.window.request_redraw();
        }
        log::info!("vinyl dj: scratch — record released");
    }

    /// Тик ручного вращения DJ-пластинки: оцениваем скорость руки по
    /// накопленному углу и отдаём её голосу скретча текущего трека. Если
    /// буфер трека догрузился уже во время жеста, подхватываем звук с
    /// текущей позиции. Если предусловия потеряны (питание, трек, игла),
    /// отпускаем пластинку.
    pub(crate) fn tick_vinyl_dj_scratch(&mut self, now: Instant) {
        if self.vinyl_dj_scratch.is_none() {
            return;
        }
        let healthy = self.is_power_on()
            && !self.playlist.is_empty()
            && self.states.iter().any(|state| {
                state.kind == WindowKind::VinylDj && state.renderer.vinyl_tonearm_on_record()
            });
        if !healthy {
            self.end_vinyl_dj_scratch();
            return;
        }
        let Some(scratch) = self.vinyl_dj_scratch.as_mut() else {
            return;
        };
        let dt = now
            .saturating_duration_since(scratch.last_tick)
            .as_secs_f64()
            .clamp(0.0, 0.05);
        let delta = scratch.accumulated - scratch.last_tick_angle;
        scratch.last_tick = now;
        scratch.last_tick_angle = scratch.accumulated;
        scratch.rate = vinyl_dj_rate_step(scratch.rate, delta, dt);
        let rate = scratch.rate;
        if !scratch.voice && self.audio.scratch_ready() {
            scratch.voice = true;
            let position = self.audio.position_secs();
            self.audio.dj_scratch_start(position, rate);
            log::info!("vinyl dj: scratch — voice picked up mid-gesture at {position:.2}s");
        }
        self.audio.dj_scratch_set_rate(rate);
    }

    /// Тик скретча (вызывается на каждом `about_to_wait`): досылает позицию
    /// в аудиодвижок с троттлингом, а при замершей руке закрепляет её —
    /// столл: звук так же замирает, как пластинка под рукой. Если предусловия
    /// захвата потеряны (стоп, обесточивание, смена трека), отпускает
    /// пластинку.
    ///
    /// Скорость руки — производная позиции звука по времени (секунд трека за
    /// секунду): сглаженная [`vinyl_scratch_rate_step`], она каждый тик уходит
    /// в голос скретча (или в `playbackRate` буферного источника на iPhone).
    /// Запасной путь без буфера, как и прежде, досылает позицию seek'ами с
    /// троттлингом и закрепляет столл заморозкой вывода.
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
        let Some(scratch) = self.vinyl_scratch.as_mut() else {
            return;
        };
        let dt = now
            .saturating_duration_since(scratch.last_tick)
            .as_secs_f64()
            .clamp(0.0, 0.05);
        scratch.rate = vinyl_scratch_rate_step(
            scratch.rate,
            scratch.pending,
            scratch.last_tick_position,
            dt,
        );
        scratch.last_tick = now;
        scratch.last_tick_position = scratch.pending;
        // Буфер мог догрузиться, пока рука уже держит пластинку: сразу
        // перехватываем звук голосом с текущей точки, а не ждём нового
        // захвата (иначе первый скретч после открытия трека молчит).
        if !scratch.voice && self.audio.scratch_ready() {
            scratch.voice = true;
            scratch.stalled = false;
            scratch.frozen = false;
            let position = scratch.pending;
            let rate = scratch.rate;
            self.audio.scratch_begin(position, rate);
            log::info!("vinyl: scratch — voice picked up mid-gesture at {position:.2}s");
        }
        let voice = scratch.voice;
        let rate = scratch.rate;
        if voice {
            // Звук ведёт голос: скорость руки меняет его `playbackRate`
            // каждый тик, а позиция руки остаётся опорной для учёта у краёв.
            self.audio.scratch_set_rate(rate);
            return;
        }
        // Позиция уходит в аудиодвижок не чаще VINYL_SCRATCH_SEEK_INTERVAL.
        // Замершая рука закрепляется один раз (последний seek + заморозка
        // вывода): повторять seek на той же позиции нельзя — вывод играл бы
        // один и тот же кусок по кругу, это и есть «вжух-вжух». Заморозка
        // держит звук неподвижно, пока рука снова не двинется.
        let moved = scratch.pending != scratch.last_sent;
        let idle = now.saturating_duration_since(scratch.last_move) >= VINYL_SCRATCH_STALL_DELAY;
        let due = now.saturating_duration_since(scratch.last_seek) >= VINYL_SCRATCH_SEEK_INTERVAL;
        let action = scratch_tick_action(scratch.stalled, scratch.frozen, moved, idle, due);
        if action == ScratchAction::None {
            return;
        }
        scratch.last_seek = now;
        scratch.last_sent = scratch.pending;
        self.audio.seek_secs(scratch.pending);
        match action {
            ScratchAction::None => {}
            ScratchAction::Seek => {}
            ScratchAction::Stall => {
                scratch.stalled = true;
                if !scratch.frozen {
                    scratch.frozen = true;
                    self.audio.set_scratch_freeze(true);
                }
            }
            ScratchAction::Resume => {
                scratch.frozen = false;
                self.audio.set_scratch_freeze(false);
            }
        }
    }
}

/// Шаг оценки скорости руки для скретча: `rate` — прошлая сглаженная
/// скорость, `position` и `previous_position` — позиция звука (с) на текущем
/// и прошлом тике, `dt` — время между тиками (с). Возвращает новую скорость
/// (секунд трека за секунду, знак — направление). Паритет:
/// `vinylScratchRateStep` в `mobile/nota/src/vinyl.ts`.
pub(crate) fn vinyl_scratch_rate_step(
    rate: f32,
    position: f64,
    previous_position: f64,
    dt: f64,
) -> f32 {
    if !dt.is_finite() || dt <= 0.0005 {
        return rate;
    }
    let raw = ((position - previous_position) / dt).clamp(
        -VINYL_SCRATCH_RATE_MAX as f64,
        VINYL_SCRATCH_RATE_MAX as f64,
    );
    let blend = 1.0 - (-dt / VINYL_SCRATCH_RATE_TAU).exp();
    let mut next = rate as f64 + (raw - rate as f64) * blend;
    if raw.abs() < VINYL_SCRATCH_RATE_EPS && next.abs() < VINYL_SCRATCH_RATE_EPS {
        next = 0.0;
    }
    next.clamp(
        -VINYL_SCRATCH_RATE_MAX as f64,
        VINYL_SCRATCH_RATE_MAX as f64,
    ) as f32
}

/// Шаг оценки скорости руки для DJ-пластинки: `delta` — поворот
/// руки (рад) за `dt` секунд, результат — сглаженная скорость относительно
/// штатных 33⅓ об/с (знак — направление, реверс отрицательный).
pub(crate) fn vinyl_dj_rate_step(rate: f32, delta_angle: f32, dt: f64) -> f32 {
    if !dt.is_finite() || dt <= 0.0005 {
        return rate;
    }
    let raw = (delta_angle as f64 / dt / VINYL_DISK_SPEED as f64).clamp(
        -VINYL_SCRATCH_RATE_MAX as f64,
        VINYL_SCRATCH_RATE_MAX as f64,
    );
    let blend = 1.0 - (-dt / VINYL_SCRATCH_RATE_TAU).exp();
    let mut next = rate as f64 + (raw - rate as f64) * blend;
    if raw.abs() < VINYL_SCRATCH_RATE_EPS && next.abs() < VINYL_SCRATCH_RATE_EPS {
        next = 0.0;
    }
    next.clamp(
        -VINYL_SCRATCH_RATE_MAX as f64,
        VINYL_SCRATCH_RATE_MAX as f64,
    ) as f32
}

/// Что сделать на тике скретча «винила»: ничего, просто дослать позицию,
/// закрепить столл (seek + заморозка вывода) или возобновить звук после
/// столла (seek + разморозка). Столл закрепляется один раз: повторные seek'и
/// на ту же позицию заставляли вывод крутить один и тот же кусок по кругу
/// («вжух-вжух»).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScratchAction {
    None,
    Seek,
    Stall,
    Resume,
}

/// Решение тика скретча по состоянию руки и вывода (чистая функция — тесты
/// в `crates/wp-app/src/tests.rs`). Приоритет у столла: даже если позиция
/// только что изменилась, но рука уже замерла, закрепляем её с заморозкой.
pub(crate) fn scratch_tick_action(
    stalled: bool,
    frozen: bool,
    moved: bool,
    idle: bool,
    due: bool,
) -> ScratchAction {
    if !due || stalled || !(moved || idle) {
        return ScratchAction::None;
    }
    if idle {
        ScratchAction::Stall
    } else if frozen {
        ScratchAction::Resume
    } else {
        ScratchAction::Seek
    }
}
