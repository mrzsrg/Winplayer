//! Измерение, обрезка и отрисовка текста.

use super::*;

#[derive(Clone, Copy)]
pub(crate) enum TextAlign {
    Left,
    Center,
    Right,
}

/// Ширина строки в пикселях при заданном размере шрифта.
pub(crate) fn measure_text(font: &Font, text: &str, font_px: f32) -> f32 {
    let font_px = font_px.max(1.0);
    text.chars()
        .map(|character| font.metrics(character, font_px).advance_width)
        .sum()
}

/// Обрезает строку по ширине и добавляет многоточие.
///
/// Нужно для путей в библиотеке: строка рисуется с клипом, но обрыв на
/// середине буквы выглядит как дефект, а многоточие явно показывает, что путь
/// длиннее колонки.
pub(crate) fn truncate_text(font: &Font, text: &str, font_px: f32, max_width: f32) -> String {
    if max_width <= 0.0 || text.is_empty() {
        return String::new();
    }
    if measure_text(font, text, font_px) <= max_width {
        return text.to_owned();
    }
    let ellipsis = "...";
    let budget = (max_width - measure_text(font, ellipsis, font_px)).max(0.0);
    let mut width = 0.0;
    let mut result = String::new();
    for character in text.chars() {
        let advance = font.metrics(character, font_px).advance_width;
        if width + advance > budget {
            break;
        }
        width += advance;
        result.push(character);
    }
    result.push_str(ellipsis);
    result
}

/// Сколько строк списка целиком помещается в поле между шапкой и нижним блоком.
///
/// `design_height` — высота макета окна в design-единицах. У окон со списком
/// (плейлист и библиотека) она следует за высотой окна, поэтому список
/// растягивается вместе с полем. Раньше библиотека показывала фиксированные
/// [`PL_VISIBLE_ROWS`] строк, и в поле 333…2538 (2205 design-единиц, то есть
/// 18 строк по 120) нижняя четверть всегда оставалась пустой.
pub(crate) fn list_rows(design_height: f32) -> usize {
    let footer_top = PL_LIST_BOTTOM + (design_height - PL_BASE_HEIGHT);
    let area = (footer_top - PL_ROW_RECT[1]).max(PL_ROW_RECT[3]);
    ((area / PL_ROW_RECT[3]).floor() as usize).max(1)
}

pub(crate) fn format_duration(secs: f64) -> String {
    let total = secs.max(0.0).round() as u64;
    let hours = total / 3600;
    let minutes = (total / 60) % 60;
    let seconds = total % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// Время на оверлее полноэкранного видео — всегда `H:MM:SS`.
///
/// В PSD таймеры нарисованы как `0:00:00`, и ширина строки не должна прыгать
/// при переходе через час: у видео длиной больше часа появляется старший разряд,
/// а не меняется формат всей строки.
pub(crate) fn format_control_time(secs: f64) -> String {
    let total = secs.max(0.0).round() as u64;
    let hours = total / 3600;
    let minutes = (total / 60) % 60;
    let seconds = total % 60;
    format!("{hours}:{minutes:02}:{seconds:02}")
}

/// Заливает прямоугольник (в пикселях текстуры) цветом с альфа-смешиванием.
///
/// Цвет задан в straight alpha, как и весь текстовый слой. При полной
/// прозрачности пиксели просто заменяются — так рисуется подложка баннера
/// поверх бегущей строки и ЖК-фона.
pub(crate) fn fill_rect(
    pixels: &mut [u8],
    tex_width: u32,
    tex_height: u32,
    rect: [f32; 4],
    color: [u8; 4],
) {
    let x0 = rect[0].max(0.0).floor() as i32;
    let y0 = rect[1].max(0.0).floor() as i32;
    let x1 = (rect[0] + rect[2]).min(tex_width as f32).ceil() as i32;
    let y1 = (rect[1] + rect[3]).min(tex_height as f32).ceil() as i32;
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let src_a = color[3] as f32 / 255.0;
    for y in y0..y1 {
        for x in x0..x1 {
            let index = ((y as u32 * tex_width + x as u32) * 4) as usize;
            if index + 3 >= pixels.len() {
                continue;
            }
            if color[3] == 255 {
                pixels[index..index + 4].copy_from_slice(&color);
                continue;
            }
            let dst_a = pixels[index + 3] as f32 / 255.0;
            let out_a = src_a + dst_a * (1.0 - src_a);
            if out_a <= 0.0 {
                continue;
            }
            for channel in 0..3 {
                let src = color[channel] as f32 / 255.0;
                let dst = pixels[index + channel] as f32 / 255.0;
                let value = (src * src_a + dst * dst_a * (1.0 - src_a)) / out_a;
                pixels[index + channel] = (value * 255.0).clamp(0.0, 255.0) as u8;
            }
            pixels[index + 3] = (out_a * 255.0).clamp(0.0, 255.0) as u8;
        }
    }
}

/// Рисует баннер-пояснение в видеополе в RGBA-буфер текстового слоя.
///
/// Баннер занимает верхнюю полосу [`VIDEO_RECT`] (см. [`VIDEO_NOTICE_RECT`]),
/// поэтому бегущая строка под ним не рисуется, а цифры времени остаются
/// видны. Вынесено из [`Renderer`] отдельной функцией, чтобы геометрию и
/// заливку можно было проверить без GPU.
pub(crate) fn paint_video_notice(
    pixels: &mut [u8],
    tex_width: u32,
    tex_height: u32,
    font: &Font,
    notice: &VideoNotice,
    sx: f32,
    sy: f32,
) {
    let tex_width = tex_width.max(1);
    let tex_height = tex_height.max(1);
    let banner = [
        VIDEO_NOTICE_RECT[0] * sx,
        VIDEO_NOTICE_RECT[1] * sy,
        VIDEO_NOTICE_RECT[2] * sx,
        VIDEO_NOTICE_RECT[3] * sy,
    ];
    fill_rect(pixels, tex_width, tex_height, banner, VIDEO_NOTICE_BG);

    let inset = 20.0 * sx;
    let text_width = (banner[2] - inset * 2.0).max(1.0);
    let title_px = (VIDEO_NOTICE_TITLE_FONT * sy).max(1.0);
    let hint_px = (VIDEO_NOTICE_HINT_FONT * sy).max(1.0);
    let title = truncate_text(font, &notice.title, title_px, text_width);
    let hint = truncate_text(font, &notice.hint, hint_px, text_width);
    draw_text_block(
        pixels,
        tex_width,
        tex_height,
        font,
        &title,
        [
            banner[0] + inset,
            banner[1] + 6.0 * sy,
            text_width,
            46.0 * sy,
        ],
        title_px,
        TextAlign::Center,
        TEXT_COLOR,
        Some(banner),
    );
    draw_text_block(
        pixels,
        tex_width,
        tex_height,
        font,
        &hint,
        [
            banner[0] + inset,
            banner[1] + 52.0 * sy,
            text_width,
            46.0 * sy,
        ],
        hint_px,
        TextAlign::Center,
        TEXT_COLOR_SELECTED,
        Some(banner),
    );
}

/// Рисует строку TTF в RGBA-буфер (цвет + альфа покрытия).
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_text_block(
    pixels: &mut [u8],
    tex_width: u32,
    tex_height: u32,
    font: &Font,
    text: &str,
    rect: [f32; 4],
    font_px: f32,
    align: TextAlign,
    color: [u8; 4],
    clip: Option<[f32; 4]>,
) {
    if text.is_empty() || tex_width == 0 || tex_height == 0 {
        return;
    }
    let font_px = font_px.max(1.0);
    let mut total = 0.0f32;
    for character in text.chars() {
        total += font.metrics(character, font_px).advance_width;
    }
    let mut pen_x = match align {
        TextAlign::Left => rect[0],
        TextAlign::Center => rect[0] + (rect[2] - total) * 0.5,
        TextAlign::Right => rect[0] + rect[2] - total,
    };
    let line = font.horizontal_line_metrics(font_px);
    let (ascent, descent) = line
        .map(|metrics| (metrics.ascent, metrics.descent))
        .unwrap_or((font_px * 0.8, -font_px * 0.2));
    let line_height = ascent - descent;
    let baseline = rect[1] + (rect[3] - line_height) * 0.5 + ascent;

    let clip = clip.unwrap_or([0.0, 0.0, tex_width as f32, tex_height as f32]);
    let clip_x0 = clip[0].max(0.0).floor() as i32;
    let clip_y0 = clip[1].max(0.0).floor() as i32;
    let clip_x1 = (clip[0] + clip[2]).min(tex_width as f32).ceil() as i32;
    let clip_y1 = (clip[1] + clip[3]).min(tex_height as f32).ceil() as i32;
    if clip_x1 <= clip_x0 || clip_y1 <= clip_y0 {
        return;
    }

    for character in text.chars() {
        if character == '\n' {
            continue;
        }
        let (metrics, bitmap) = font.rasterize(character, font_px);
        let glyph_x = pen_x + metrics.xmin as f32;
        let glyph_y = baseline - (metrics.height as f32 + metrics.ymin as f32);
        pen_x += metrics.advance_width;

        let x0 = (glyph_x.floor() as i32).max(clip_x0);
        let y0 = (glyph_y.floor() as i32).max(clip_y0);
        let x1 = ((glyph_x + metrics.width as f32).ceil() as i32).min(clip_x1);
        let y1 = ((glyph_y + metrics.height as f32).ceil() as i32).min(clip_y1);
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        for y in y0..y1 {
            for x in x0..x1 {
                let gx = x - glyph_x.floor() as i32;
                let gy = y - glyph_y.floor() as i32;
                if gx < 0 || gy < 0 || gx as usize >= metrics.width || gy as usize >= metrics.height
                {
                    continue;
                }
                let coverage = bitmap[gy as usize * metrics.width + gx as usize];
                if coverage == 0 {
                    continue;
                }
                let index = ((y as u32 * tex_width + x as u32) * 4) as usize;
                if index + 3 >= pixels.len() {
                    continue;
                }
                let src_a = (coverage as f32 / 255.0) * (color[3] as f32 / 255.0);
                let dst_a = pixels[index + 3] as f32 / 255.0;
                let out_a = src_a + dst_a * (1.0 - src_a);
                if out_a <= 0.0 {
                    continue;
                }
                for channel in 0..3 {
                    let src = color[channel] as f32 / 255.0;
                    let dst = pixels[index + channel] as f32 / 255.0;
                    let value = (src * src_a + dst * dst_a * (1.0 - src_a)) / out_a;
                    pixels[index + channel] = (value * 255.0).clamp(0.0, 255.0) as u8;
                }
                pixels[index + 3] = (out_a * 255.0).clamp(0.0, 255.0) as u8;
            }
        }
    }
}

/// Рисует текст в design-координатах, переводя их в пиксели текстуры.
///
/// `sx`/`sy` — сколько пикселей окна приходится на одну design-единицу.
/// У окон со списком они совпадают, поэтому надписи не «плющит» при
/// изменении высоты окна.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_scaled(
    pixels: &mut [u8],
    tex_width: u32,
    tex_height: u32,
    font: &Font,
    text: &str,
    rect: [f32; 4],
    font_design: f32,
    align: TextAlign,
    color: [u8; 4],
    sx: f32,
    sy: f32,
) {
    let rect = [rect[0] * sx, rect[1] * sy, rect[2] * sx, rect[3] * sy];
    draw_text_block(
        pixels,
        tex_width,
        tex_height,
        font,
        text,
        rect,
        (font_design * sy).max(1.0),
        align,
        color,
        Some(rect),
    );
}
