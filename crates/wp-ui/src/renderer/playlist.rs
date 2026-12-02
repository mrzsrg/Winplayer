//! Плейлист: строки, выделение, скролл и режимы.

use super::*;

impl Renderer {
    /// Включает/выключает подсветку кнопки RANDOM (случайный порядок).
    pub fn set_shuffle(&mut self, shuffle: bool) {
        if self.shuffle == shuffle {
            return;
        }
        self.shuffle = shuffle;
        self.rebuild_sprites();
    }

    /// Подсветка кнопки PLAYLIST в главном окне, пока список открыт.
    pub fn set_playlist_visible(&mut self, visible: bool) {
        if self.playlist_visible == visible {
            return;
        }
        self.playlist_visible = visible;
        self.rebuild_sprites();
    }

    /// Подсветка кнопки KASSETTE, пока включён кассетный режим.
    pub fn set_kassette_mode(&mut self, active: bool) {
        if self.kassette_mode == active {
            return;
        }
        self.kassette_mode = active;
        self.rebuild_sprites();
    }

    /// Сколько строк списка видно в окне прямо сейчас.
    ///
    /// Приложению нужно это для PageUp/PageDown: шаг прокрутки должен совпадать
    /// с реально показанным числом строк (у растянутого окна их больше, чем
    /// константа [`PL_VISIBLE_ROWS`]).
    pub fn page_rows(&self) -> usize {
        self.visible_rows()
    }

    pub fn scroll_rows(&mut self, delta: i32) {
        if !self.kind.is_list() {
            return;
        }
        let max_scroll = self.playlist_rows.len().saturating_sub(self.visible_rows()) as i32;
        let next = (self.playlist_scroll as i32 + delta).clamp(0, max_scroll) as usize;
        if next != self.playlist_scroll {
            self.playlist_scroll = next;
            self.sync_scroll_value();
            self.rebuild_sprites();
            self.rebuild_text();
        }
    }

    pub(crate) fn sync_scroll_value(&mut self) {
        let max_scroll = self.playlist_rows.len().saturating_sub(self.visible_rows());
        self.display.scroll = if max_scroll == 0 {
            0.0
        } else {
            (self.playlist_scroll as f32 / max_scroll as f32).clamp(0.0, 1.0)
        };
    }

    /// Устанавливает список строк для плейлиста или библиотеки.
    pub fn set_playlist(
        &mut self,
        rows: Vec<PlaylistRow>,
        current: Option<usize>,
        total_secs: f64,
    ) {
        if !self.kind.is_list() {
            return;
        }
        self.playlist_rows = rows;
        self.playlist_current = current;
        self.playlist_total_secs = total_secs;
        // Список пересобран — старый полный путь из нижней панели уже
        // может не существовать.
        self.library_detail = None;
        self.playlist_current_secs = current
            .and_then(|index| self.playlist_rows.get(index))
            .map(|row| row.duration_secs)
            .unwrap_or(0.0);
        let max_scroll = self.playlist_rows.len().saturating_sub(self.visible_rows());
        if self.playlist_scroll > max_scroll {
            self.playlist_scroll = max_scroll;
        }
        self.playlist_selected
            .retain(|index| *index < self.playlist_rows.len());
        self.sync_scroll_value();
        self.rebuild_sprites();
        self.rebuild_text();
    }

    pub fn playlist_current(&self) -> Option<usize> {
        self.playlist_current
    }

    pub fn playlist_selection(&self) -> &[usize] {
        &self.playlist_selected
    }

    /// Сколько строк сейчас в списке (плейлист или библиотека).
    pub fn playlist_row_count(&self) -> usize {
        self.playlist_rows.len()
    }

    pub fn set_playlist_selection(&mut self, selection: Vec<usize>) {
        if !self.kind.is_list() {
            return;
        }
        let mut selection: Vec<usize> = selection
            .into_iter()
            .filter(|index| *index < self.playlist_rows.len())
            .collect();
        selection.sort_unstable();
        selection.dedup();
        // Пустое выделение (например, после кнопки ADD) возвращает нижнюю
        // панель к обычной подсказке.
        let clear_detail = self.kind == WindowKind::Library && selection.is_empty();
        if self.playlist_selected == selection {
            if clear_detail && self.library_detail.take().is_some() {
                self.rebuild_text();
            }
            return;
        }
        if clear_detail {
            self.library_detail = None;
        }
        self.playlist_selected = selection;
        self.rebuild_sprites();
        self.rebuild_text();
    }

    /// Статус окна библиотеки: подсказка/прогресс поиска в нижней панели.
    ///
    /// `scanning` включает более яркий цвет строки, пока фоновый обход дисков
    /// не завершён. Для остальных окон вызов игнорируется.
    pub fn set_library_status(&mut self, status: &str, scanning: bool) {
        if self.kind != WindowKind::Library {
            return;
        }
        if self.library_status == status && self.library_scanning == scanning {
            return;
        }
        self.library_status = status.to_owned();
        self.library_scanning = scanning;
        self.rebuild_text();
    }

    /// Забирает индекс строки, активированной одиночным щелчком.
    pub fn take_row_activation(&mut self) -> Option<usize> {
        self.row_activation.take()
    }

    /// Забирает готовое перемещение строки (перетаскивание мышью).
    pub fn take_row_move(&mut self) -> Option<(usize, usize)> {
        self.row_move.take()
    }

    /// Выбирает строку списка программно (например, стрелками).
    pub fn select_row(&mut self, index: usize) {
        if !self.kind.is_list() || index >= self.playlist_rows.len() {
            return;
        }
        self.playlist_selected = vec![index];
        self.ensure_row_visible(index);
        self.rebuild_sprites();
        self.rebuild_text();
    }

    pub(crate) fn ensure_row_visible(&mut self, index: usize) {
        let rows = self.visible_rows();
        if index < self.playlist_scroll {
            self.playlist_scroll = index;
        } else if index >= self.playlist_scroll + rows {
            self.playlist_scroll = index + 1 - rows;
        }
        self.sync_scroll_value();
    }
}
