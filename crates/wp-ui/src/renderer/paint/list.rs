//! Отрисовка списка: строки плейлиста и нижний колонтитул.

use super::*;

impl Renderer {
    /// Рисует строки списка `rows` (номера видимых строк, не индексы треков).
    ///
    /// Вызывается и при полной пересборке текста, и при точечной дорисовке
    /// новых строк во время перетаскивания нижней грани. Строки стоят на
    /// неизменных местах, потому что масштаб по X при этом не меняется.
    pub(crate) fn draw_list_rows(&mut self, rows: std::ops::Range<usize>) {
        if !self.kind.is_list() {
            return;
        }
        let Some(font) = self.font.as_ref() else {
            return;
        };
        let tex_width = self.text_layer.width.max(1);
        let tex_height = self.text_layer.height.max(1);
        let win_width = self.size.width.max(1);
        let win_height = self.size.height.max(1);
        let sx = win_width as f32 / self.design_size[0].max(1.0);
        let sy = win_height as f32 / self.design_size[1].max(1.0);
        let library = self.kind == WindowKind::Library;
        let pixels = &mut self.text_layer.pixels;
        for visible in rows {
            let index = self.playlist_scroll + visible;
            let Some(row) = self.playlist_rows.get(index) else {
                break;
            };
            let y = PL_ROW_RECT[1] + visible as f32 * PL_ROW_RECT[3];
            let selected = self.playlist_selected.contains(&index)
                || (self.playlist_current == Some(index) && !library);
            let color = if selected {
                TEXT_COLOR_SELECTED
            } else {
                TEXT_COLOR
            };
            // В библиотеке путь обрезается по фактической ширине колонки:
            // длинный путь иначе наезжает на правую колонку с числом треков.
            let (title, right) = if library {
                (
                    truncate_text(
                        font,
                        &row.title,
                        PL_ROW_FONT * sy,
                        (LIB_PATH_RIGHT - PL_TITLE_LEFT) * sx,
                    ),
                    LIB_PATH_RIGHT,
                )
            } else {
                (row.title.clone(), PL_TITLE_RIGHT)
            };
            draw_scaled(
                pixels,
                tex_width,
                tex_height,
                font,
                &title,
                [PL_TITLE_LEFT, y, right - PL_TITLE_LEFT, PL_ROW_RECT[3]],
                PL_ROW_FONT,
                TextAlign::Left,
                color,
                sx,
                sy,
            );
            let detail = if library {
                row.detail
                    .clone()
                    .unwrap_or_else(|| format_duration(row.duration_secs))
            } else {
                format_duration(row.duration_secs)
            };
            draw_scaled(
                pixels,
                tex_width,
                tex_height,
                font,
                &detail,
                [PL_TIME_RIGHT - 420.0, y, 420.0, PL_ROW_RECT[3]],
                PL_TIME_FONT,
                TextAlign::Right,
                color,
                sx,
                sy,
            );
        }
    }

    /// Рисует нижний блок текста: панель времени плейлиста или подписи,
    /// статус и полный путь библиотеки.
    ///
    /// Блок «едет» вместе с нижней гранью окна, поэтому при перетаскивании его
    /// достаточно стереть и нарисовать заново — строки списка при этом не
    /// перерисовываются.
    pub(crate) fn draw_list_footer(&mut self) {
        if !self.kind.is_list() {
            return;
        }
        let Some(font) = self.font.as_ref() else {
            return;
        };
        let tex_width = self.text_layer.width.max(1);
        let tex_height = self.text_layer.height.max(1);
        let win_width = self.size.width.max(1);
        let win_height = self.size.height.max(1);
        let sx = win_width as f32 / self.design_size[0].max(1.0);
        let sy = win_height as f32 / self.design_size[1].max(1.0);

        if self.kind == WindowKind::Playlist {
            let time_current = self.layout_rect(PL_TIME_CURRENT);
            let time_total = self.layout_rect(PL_TIME_TOTAL);
            if self.playlist_rows.is_empty() {
                return;
            }
            let current = format!(
                "{} / {}",
                format_duration(self.display.time_seconds as f64),
                format_duration(self.playlist_current_secs)
            );
            let total = format!(
                "{} TRACKS   {}",
                self.playlist_rows.len(),
                format_duration(self.playlist_total_secs)
            );
            let pixels = &mut self.text_layer.pixels;
            draw_scaled(
                pixels,
                tex_width,
                tex_height,
                font,
                &current,
                time_current,
                PL_TOTAL_FONT,
                TextAlign::Center,
                TEXT_COLOR,
                sx,
                sy,
            );
            draw_scaled(
                pixels,
                tex_width,
                tex_height,
                font,
                &total,
                time_total,
                PL_TOTAL_FONT,
                TextAlign::Center,
                TEXT_COLOR,
                sx,
                sy,
            );
            return;
        }

        // Подписи под кнопками: две строки, как в скине плейлиста. Нижний блок
        // (кнопки, подписи, статус) сдвигается вместе с высотой окна, поэтому
        // прямоугольники считаются через `layout_rect`, а не по абсолютной
        // координате макета.
        let mut labels: Vec<(&str, [f32; 4])> = Vec::new();
        let captions = [["ADD", "SELECTED"], ["BROWSE", "PC"], ["RESCAN", "ALL"]];
        for (index, lines) in captions.iter().enumerate() {
            let Some(button) = self.buttons.get(index) else {
                continue;
            };
            let center = button.rect[0] + button.rect[2] * 0.5;
            let label_width = 260.0;
            for (line, text) in lines.iter().enumerate() {
                labels.push((
                    *text,
                    self.layout_rect([
                        center - label_width * 0.5,
                        LIB_LABEL_TOP + line as f32 * LIB_LABEL_LINE,
                        label_width,
                        LIB_LABEL_LINE,
                    ]),
                ));
            }
        }
        let detail_rect = self.layout_rect(LIB_DETAIL_RECT);
        let status_rect = self.layout_rect(LIB_STATUS_RECT);
        // Клик по папке показывает её полный путь в нижней панели; без
        // выбранной папки там остаётся подсказка/прогресс поиска.
        let detail = self.library_detail.clone();
        let status = self.library_status.clone();
        let status_color = if self.library_scanning {
            TEXT_COLOR_SELECTED
        } else {
            TEXT_COLOR
        };
        let detail_font_design = detail.as_ref().map(|detail| {
            let max_px = detail_rect[2] * sx;
            let desired_px = LIB_STATUS_FONT * sy;
            let text_width = measure_text(font, detail, desired_px);
            let px = if text_width > max_px && text_width > 0.0 {
                (desired_px * max_px / text_width).max(6.0)
            } else {
                desired_px
            };
            px / sy.max(0.001)
        });

        let pixels = &mut self.text_layer.pixels;
        for (text, rect) in &labels {
            draw_scaled(
                pixels,
                tex_width,
                tex_height,
                font,
                text,
                *rect,
                LIB_LABEL_FONT,
                TextAlign::Center,
                LIB_LABEL_COLOR,
                sx,
                sy,
            );
        }
        if let Some(detail) = detail.as_deref() {
            draw_scaled(
                pixels,
                tex_width,
                tex_height,
                font,
                detail,
                detail_rect,
                detail_font_design.unwrap_or(LIB_STATUS_FONT),
                TextAlign::Center,
                TEXT_COLOR_SELECTED,
                sx,
                sy,
            );
        } else if !status.is_empty() {
            draw_scaled(
                pixels,
                tex_width,
                tex_height,
                font,
                &status,
                status_rect,
                LIB_STATUS_FONT,
                TextAlign::Center,
                status_color,
                sx,
                sy,
            );
        }
    }
}
