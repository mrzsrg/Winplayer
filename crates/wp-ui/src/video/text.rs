//! Отрисовка текстовых полей оверлея управления.

use super::controls::VideoControls;
use super::*;

impl VideoControls {
    pub(crate) fn rebuild_text(&mut self, queue: &wgpu::Queue) {
        self.text_dirty = false;
        self.text_layer.pixels.fill(0);
        let Some(font) = self.font.as_ref() else {
            return;
        };
        let width = self.size.width as f32;
        let height = self.size.height as f32;
        let sx = width / VIDEO_CONTROLS_DESIGN[0];
        let sy = height / VIDEO_CONTROLS_DESIGN[1];
        let strip_top = self.strip_top();
        let tex_width = self.text_layer.width.max(1);
        let tex_height = self.text_layer.height.max(1);
        let clip = [0.0, 0.0, tex_width as f32, tex_height as f32];
        let time_px = VIDEO_CONTROLS_TIME_FONT * sy;
        let time_center =
            (VIDEO_CONTROLS_TIME_LEFT[1] + VIDEO_CONTROLS_TIME_LEFT[3] * 0.5) * sy - strip_top;

        let left_rect = overlay_text_rect(
            font,
            time_px,
            VIDEO_CONTROLS_TIME_LEFT[0] * sx,
            time_center,
            VIDEO_CONTROLS_TIME_LEFT[2] * sx,
        );
        draw_text_block(
            &mut self.text_layer.pixels,
            tex_width,
            tex_height,
            font,
            &self.elapsed_text,
            left_rect,
            time_px,
            TextAlign::Left,
            VIDEO_CONTROLS_TEXT_COLOR,
            Some(clip),
        );

        let right_rect = overlay_text_rect(
            font,
            time_px,
            VIDEO_CONTROLS_TIME_RIGHT[0] * sx,
            time_center,
            VIDEO_CONTROLS_TIME_RIGHT[2] * sx,
        );
        draw_text_block(
            &mut self.text_layer.pixels,
            tex_width,
            tex_height,
            font,
            &self.remaining_text,
            right_rect,
            time_px,
            TextAlign::Right,
            VIDEO_CONTROLS_TEXT_COLOR,
            Some(clip),
        );

        let title_px = VIDEO_CONTROLS_TITLE_FONT * sy;
        let play_width = VIDEO_CONTROLS_PLAY[2] * sy;
        let gap = 28.0 * sy;
        let title_x = VIDEO_CONTROLS_TITLE[0] * sx;
        // Название кончается перед кнопкой prev, а не перед play: группа
        // prev/play/next рисуется от центра play, и прежняя граница (до play)
        // заходила под prev — длинное название перекрывало управление.
        let play_left = width * 0.5 - play_width * 0.5;
        let prev_left = play_left
            + ((VIDEO_CONTROLS_PREV[0] + VIDEO_CONTROLS_PREV[2] * 0.5)
                - (VIDEO_CONTROLS_PLAY[0] + VIDEO_CONTROLS_PLAY[2] * 0.5))
                * sy
            - VIDEO_CONTROLS_PREV[2] * sy * 0.5;
        let title_width = (prev_left - gap - title_x).max(0.0);
        let title = truncate_text(font, &self.title, title_px, title_width);
        let title_center =
            (VIDEO_CONTROLS_TITLE[1] + VIDEO_CONTROLS_TITLE[3] * 0.5) * sy - strip_top;
        let title_rect = overlay_text_rect(font, title_px, title_x, title_center, title_width);
        draw_text_block(
            &mut self.text_layer.pixels,
            tex_width,
            tex_height,
            font,
            &title,
            title_rect,
            title_px,
            TextAlign::Left,
            VIDEO_CONTROLS_TEXT_COLOR,
            Some(clip),
        );

        // Процент громкости. В PSD слой выровнен по центру своего bbox,
        // поэтому при 5 % строка не уезжает к правому краю экрана.
        let volume_px = VIDEO_CONTROLS_TIME_FONT * sy;
        let volume_center_x =
            (VIDEO_CONTROLS_VOLUME_LEVEL[0] + VIDEO_CONTROLS_VOLUME_LEVEL[2] * 0.5) * sx;
        let volume_width = VIDEO_CONTROLS_VOLUME_LEVEL[2] * sx;
        let volume_center_y =
            (VIDEO_CONTROLS_VOLUME_LEVEL[1] + VIDEO_CONTROLS_VOLUME_LEVEL[3] * 0.5) * sy
                - strip_top;
        let volume_rect = overlay_text_rect(
            font,
            volume_px,
            volume_center_x - volume_width * 0.5,
            volume_center_y,
            volume_width,
        );
        draw_text_block(
            &mut self.text_layer.pixels,
            tex_width,
            tex_height,
            font,
            &self.volume_text,
            volume_rect,
            volume_px,
            TextAlign::Center,
            VIDEO_CONTROLS_TEXT_COLOR,
            Some(clip),
        );

        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.text_layer._texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &self.text_layer.pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4 * tex_width),
                rows_per_image: Some(tex_height),
            },
            wgpu::Extent3d {
                width: tex_width,
                height: tex_height,
                depth_or_array_layers: 1,
            },
        );
    }
}
