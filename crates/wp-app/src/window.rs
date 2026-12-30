//! Окна: стартовая раскладка, показ/скрытие, перетаскивание, ресайз и привязки.

use super::*;

impl App {
    /// Складывает главное окно и плейлист «стопкой»: плейлист стоит вплотную
    /// под главным окном (без зазора) и выровнен по его центру.
    ///
    /// Размеры окон не подгоняются друг под друга. У плейлиста собственные
    /// пропорции макета (2590×2981 — портретное полотно `playlist.psd`), и
    /// растягивание его до размеров главного окна (ландшафт 3007×1189)
    /// сплющивало скин: в списке оставалось две строки вместо восемнадцати,
    /// а нижний блок с кнопками уезжал вверх за пределы окна.
    ///
    /// Группа центрируется в рабочей области монитора — без панели задач,
    /// иначе нижняя грань плейлиста прячется под ней. Вызывается один раз
    /// при старте, после того как плейлист открыт.
    pub(crate) fn arrange_startup_windows(&mut self, event_loop: &ActiveEventLoop) {
        let Some(main) = self
            .states
            .iter()
            .find(|state| state.kind == WindowKind::Main)
        else {
            return;
        };
        let dpi = main.window.scale_factor();
        let main_size = main.window.inner_size();
        if main_size.width == 0 || main_size.height == 0 {
            return;
        }
        let width = main_size.width as i32;
        let height = main_size.height as i32;
        // Скрытый плейлист не участвует в раскладке: иначе главное окно
        // центрировалось бы вместе с пустым местом под ним.
        let playlist_visible = self.states.iter().any(|state| {
            state.kind == WindowKind::Playlist && state.window.is_visible() == Some(true)
        });
        let (playlist_width, playlist_height) = if playlist_visible {
            // Плейлист остаётся в размере своего макета (см. `window_layout`).
            let (_, playlist_size) = window_layout(WindowKind::Playlist);
            (
                (playlist_size.width * dpi).round() as i32,
                (playlist_size.height * dpi).round() as i32,
            )
        } else {
            (0, 0)
        };
        let group_width = width.max(playlist_width);
        let group_height = height + playlist_height;

        // Отступ от краёв берём по рабочей области: winit отдаёт полный
        // размер монитора, и нижняя грань плейлиста иначе уходит под панель
        // задач.
        let area = monitor_work_area(&main.window)
            .or_else(|| {
                main.window
                    .current_monitor()
                    .or_else(|| event_loop.primary_monitor())
                    .map(|monitor| {
                        let position = monitor.position();
                        let size = monitor.size();
                        [
                            position.x,
                            position.y,
                            position.x + size.width as i32,
                            position.y + size.height as i32,
                        ]
                    })
            })
            .unwrap_or([0, 0, group_width, group_height]);
        let [left, top, right, bottom] = area;
        let x = left + ((right - left) - group_width).max(0) / 2;
        let y = top + ((bottom - top) - group_height).max(0) / 2;
        let main_x = x + (group_width - width) / 2;
        let playlist_x = x + (group_width - playlist_width) / 2;
        let playlist_y = y + height;

        if let Some(main) = self
            .states
            .iter_mut()
            .find(|state| state.kind == WindowKind::Main)
        {
            move_window(&main.window, main_x, y);
        }
        if playlist_visible
            && let Some(playlist) = self
                .states
                .iter_mut()
                .find(|state| state.kind == WindowKind::Playlist)
        {
            let _ = playlist.window.request_inner_size(PhysicalSize::new(
                playlist_width as u32,
                playlist_height as u32,
            ));
            move_window(&playlist.window, playlist_x, playlist_y);
            playlist.window.request_redraw();
        }
        log::info!(
            target: "wp_app",
            "startup layout: main {width}x{height} at ({main_x}, {y}), playlist {playlist_width}x{playlist_height} at ({playlist_x}, {playlist_y})"
        );
    }

    /// Ставит плейлист вплотную под главным окном, не двигая само главное.
    ///
    /// Нужно, когда плейлист был скрыт в прошлой сессии и создаётся позже:
    /// `window_layout` ставит его справа от главного, а привычное место —
    /// «стопкой» под ним.
    fn place_playlist_under_main(&mut self) {
        let Some((main_position, main_size)) = self
            .states
            .iter()
            .find(|state| state.kind == WindowKind::Main)
            .and_then(|state| {
                state
                    .window
                    .outer_position()
                    .ok()
                    .map(|position| (position, state.window.inner_size()))
            })
        else {
            return;
        };
        let Some(playlist) = self
            .states
            .iter()
            .find(|state| state.kind == WindowKind::Playlist)
        else {
            return;
        };
        let size = playlist.window.inner_size();
        let x = main_position.x + (main_size.width as i32 - size.width as i32) / 2;
        let y = main_position.y + main_size.height as i32;
        move_window(&playlist.window, x, y);
        playlist.window.request_redraw();
    }

    pub(crate) fn toggle_window(&mut self, event_loop: &ActiveEventLoop, kind: WindowKind) {
        if let Some(state) = self.states.iter_mut().find(|state| state.kind == kind) {
            let show = state.window.is_visible() != Some(true);
            state.window.set_visible(show);
            if show {
                state.window.request_redraw();
            }
        } else {
            // Ленивое создание окна при первом показе: не тратим время на
            // инициализацию WGPU и загрузку спрайтов при холодном старте.
            match create_state(event_loop, &self.gpu, kind) {
                Ok(mut state) => {
                    if let Err(error) = state.render_frame() {
                        log::warn!("first render for {} failed: {error:?}", kind.title());
                    }
                    state.window.set_visible(true);
                    state.window.request_redraw();
                    self.states.push(state);
                    let shuffle = self.playlist.shuffle();
                    if kind == WindowKind::Playlist {
                        // Окно плейлиста создаётся лениво, и треки, добавленные
                        // до его открытия (аргументы запуска, drag & drop на
                        // главное окно), иначе не попадали в свежий рендерер —
                        // список выглядел пустым.
                        self.sync_playlist_ui();
                        if let Some(state) = self.states.iter_mut().find(|state| state.kind == kind)
                        {
                            // Восстановленный из сессии RANDOM подсвечивается и
                            // в лениво созданном окне.
                            state.renderer.set_shuffle(shuffle);
                            if let Some(current) = self.playlist.current_index() {
                                state.renderer.select_row(current);
                            }
                            state.window.request_redraw();
                        }
                        // Раскладка `window_layout` ставит плейлист справа;
                        // привычное место — «стопкой» под главным окном.
                        self.place_playlist_under_main();
                    }
                }
                Err(error) => log::error!("failed to create {}: {error:#}", kind.title()),
            }
        }
        // Кнопка PLAYLIST главного окна светится, пока список открыт.
        if kind == WindowKind::Playlist {
            let visible = self
                .states
                .iter()
                .any(|state| state.kind == kind && state.window.is_visible() == Some(true));
            if let Some(main) = self.main_mut() {
                main.renderer.set_playlist_visible(visible);
                main.window.request_redraw();
            }
        }
    }

    /// Показывает окно, создавая его при необходимости. В отличие от
    /// `toggle_window` повторный вызов не скрывает уже открытое окно.
    pub(crate) fn show_window(&mut self, event_loop: &ActiveEventLoop, kind: WindowKind) {
        if let Some(state) = self.states.iter_mut().find(|state| state.kind == kind) {
            state.window.set_visible(true);
            state.window.focus_window();
            state.window.request_redraw();
            return;
        }
        match create_state(event_loop, &self.gpu, kind) {
            Ok(mut state) => {
                if let Err(error) = state.render_frame() {
                    log::warn!("first render for {} failed: {error:?}", kind.title());
                }
                state.window.set_visible(true);
                state.window.focus_window();
                state.window.request_redraw();
                self.states.push(state);
            }
            Err(error) => log::error!("failed to create {}: {error:#}", kind.title()),
        }
    }

    pub(crate) fn toggle_double_size(&mut self) {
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

    pub(crate) fn set_window_scale(&mut self, kind: WindowKind, scale: f64) {
        let Some(state) = self.states.iter_mut().find(|state| state.kind == kind) else {
            return;
        };
        let scale = scale.clamp(SCALE_MIN, SCALE_MAX);
        let dpi = state.window.scale_factor();
        let [base_width, base_height] = state.base_size;
        let width = (base_width as f64 * dpi * scale).round().max(1.0) as u32;
        let height = (base_height as f64 * dpi * scale).round().max(1.0) as u32;
        let target = PhysicalSize::new(width, height);
        state.scale = scale;
        state.renderer.set_scale(scale);
        let _ = state.window.request_inner_size(target);
        state.window.request_redraw();
    }

    pub(crate) fn begin_window_drag(&mut self, window_id: WindowId) {
        let Some(index) = self.state_index(window_id) else {
            return;
        };
        let kind = self.states[index].kind;
        let cursor = self.states[index].cursor;
        let outer = self.states[index]
            .window
            .outer_position()
            .unwrap_or(PhysicalPosition::new(0, 0));
        // Главное окно тянет за собой пристыкованный плейлист, а основная
        // вертушка «винила» — примкнутую DJ-вертушку: вместе они двигаются
        // как одна группа. Саму DJ-вертушку тянем отдельно: при захвате она
        // отлипает от основной, а при отпускании рядом с ней снова
        // примагничивается (`end_window_drag` → `snap_group`).
        let attached = if kind == WindowKind::Main || kind == WindowKind::Vinyl {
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
        // Захват мыши: окно тянется за курсором, но при быстром движении
        // курсор успевает выйти за границу — без захвата CursorMoved
        // прекратился бы и окно «залипло» на полпути.
        capture_cursor(&self.states[index].window, true);
    }

    pub(crate) fn drag_window_move(&mut self, window_id: WindowId) {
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

    pub(crate) fn end_window_drag(&mut self, window_id: WindowId) {
        let Some(index) = self.state_index(window_id) else {
            return;
        };
        capture_cursor(&self.states[index].window, false);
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

    pub(crate) fn begin_window_resize(&mut self, window_id: WindowId, edge: ResizeEdge) {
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
            edge,
            start_cursor,
            start_outer: outer,
            start_size,
            attached,
            last_apply: Instant::now(),
        });
        // Первый кадр после нажатия нужен сразу, без ожидания шага
        // [`RESIZE_FRAME`].
        self.states[index].last_frame = Instant::now()
            .checked_sub(RESIZE_FRAME)
            .unwrap_or_else(Instant::now);
        self.states[index].window.focus_window();
        self.states[index].window.set_cursor(match edge {
            ResizeEdge::Corner => CursorIcon::NwseResize,
            ResizeEdge::Bottom => CursorIcon::NsResize,
        });
        // Без захвата мыши ресайз обрывается, как только курсор выходит за
        // границу окна (угол с фиксированными пропорциями не может успевать
        // за мышью на обеих осях сразу).
        capture_cursor(&self.states[index].window, true);
    }

    /// Изменение размера по движению мыши (с троттлингом).
    ///
    /// События `CursorMoved` приходят сотни раз в секунду; применять размер на
    /// каждое из них бессмысленно — очередь событий забивается, и окно начинает
    /// отставать от курсора. Поэтому размер применяется не чаще, чем раз в
    /// [`RESIZE_STEP`], а отложенное положение доводится в `about_to_wait`.
    pub(crate) fn resize_window_move(&mut self, window_id: WindowId) {
        self.apply_window_resize(window_id, false);
    }

    /// Применяет размер по текущему положению курсора.
    /// `force` — применить немедленно, не глядя на троттлинг (отпускание мыши).
    pub(crate) fn apply_window_resize(&mut self, window_id: WindowId, force: bool) {
        let Some(index) = self.state_index(window_id) else {
            return;
        };
        let Some(resize) = self.states[index].resize.clone() else {
            return;
        };
        if !force && resize.last_apply.elapsed() < RESIZE_STEP {
            return;
        }
        let Some(cursor) = global_cursor_position() else {
            log::debug!("resize: global cursor position unavailable, keeping current size");
            return;
        };
        let dx = cursor.x - resize.start_cursor.x;
        let dy = cursor.y - resize.start_cursor.y;
        if dx == 0 && dy == 0 {
            return;
        }
        let dpi = self.states[index].window.scale_factor();
        let [base_width, base_height] = self.states[index].base_size;

        if resize.edge == ResizeEdge::Bottom {
            // Нижняя грань: меняется только высота. Ширина и левый верхний
            // угол окна остаются прежними, поэтому окно можно и сжимать,
            // и растягивать по вертикали.
            let min_height = (base_height as f64 * dpi * SCALE_MIN).round().max(1.0) as i64;
            let max_height = (base_height as f64 * dpi * SCALE_MAX).round().max(1.0) as i64;
            let height =
                (resize.start_size.height as i64 + dy as i64).clamp(min_height, max_height) as u32;
            let target = PhysicalSize::new(resize.start_size.width, height);
            if self.states[index].window.inner_size() == target {
                return;
            }
            let _ = self.states[index].window.request_inner_size(target);
            pin_window_origin(&self.states[index], resize.start_outer);
            if let Some(active) = self.states[index].resize.as_mut() {
                active.last_apply = Instant::now();
            }
            self.request_resize_frame(index);

            let delta_height = height as i32 - resize.start_size.height as i32;
            let bottom = resize.start_outer.y + resize.start_size.height as i32;
            for (member, start_position) in &resize.attached {
                // Сдвигаем только соседей, приклеенных снизу.
                if start_position.y < bottom - 2 {
                    continue;
                }
                if let Some(state) = self.states.iter().find(|state| state.kind == *member) {
                    state.window.set_outer_position(PhysicalPosition::new(
                        start_position.x,
                        start_position.y + delta_height,
                    ));
                }
            }
            return;
        }

        // Правый нижний угол: пропорционально масштабируем текущий размер
        // окна. Если высота до этого менялась нижней гранью, пропорции
        // сохраняются (без скачка к исходному соотношению сторон).
        let start_width = resize.start_size.width.max(1) as f64;
        let start_height = resize.start_size.height.max(1) as f64;
        let min_width = base_width as f64 * dpi * SCALE_MIN;
        let min_height = base_height as f64 * dpi * SCALE_MIN;
        let max_width = base_width as f64 * dpi * SCALE_MAX;
        let max_height = base_height as f64 * dpi * SCALE_MAX;
        let factor_min = (min_width / start_width).max(min_height / start_height);
        let factor_max = (max_width / start_width).min(max_height / start_height);
        // Пропорции жёстко зафиксированы, поэтому удержать угол ровно под
        // курсором на обеих осях нельзя. Берём ось, которую тянут сильнее:
        // по ней угол идёт точно за мышью, а вторая ось уходит внутрь окна
        // (курсор остаётся над окном). Среднее по осям давало половинный ход
        // и угол «убегал» от курсора даже при обычном перетаскивании.
        let rel_x = dx as f64 / start_width;
        let rel_y = dy as f64 / start_height;
        let rel = if rel_x.abs() >= rel_y.abs() {
            rel_x
        } else {
            rel_y
        };
        let factor: f64 = (1.0_f64 + rel).max(factor_min).min(factor_max);
        let width = (start_width * factor).round().max(1.0) as u32;
        let height = (start_height * factor).round().max(1.0) as u32;
        let scale = (width as f64 / (base_width as f64 * dpi)).clamp(SCALE_MIN, SCALE_MAX);
        let target = PhysicalSize::new(width, height);
        if self.states[index].scale == scale && self.states[index].window.inner_size() == target {
            return;
        }
        self.states[index].scale = scale;
        let _ = self.states[index].window.request_inner_size(target);
        pin_window_origin(&self.states[index], resize.start_outer);
        if let Some(active) = self.states[index].resize.as_mut() {
            active.last_apply = Instant::now();
        }
        self.request_resize_frame(index);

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

    /// Просит кадр после изменения размера окна.
    ///
    /// Пока окно тянут за угол, кадр запрашивается не чаще, чем раз в
    /// [`RESIZE_FRAME`]: контур окна и так едет за курсором, а полный кадр
    /// (`surface` + отрисовка + `present`) занимает целый интервал вертикальной
    /// синхронизации и задерживает очередь событий мыши. Решение о том, рисовать
    /// ли кадр, принимает обработчик `RedrawRequested` (см. `frame_due`):
    /// `WM_PAINT` приходит и сам, на каждое изменение размера окна.
    ///
    /// Вне перетаскивания кадр запрашивается сразу: обычный `Resized` (смена
    /// скина, стартовый размер, разворот окна) должен быть виден без задержки.
    pub(crate) fn request_resize_frame(&mut self, index: usize) {
        let live = self.live_resize();
        let due = !live || self.states[index].last_frame.elapsed() >= RESIZE_FRAME;
        if due {
            self.states[index].window.request_redraw();
        }
    }

    /// Идёт ли живое изменение размера хотя бы одного окна.
    pub(crate) fn live_resize(&self) -> bool {
        self.states.iter().any(|state| state.resize.is_some())
    }

    /// Пора ли рисовать кадр.
    ///
    /// Пока хоть одно окно тянут за угол, кадры ограничиваются интервалом
    /// [`RESIZE_FRAME`] у **всех** окон: соседние окна в это время только
    /// переезжают (их содержимое не меняется), а полная перерисовка каждого из
    /// них занимает очередь событий и мешает применять новый размер.
    ///
    /// `true` — рисовать (и запомнить момент кадра), `false` — пропустить.
    pub(crate) fn frame_due(&mut self, index: usize) -> bool {
        if !self.live_resize() {
            return true;
        }
        if self.states[index].last_frame.elapsed() < RESIZE_FRAME {
            return false;
        }
        self.states[index].last_frame = Instant::now();
        true
    }

    /// Доводит размер окна до последнего положения курсора, если шаг
    /// троттлинга уже истёк: события мыши приходят чаще, чем раз в
    /// [`RESIZE_STEP`], и часть из них не применяется сразу.
    ///
    /// Возвращает `true`, пока хотя бы одно окно ещё тянется за угол.
    pub(crate) fn flush_window_resize(&mut self) -> bool {
        let now = Instant::now();
        let pending: Vec<WindowId> = self
            .states
            .iter()
            .filter(|state| {
                state.resize.as_ref().is_some_and(|resize| {
                    now.saturating_duration_since(resize.last_apply) >= RESIZE_STEP
                })
            })
            .map(|state| state.window.id())
            .collect();
        for window_id in pending {
            self.apply_window_resize(window_id, false);
        }
        self.states.iter().any(|state| state.resize.is_some())
    }

    pub(crate) fn end_window_resize(&mut self, window_id: WindowId) {
        let Some(index) = self.state_index(window_id) else {
            return;
        };
        if self.states[index].resize.is_none() {
            return;
        }
        // Последнее положение курсора могло не примениться из-за троттлинга —
        // доводим размер до него и отпускаем захват мыши.
        self.apply_window_resize(window_id, true);
        capture_cursor(&self.states[index].window, false);
        self.states[index].resize = None;
        // Во время перетаскивания надписи растягивались сэмплером: собираем
        // текстовую текстуру заново под итоговый размер окна.
        self.states[index].renderer.finalize_resize();
        // После отпускания мышь обычно остаётся на той же грани — сразу
        // выставляем правильный курсор, не дожидаясь следующего CursorMoved.
        let state = &mut self.states[index];
        let zone = resize_zone(
            state.kind,
            state.window.inner_size(),
            state.scale,
            state.window.scale_factor(),
            state.cursor,
        );
        state.resize_hover = zone;
        state.window.set_cursor(match zone {
            Some(ResizeEdge::Corner) => CursorIcon::NwseResize,
            Some(ResizeEdge::Bottom) => CursorIcon::NsResize,
            None => CursorIcon::Default,
        });
        state.window.request_redraw();
    }

    pub(crate) fn move_group(&mut self, group: &[WindowKind], dx: i32, dy: i32) {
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

    pub(crate) fn rect_of(&self, kind: WindowKind) -> Option<[i32; 4]> {
        let state = self.states.iter().find(|state| state.kind == kind)?;
        if state.window.is_visible() != Some(true) {
            return None;
        }
        // Реальные габариты окна: `winit::outer_position` — кеш, который
        // обновляется по `WM_WINDOWPOSCHANGED`, и после асинхронного
        // `set_outer_position` отдаёт старое место (окно «переезжает» позже).
        if let Some(rect) = window_rect(&state.window) {
            return Some(rect);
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
    pub(crate) fn attached_group(&self, kind: WindowKind) -> Vec<WindowKind> {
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

    pub(crate) fn touching(&self, left: WindowKind, right: WindowKind) -> bool {
        let (Some(a), Some(b)) = (self.rect_of(left), self.rect_of(right)) else {
            return false;
        };
        let vertical = (a[2] - b[0]).abs() <= 2 || (b[2] - a[0]).abs() <= 2;
        let horizontal = (a[3] - b[1]).abs() <= 2 || (b[3] - a[1]).abs() <= 2;
        let overlap_y = a[1] <= b[3] && b[1] <= a[3];
        let overlap_x = a[0] <= b[2] && b[0] <= a[2];
        (vertical && overlap_y) || (horizontal && overlap_x)
    }

    pub(crate) fn snap_group(&self, dragged: WindowKind, group: &[WindowKind]) -> (i32, i32) {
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
