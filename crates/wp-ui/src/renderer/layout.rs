//! Геометрия и указатель: раскладка, hit-test, перетаскивание.

use super::*;

impl Renderer {
    /// Design-размер окна.
    ///
    /// Для главного окна и кассеты — фиксированное полотно PSD. У окон со
    /// списком (плейлист и библиотека) высота макета следует за пропорциями
    /// окна: ширина окна неизменна, а высоту пользователь меняет нижней гранью.
    /// Благодаря этому масштаб по X и по Y совпадает, и кнопки/шрифты не
    /// расплющиваются в овалы при растягивании, а растущая высота уходит в
    /// список строк (см. `playlist_dy`).
    pub(crate) fn refresh_design_size(&mut self) {
        let base = self
            .kassette
            .as_ref()
            .and_then(|state| state.current_spec().map(|spec| spec.canvas))
            .unwrap_or_else(|| self.kind.design_size());
        self.design_size = base;
        if !self.kind.is_list() {
            return;
        }
        let width = self.size.width.max(1) as f32;
        let height = self.size.height.max(1) as f32;
        self.design_size = [
            base[0],
            (base[0] * height / width).clamp(PL_MIN_HEIGHT, PL_MAX_HEIGHT),
        ];
    }

    /// Сдвиг нижнего блока плейлиста относительно базового макета.
    pub(crate) fn playlist_dy(&self) -> f32 {
        self.design_size[1] - PL_BASE_HEIGHT
    }

    /// Верхняя граница неподвижного нижнего блока (кнопки, время).
    pub(crate) fn playlist_footer_top(&self) -> f32 {
        PL_LIST_BOTTOM + self.playlist_dy()
    }

    /// Сколько строк треков полностью помещается между шапкой и нижним блоком.
    ///
    /// Считается по фактической высоте окна, а не по константе: иначе у
    /// библиотеки (высота окна совпадает с макетом) в поле папок оставалась
    /// незанятой нижняя четверть — 14 строк по 120 design-единиц в области
    /// 333…2538, где помещается 18 строк. `PL_VISIBLE_ROWS` остаётся запасным
    /// значением для окон без списка.
    pub(crate) fn visible_rows(&self) -> usize {
        if !self.kind.is_list() {
            return PL_VISIBLE_ROWS;
        }
        list_rows(self.design_size[1])
    }

    /// Сдвигает элемент нижнего блока вместе с ним; шапка и список остаются на месте.
    pub(crate) fn layout_rect(&self, rect: [f32; 4]) -> [f32; 4] {
        if self.kind.is_list() && rect[1] >= PL_LIST_BOTTOM {
            [rect[0], rect[1] + self.playlist_dy(), rect[2], rect[3]]
        } else {
            rect
        }
    }

    /// Положение спрайта `balance_lvl` на шкале баланса в ЖК-дисплее.
    ///
    /// Баланс хранится как 0..1 (0.5 — центр), шкала состоит из 9 рисок,
    /// поэтому бегунок всегда стоит строго на одной из них: индекс 0 —
    /// крайний левый, 4 — центр, 8 — крайний правый.
    pub(crate) fn balance_level_rect(&self) -> [f32; 4] {
        let index = balance_level_index(self.display.balance);
        [
            BALANCE_LEVEL_X[index],
            BALANCE_LEVEL_Y,
            BALANCE_LEVEL_SIZE[0],
            BALANCE_LEVEL_SIZE[1],
        ]
    }

    /// Дорожка скролла: начинается под шапкой и тянется до нижнего блока,
    /// т.е. на всю область списка (в библиотеке — на всю высоту поля папок).
    pub(crate) fn scroll_track_rect(&self) -> [f32; 4] {
        if !self.kind.is_list() {
            return PL_SCROLL_TRACK;
        }
        let top = PL_SCROLL_TRACK[1];
        let bottom = (self.playlist_footer_top() - PL_SCROLL_TRACK_GAP).max(top + PL_ROW_RECT[3]);
        [PL_SCROLL_TRACK[0], top, PL_SCROLL_TRACK[2], bottom - top]
    }

    /// Геометрия бегунка скролла в design-координатах.
    ///
    /// Высота пропорциональна доле видимых строк, положение — текущей
    /// прокрутке, поэтому бегунок соответствует тому, что показано в списке
    /// (раньше он был фиксированного размера 58×422 и прыгал по короткому
    /// отрезку дорожки). Если прокручивать нечего, бегунка нет — остаётся
    /// только жёлоб.
    pub(crate) fn scroll_thumb_rect(&self) -> Option<[f32; 4]> {
        let total = self.playlist_rows.len();
        let visible = self.visible_rows().min(total);
        if total <= visible || total == 0 {
            return None;
        }
        let track = self.scroll_track_rect();
        let ratio = (visible as f32 / total as f32).clamp(0.0, 1.0);
        // Кромки (по PL_SCROLL_THUMB_CAP сверху и снизу) не должны
        // наезжать друг на друга даже при очень длинном списке.
        let min_height = PL_SCROLL_THUMB_MIN_HEIGHT
            .max(PL_SCROLL_THUMB_CAP * 2.0)
            .min(track[3]);
        let height = (track[3] * ratio).clamp(min_height, track[3]);
        let span = (track[3] - height).max(0.0);
        let y = track[1] + (self.display.scroll.clamp(0.0, 1.0) * span).round();
        let width = PL_SCROLL_THUMB_WIDTH.max(track[2]);
        let x = track[0] + (track[2] - width) * 0.5;
        Some([x, y, width, height])
    }

    /// После изменения высоты окна список не должен «уезжать» за нижнюю границу.
    pub(crate) fn clamp_playlist_scroll(&mut self) {
        if !self.kind.is_list() {
            return;
        }
        let max_scroll = self.playlist_rows.len().saturating_sub(self.visible_rows());
        if self.playlist_scroll > max_scroll {
            self.playlist_scroll = max_scroll;
        }
        self.sync_scroll_value();
    }

    pub(crate) fn design_point(&self, position: PhysicalPosition<f64>) -> [f32; 2] {
        let width = self.size.width.max(1) as f32;
        let height = self.size.height.max(1) as f32;
        // Дизайн-пространство фиксировано (base_size * DESIGN_SCALE), а окно
        // может быть любого размера — переводим пиксели окна в дизайн-координаты.
        [
            position.x as f32 / width * self.design_size[0],
            position.y as f32 / height * self.design_size[1],
        ]
    }

    pub(crate) fn button_at(&self, point: [f32; 2]) -> Option<usize> {
        self.buttons
            .iter()
            .position(|button| point_in_rect(self.layout_rect(button.rect), point))
    }

    pub(crate) fn control_at(&self, point: [f32; 2]) -> Option<DragTarget> {
        if !self.kind.is_list() {
            return None;
        }
        // Прокручивать нечего — бегунка нет, и зона скролла не перехватывает
        // клики, чтобы они доходили до списка/фона.
        self.scroll_thumb_rect()?;
        // Зона захвата скролла шире самой дорожки: 19 design-единиц — это
        // меньше 5 px окна, попасть в такую полоску мышью нереально.
        let track = self.scroll_track_rect();
        let hit = [
            track[0] - PL_SCROLL_HIT_PADDING,
            track[1],
            track[2] + PL_SCROLL_HIT_PADDING * 2.0,
            track[3],
        ];
        if point_in_rect(hit, point) {
            return Some(DragTarget::PlaylistScroll);
        }
        None
    }

    pub(crate) fn update_drag(&mut self, position: PhysicalPosition<f64>) {
        let Some(target) = self.drag else {
            return;
        };
        let point = self.design_point(position);
        match target {
            DragTarget::PlaylistScroll => {
                let Some(thumb) = self.scroll_thumb_rect() else {
                    return;
                };
                let track = self.scroll_track_rect();
                let span = (track[3] - thumb[3]).max(1.0);
                // Бегунок тянется за курсором с сохранением точки захвата,
                // поэтому он не «прыгает» под мышь при начале перетаскивания.
                let value = ((point[1] - self.scroll_grab - track[1]) / span).clamp(0.0, 1.0);
                self.display.scroll = value;
                let max_scroll = self.playlist_rows.len().saturating_sub(self.visible_rows());
                let next = (value * max_scroll as f32).round() as usize;
                if next != self.playlist_scroll {
                    self.playlist_scroll = next;
                    self.rebuild_text();
                }
            }
            DragTarget::PlaylistRow { .. } => {
                let target = self.row_index_for_drag(point);
                if target != self.playlist_drop {
                    self.playlist_drop = target;
                    if let Some(index) = target
                        && self.playlist_selected != [index]
                    {
                        self.playlist_selected = vec![index];
                        self.rebuild_text();
                    }
                }
            }
        }
    }

    /// Индекс строки под курсором (строгая проверка границ списка).
    pub(crate) fn row_at(&self, point: [f32; 2]) -> Option<usize> {
        if !self.kind.is_list() || self.playlist_rows.is_empty() {
            return None;
        }
        let rows = self.visible_rows();
        let area = [
            PL_ROW_RECT[0],
            PL_ROW_RECT[1],
            PL_ROW_RECT[2],
            PL_ROW_RECT[3] * rows as f32,
        ];
        if !point_in_rect(area, point) {
            return None;
        }
        let visible = ((point[1] - PL_ROW_RECT[1]) / PL_ROW_RECT[3]).floor() as usize;
        if visible >= rows {
            return None;
        }
        let index = self.playlist_scroll + visible;
        (index < self.playlist_rows.len()).then_some(index)
    }

    /// Индекс строки для перетаскивания: у краёв списка прижимаем к первой/последней.
    pub(crate) fn row_index_for_drag(&self, point: [f32; 2]) -> Option<usize> {
        if self.kind != WindowKind::Playlist || self.playlist_rows.is_empty() {
            return None;
        }
        if point[0] < PL_ROW_RECT[0] || point[0] > PL_ROW_RECT[0] + PL_ROW_RECT[2] {
            return None;
        }
        let rows = self.visible_rows();
        let top = PL_ROW_RECT[1];
        let bottom = top + PL_ROW_RECT[3] * rows as f32;
        let visible = if point[1] < top {
            0
        } else if point[1] >= bottom {
            rows - 1
        } else {
            ((point[1] - top) / PL_ROW_RECT[3]).floor() as usize
        };
        Some((self.playlist_scroll + visible).min(self.playlist_rows.len() - 1))
    }

    /// Публичный хит-тест строки по координатам окна.
    pub fn row_at_position(&self, position: PhysicalPosition<f64>) -> Option<usize> {
        self.row_at(self.design_point(position))
    }

    pub fn pointer_down(&mut self, position: PhysicalPosition<f64>) -> bool {
        let point = self.design_point(position);
        // Бегунок громкости «винила» — не кнопка: захват начинается сразу,
        // уровень привязан к Y курсора абсолютно (см. `vinyl_volume_to`).
        if self.vinyl_volume_at(point) {
            self.vinyl_volume_drag = true;
            self.vinyl_volume_to(point[1]);
            self.rebuild_sprites();
            return true;
        }
        // Ручка строуба «винила» — тоже не кнопка: захват начинается сразу,
        // а положение считается от Y в момент нажатия (см.
        // `vinyl_pitch_drag_level`). Блик на ручке не вращается.
        if self.vinyl_pitch_at(point) {
            let start_level = self
                .vinyl
                .as_ref()
                .map(|vinyl| vinyl.pitch_level)
                .unwrap_or(VINYL_PITCH_NEUTRAL);
            self.vinyl_pitch_grab = Some(VinylPitchGrab {
                start_y: point[1],
                start_level,
            });
            return true;
        }
        // Регуляторы «Ноты» — не кнопки: захват начинается сразу, а положение
        // считается от Y в момент нажатия (см. `nota_knob_drag_level`).
        if let Some(index) = self.nota_knob_at(point) {
            let start_level = self
                .nota
                .as_ref()
                .map(|nota| nota.knob_level(index))
                .unwrap_or(0.0);
            self.nota_grab = Some(NotaKnobGrab {
                index,
                start_y: point[1],
                start_level,
            });
            return true;
        }
        if let Some(index) = self.button_at(point) {
            self.pressed_button = Some(index);
            self.hovered_button = Some(index);
            self.rebuild_sprites();
            return true;
        }
        if let Some(index) = self.row_at(point) {
            if self.kind == WindowKind::Library {
                // В библиотеке щелчок по строке переключает её в выделении:
                // так можно отметить несколько папок и добавить их разом.
                // Полный путь кликнутой папки показывается в нижней панели:
                // в строке он обрезан, чтобы не наезжать на счётчик треков.
                self.library_detail = self.playlist_rows.get(index).map(|row| row.title.clone());
                if let Some(position) = self
                    .playlist_selected
                    .iter()
                    .position(|selected| *selected == index)
                {
                    self.playlist_selected.remove(position);
                } else {
                    self.playlist_selected.push(index);
                    self.playlist_selected.sort_unstable();
                }
            } else {
                self.playlist_selected = vec![index];
                self.drag = Some(DragTarget::PlaylistRow { from: index });
                self.playlist_drop = Some(index);
            }
            self.rebuild_sprites();
            self.rebuild_text();
            return true;
        }
        // Клик по пустому месту списка снимает выделение,
        // но не сбрасывает подсветку играющего трека.
        if self.kind.is_list() && !self.playlist_selected.is_empty() {
            self.playlist_selected.clear();
            self.library_detail = None;
            self.rebuild_text();
        } else if self.kind == WindowKind::Library && self.library_detail.is_some() {
            // Клик мимо строки убирает и полный путь из нижней панели.
            self.library_detail = None;
            self.rebuild_text();
        }
        if let Some(target) = self.control_at(point) {
            if matches!(target, DragTarget::PlaylistScroll)
                && let Some(thumb) = self.scroll_thumb_rect()
            {
                // Запоминаем, за какую точку бегунка взялись (или центрируем
                // его, если кликнули по дорожке мимо бегунка).
                let inside = point[1] >= thumb[1] && point[1] <= thumb[1] + thumb[3];
                self.scroll_grab = if inside {
                    point[1] - thumb[1]
                } else {
                    thumb[3] * 0.5
                };
            }
            self.drag = Some(target);
            self.update_drag(position);
            self.rebuild_sprites();
            return true;
        }
        false
    }

    pub fn pointer_move(&mut self, position: PhysicalPosition<f64>) -> bool {
        let point = self.design_point(position);
        // Бегунок «винила» в руке: уровень едет за курсором напрямую.
        if self.vinyl_volume_drag {
            self.vinyl_volume_to(point[1]);
            self.rebuild_sprites();
            return true;
        }
        // Ручка строуба в руке: положение считается от точки захвата, поэтому
        // мышь можно вести и выше, и ниже окна — ручка дойдёт до края.
        if let Some(grab) = self.vinyl_pitch_grab {
            let level = vinyl_pitch_drag_level(grab.start_level, grab.start_y - point[1]);
            self.vinyl_pitch_to(level);
            self.rebuild_sprites();
            return true;
        }
        // Регулятор в руке: уровень считается от точки захвата, поэтому мышь
        // можно вести и выше, и ниже окна — ручка дойдёт до края и упрётся.
        if let Some(grab) = self.nota_grab {
            let level = nota_knob_drag_level(grab.start_level, grab.start_y - point[1]);
            if let Some(nota) = self.nota.as_mut() {
                nota.set_knob_level(grab.index, level);
            }
            self.rebuild_sprites();
            return true;
        }
        if self.drag.is_some() {
            self.update_drag(position);
            self.rebuild_sprites();
            true
        } else {
            // Пересчитываем кнопку под курсором: её «лампочка» загорается при
            // наведении, поэтому смена кнопки требует перерисовки.
            let hovered = self.button_at(point);
            if hovered != self.hovered_button {
                self.hovered_button = hovered;
                self.rebuild_sprites();
                true
            } else {
                false
            }
        }
    }

    /// Действие кнопки, которая сейчас нажата (нужно для автоповтора:
    /// удержание VOL/BALANCE/BASS/TREBLE продолжает менять значение).
    pub fn pressed_action(&self) -> Option<ButtonAction> {
        self.pressed_button
            .and_then(|index| self.buttons.get(index).map(|button| button.action))
    }

    pub fn pointer_up(&mut self) -> Option<ButtonAction> {
        // Отпущенный бегунок «винила» — не кнопка: действия у него нет, а
        // уровень приложение забирает из аудиодвижка (см. `vinyl_volume_dragging`).
        if self.vinyl_volume_drag {
            self.vinyl_volume_drag = false;
            self.rebuild_sprites();
            return None;
        }
        // Отпущенная ручка строуба — не кнопка: действия у неё нет, а темп
        // приложение забирает из `vinyl_pitch` (см. `vinyl_pitch_dragging`).
        if self.vinyl_pitch_grab.take().is_some() {
            self.rebuild_sprites();
            return None;
        }
        // Отпущенный регулятор «Ноты» — не кнопка: действия у него нет, а
        // уровень приложение забирает из `nota_play_levels`.
        if self.nota_grab.take().is_some() {
            self.rebuild_sprites();
            return None;
        }
        let action = self
            .pressed_button
            .and_then(|index| self.buttons.get(index).map(|button| button.action));
        self.pressed_button = None;
        match self.drag.take() {
            Some(DragTarget::PlaylistRow { from }) => {
                let to = self.playlist_drop.take().unwrap_or(from);
                if to != from {
                    self.row_move = Some((from, to));
                    self.playlist_selected = vec![to];
                } else {
                    self.playlist_selected = vec![from];
                    self.playlist_current = Some(from);
                    // Одиночный клик по строке — запуск трека.
                    self.row_activation = Some(from);
                }
                self.rebuild_sprites();
                self.rebuild_text();
            }
            Some(DragTarget::PlaylistScroll) => {
                // После отпускания бегунок встаёт точно по прокрученным строкам,
                // чтобы его положение совпадало с первой видимой строкой.
                self.sync_scroll_value();
                self.rebuild_sprites();
            }
            None if action.is_some() => self.rebuild_sprites(),
            None => {}
        }
        action
    }

    pub fn pointer_cancel(&mut self) {
        let pressed = self.pressed_button.take().is_some();
        let hovered = self.hovered_button.take().is_some();
        let grabbed = self.nota_grab.take().is_some();
        let vol = self.vinyl_volume_drag;
        self.vinyl_volume_drag = false;
        let pitch = self.vinyl_pitch_grab.take().is_some();
        let dragged = self.drag.take();
        if let Some(DragTarget::PlaylistRow { from }) = dragged {
            self.playlist_selected = vec![from];
            self.playlist_drop = None;
            self.rebuild_text();
        }
        if pressed || hovered || grabbed || vol || pitch || dragged.is_some() {
            self.rebuild_sprites();
        }
    }
}
