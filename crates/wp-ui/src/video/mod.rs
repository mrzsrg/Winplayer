//! Полноэкранный видеоплеер: оверлей с кнопками, seek и громкостью.

use super::*;

mod controls;
mod geometry;
mod render;
mod sprites;
mod surface;
mod text;

pub use surface::VideoSurface;

/// Что нажал курсор в оверлее полноэкранного видео.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum VideoControlHit {
    /// Кнопка play/pause.
    PlayPause,
    /// Кнопка предыдущего трека.
    Previous,
    /// Кнопка следующего трека.
    Next,
    /// Шкала: доля длительности, куда нужно перемотать (0…1).
    Seek(f32),
    /// Шкала громкости: новое значение (0…1).
    Volume(f32),
}

pub(crate) fn strip_height_for(size: PhysicalSize<u32>) -> u32 {
    let top = VIDEO_CONTROLS_STRIP_TOP / VIDEO_CONTROLS_DESIGN[1] * size.height as f32;
    (size.height as f32 - top).round().max(1.0) as u32
}

pub(crate) fn scale_rect(rect: [f32; 4], sx: f32, sy: f32) -> [f32; 4] {
    [rect[0] * sx, rect[1] * sy, rect[2] * sx, rect[3] * sy]
}

/// Прямоугольник строки для [`draw_text_block`] с центром по `center_y`.
///
/// `draw_text_block` центрирует в прямоугольнике высоту строки шрифта, а не
/// bbox глифов. Поэтому высоту берём из метрик шрифта: так таймеры и название
/// садятся на те же центры, что и текстовые слои PSD.
pub(crate) fn overlay_text_rect(
    font: &Font,
    font_px: f32,
    x: f32,
    center_y: f32,
    width: f32,
) -> [f32; 4] {
    let (ascent, descent) = font
        .horizontal_line_metrics(font_px)
        .map(|metrics| (metrics.ascent, metrics.descent))
        .unwrap_or((font_px * 0.8, -font_px * 0.2));
    let line_height = ascent - descent;
    [x, center_y - line_height * 0.5, width, line_height]
}
