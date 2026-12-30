//! Текстовый слой: бегущая строка, подписи, список и живой ресайз.

use super::*;

impl Renderer {
    pub(crate) fn rebuild_ticker(&mut self) {
        // Бегущая строка — часть подсветки: на выключенном приборе её нет.
        // Она лежит в видеополе (`TICKER_ORIGIN` ≈ верхний левый угол
        // [`VIDEO_RECT`]), поэтому при активном видео тоже не рисуется.
        // Баннер-пояснение занимает ту же полосу — под ним строка не нужна.
        if self.power != PowerState::On || self.video_covers() || self.video_notice.is_some() {
            self.ticker_vertices = 0;
            return;
        }
        let Some(ticker) = self.ticker.as_mut() else {
            self.ticker_vertices = 0;
            return;
        };
        let vertices = ticker.vertices(self.design_size, self.size);
        self.ticker_vertices = vertices.len() as u32;
        if vertices.is_empty() {
            return;
        }
        let mut data = Vec::with_capacity(vertices.len() * 8);
        for vertex in vertices {
            data.extend_from_slice(&vertex[0].to_le_bytes());
            data.extend_from_slice(&vertex[1].to_le_bytes());
        }
        self.queue.write_buffer(&self.ticker_buffer, 0, &data);
    }

    pub(crate) fn rebuild_text(&mut self) {
        let tex_width = self.text_layer.width.max(1);
        let tex_height = self.text_layer.height.max(1);
        self.text_layer.pixels.fill(0);
        self.text_dirty = false;
        // Масштаб считаем по размеру окна, а не текстуры: у окон со списком
        // текстура может быть выше окна (запас под растягивание нижней грани),
        // и тогда её лишняя высота не должна менять размер шрифта.
        let win_width = self.size.width.max(1);
        let win_height = self.size.height.max(1);
        let sx = win_width as f32 / self.design_size[0].max(1.0);
        let sy = win_height as f32 / self.design_size[1].max(1.0);

        match self.kind {
            WindowKind::Main => {
                // Название формата лежит в видеополе: при активном видео
                // панель уступает место кадру. ЖК-надписи появляются с первого
                // кадра включения, а при выключении гаснут по уровню питания.
                if self.lcd_lit()
                    && !self.video_covers()
                    && !self.display.format.is_empty()
                    && let Some(font) = self.font.as_ref()
                {
                    draw_scaled(
                        &mut self.text_layer.pixels,
                        tex_width,
                        tex_height,
                        font,
                        &self.display.format,
                        FORMAT_PANEL_RECT,
                        FORMAT_FONT,
                        TextAlign::Center,
                        TEXT_COLOR,
                        sx,
                        sy,
                    );
                }
                // Файл открылся, но кадра нет: Media Foundation не нашла
                // декодер. Вместо пустого поля показываем, что произошло и
                // что установить. Баннер живёт только на зажжённом табло и
                // уступает место видео, как только появится первый кадр.
                if self.lcd_lit() && !self.video_covers() {
                    self.draw_video_notice(sx, sy);
                }
            }
            WindowKind::Playlist | WindowKind::Library => {
                let rows = self.visible_rows();
                self.draw_list_rows(0..rows);
                self.draw_list_footer();
            }
            WindowKind::Nota => {}
            WindowKind::Vinyl => {
                // Название трека на площадке `track_title`: светлый текст по
                // центру тёмно-синей этикетки, с уменьшением под длинный заголовок.
                let title = self
                    .vinyl
                    .as_ref()
                    .filter(|vinyl| vinyl.has_tracks && !vinyl.title.is_empty())
                    .map(|vinyl| vinyl.title.clone());
                if let Some(text) = title
                    && let Some(font) = self.font.as_ref()
                    && let Some(rect) = vinyl_title_rect_for(self.kind)
                {
                    // Тот же прямоугольник, что и у поворота текстового квада:
                    // надпись написана на пластинке и крутится с ней.
                    let target_px = (rect[3] * 0.72 * sy).max(6.0);
                    let text_width = measure_text(font, &text, target_px);
                    let max_px = (rect[2] * sx).max(1.0);
                    let px = if text_width > max_px && text_width > 0.0 {
                        (target_px * max_px / text_width).max(5.0)
                    } else {
                        target_px
                    };
                    draw_scaled(
                        &mut self.text_layer.pixels,
                        tex_width,
                        tex_height,
                        font,
                        &text,
                        rect,
                        px / sy.max(0.001),
                        TextAlign::Center,
                        VINYL_TITLE_COLOR,
                        sx,
                        sy,
                    );
                }
            }
            WindowKind::VinylDj => {}
            WindowKind::Kassette => {
                let label = self.kassette.as_ref().and_then(|state| {
                    if state.title.is_empty() {
                        return None;
                    }
                    let spec = state.current_spec()?;
                    let rect = spec.title.as_ref().map(|title| title.text_rect).unwrap_or([
                        spec.canvas[0] * 0.20,
                        spec.canvas[1] * 0.12,
                        spec.canvas[0] * 0.60,
                        spec.canvas[1] * 0.09,
                    ]);
                    Some((state.title.clone(), rect))
                });
                if let Some((text, rect)) = label {
                    let inset = 0.06;
                    let rect = [
                        rect[0] + rect[2] * inset,
                        rect[1] + rect[3] * 0.10,
                        rect[2] * (1.0 - inset * 2.0),
                        rect[3] * 0.80,
                    ];
                    let label_font = self.italic_font.as_ref().or(self.font.as_ref());
                    if let Some(label_font) = label_font {
                        let target_px = (rect[3] * 0.78 * sy).max(6.0);
                        let text_width = measure_text(label_font, &text, target_px);
                        let max_px = (rect[2] * sx).max(1.0);
                        let px = if text_width > max_px && text_width > 0.0 {
                            (target_px * max_px / text_width).max(5.0)
                        } else {
                            target_px
                        };
                        draw_scaled(
                            &mut self.text_layer.pixels,
                            tex_width,
                            tex_height,
                            label_font,
                            &text,
                            rect,
                            px / sy.max(0.001),
                            TextAlign::Center,
                            KASSETTE_TITLE_COLOR,
                            sx,
                            sy,
                        );
                    }
                }
            }
        }

        self.upload_text_band(0, tex_height);
        self.text_list_layout = if self.kind.is_list() {
            Some(ListTextLayout {
                window_width: win_width,
                window_height: win_height,
                footer_top: self.playlist_footer_top() * sy,
                visible_rows: self.visible_rows(),
                scroll: self.playlist_scroll,
            })
        } else {
            None
        };
    }

    /// Рисует баннер-пояснение в верхней полосе видеополя.
    ///
    /// `sx`/`sy` — масштаб design-единиц окна, как в [`Self::rebuild_text`].
    /// Сам баннер рисует [`paint_video_notice`], чтобы та же геометрия
    /// проверялась тестами без GPU.
    pub(crate) fn draw_video_notice(&mut self, sx: f32, sy: f32) {
        let Some(notice) = self.video_notice.as_ref() else {
            return;
        };
        let Some(font) = self.font.as_ref() else {
            return;
        };
        paint_video_notice(
            &mut self.text_layer.pixels,
            self.text_layer.width,
            self.text_layer.height,
            font,
            notice,
            sx,
            sy,
        );
    }

    /// Стирает строки `top..bottom` текстового слоя (пиксели окна).
    pub(crate) fn clear_text_band(&mut self, top: u32, bottom: u32) {
        let width = self.text_layer.width.max(1) as usize;
        let bottom = (bottom as usize).min(self.text_layer.height as usize);
        let top = (top as usize).min(bottom);
        let from = top * width * 4;
        let to = bottom * width * 4;
        if from < to {
            self.text_layer.pixels[from..to].fill(0);
        }
    }

    /// Выгружает строки `top..bottom` текстового слоя в текстуру.
    pub(crate) fn upload_text_band(&mut self, top: u32, bottom: u32) {
        let width = self.text_layer.width.max(1);
        let row_bytes = 4 * width as usize;
        let rows = self.text_layer.pixels.len() / row_bytes;
        let bottom = (bottom as usize).min(rows);
        let top = (top as usize).min(bottom);
        if top >= bottom {
            return;
        }
        let start = top * row_bytes;
        let end = bottom * row_bytes;
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.text_layer._texture,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: 0,
                    y: top as u32,
                    z: 0,
                },
                aspect: wgpu::TextureAspect::All,
            },
            &self.text_layer.pixels[start..end],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4 * width),
                rows_per_image: Some((bottom - top) as u32),
            },
            wgpu::Extent3d {
                width,
                height: (bottom - top) as u32,
                depth_or_array_layers: 1,
            },
        );
    }

    /// Точечная перерисовка текста при перетаскивании нижней грани.
    ///
    /// Ширина окна не меняется, поэтому строки списка остаются на своих
    /// местах: двигается только нижний блок, а из-за изменения высоты
    /// открываются или скрываются строки. Стираем полосу от верхней из двух
    /// позиций нижнего блока до низа окна, дорисовываем новые строки и нижний
    /// блок заново. Возвращает `false`, если нужна полная пересборка: слой
    /// ещё не готов, изменилась ширина окна или прокрутка.
    pub(crate) fn relayout_list_text_live(&mut self) -> bool {
        if !self.kind.is_list() {
            return false;
        }
        let win_width = self.size.width.max(1);
        let win_height = self.size.height.max(1);
        if win_width != self.text_layer.width {
            return false;
        }
        let Some(old) = self.text_list_layout else {
            return false;
        };
        if old.window_width != win_width || old.scroll != self.playlist_scroll {
            return false;
        }
        let sy = win_height as f32 / self.design_size[1].max(1.0);
        let visible = self.visible_rows();
        let footer_top = self.playlist_footer_top() * sy;
        // Стираем старый и новый нижний блок. Если открылись новые строки,
        // их верх может лежать выше старого нижнего блока (в промежутке между
        // последней строкой и панелью), поэтому полосу начинаем с первой
        // дорисованной строки — иначе её верх не попадёт в выгрузку.
        let mut top = old.footer_top.min(footer_top).floor().max(0.0) as u32;
        if visible > old.visible_rows {
            let row_top = (PL_ROW_RECT[1] + old.visible_rows as f32 * PL_ROW_RECT[3]) * sy;
            top = top.min(row_top.floor().max(0.0) as u32);
        }
        let bottom = old
            .window_height
            .max(win_height)
            .min(self.text_layer.height);
        self.clear_text_band(top, bottom);
        if visible > old.visible_rows {
            self.draw_list_rows(old.visible_rows..visible);
        }
        self.draw_list_footer();
        self.upload_text_band(top, bottom);
        self.text_list_layout = Some(ListTextLayout {
            window_width: win_width,
            window_height: win_height,
            footer_top,
            visible_rows: visible,
            scroll: self.playlist_scroll,
        });
        true
    }
}
