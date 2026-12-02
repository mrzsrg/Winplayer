use super::*;

#[test]
fn video_sprite_covers_video_rect() {
    // `video_window.png` — чёрная подложка видеополя. Он обязан попадать
    // в `VIDEO_RECT` пиксель в пиксель: сдвиг оставил бы полосу фона, а
    // расхождение размера — рамку вокруг кадра.
    let landed = landed_content(VIDEO_RECT, "video_window");
    for (index, (got, want)) in landed.iter().zip(VIDEO_RECT.iter()).enumerate() {
        assert!(
            (got - want).abs() < 1e-4,
            "component {index}: {landed:?} != {VIDEO_RECT:?}"
        );
    }
    // Видеополе целиком внутри полотна главного окна.
    let design = WindowKind::Main.design_size();
    assert!(VIDEO_RECT[0] + VIDEO_RECT[2] <= design[0]);
    assert!(VIDEO_RECT[1] + VIDEO_RECT[3] <= design[1]);
}

#[test]
fn video_notice_sits_above_time_digits() {
    // Баннер «нет декодера» занимает строку бегущей строки и обязан
    // закончиться до цифр времени: иначе подсказка закрывает показания
    // прибора, пока звук продолжает играть.
    let notice = std::hint::black_box(VIDEO_NOTICE_RECT);
    let field = std::hint::black_box(VIDEO_RECT);
    let cells = std::hint::black_box(TIME_CELLS);
    let bottom = notice[1] + notice[3];
    let digits_top = cells
        .iter()
        .map(|cell| cell[1])
        .fold(f32::INFINITY, f32::min);
    assert!(notice[0] >= field[0]);
    assert!(
        notice[0] + notice[2] <= field[0] + field[2],
        "баннер выходит за ширину видеополя"
    );
    assert!(notice[1] >= field[1]);
    assert!(bottom <= field[1] + field[3]);
    assert!(bottom <= digits_top, "баннер перекрывает цифры времени");
}

#[test]
fn fill_rect_clips_and_blends() {
    let (width, height) = (16u32, 16u32);
    let mut pixels = vec![0u8; (width * height * 4) as usize];
    fill_rect(
        &mut pixels,
        width,
        height,
        [2.0, 3.0, 4.0, 5.0],
        [10, 20, 30, 255],
    );
    let inside = ((3 * width + 2) * 4) as usize;
    assert_eq!(&pixels[inside..inside + 4], &[10, 20, 30, 255]);
    let outside = ((3 * width + 1) * 4) as usize;
    assert_eq!(&pixels[outside..outside + 4], &[0, 0, 0, 0]);

    // Полупрозрачная заливка на прозрачном фоне сохраняет цвет, но получает
    // альфу — по ней баннер и перекрывает бегущую строку.
    let mut translucent = vec![0u8; (width * height * 4) as usize];
    fill_rect(
        &mut translucent,
        width,
        height,
        [0.0, 0.0, 4.0, 4.0],
        [200, 100, 50, 128],
    );
    let index = ((width + 1) * 4) as usize;
    for (channel, want) in [200i32, 100, 50, 128].into_iter().enumerate() {
        let got = translucent[index + channel] as i32;
        assert!((got - want).abs() <= 1, "канал {channel}: {got} != {want}");
    }
}

#[test]
fn video_controls_rects_fit_design_canvas() {
    // Оверлей полноэкранного видео живёт в design-пространстве
    // `video_control.psd` (2539×1573): X тянется по ширине окна, Y — по
    // высоте. Прямоугольник, вылезший за канву, на 16:9 уедет за экран,
    // поэтому все bbox'ы слоёв обязаны лежать внутри неё и ниже границы
    // текстового слоя — иначе таймеры, название и процент громкости не
    // попадут в текстуру.
    for (name, rect) in [
        ("track", VIDEO_CONTROLS_TRACK),
        ("fill", VIDEO_CONTROLS_FILL),
        ("handle", VIDEO_CONTROLS_HANDLE),
        ("handle_core", VIDEO_CONTROLS_HANDLE_CORE),
        ("handle_hover", VIDEO_CONTROLS_HANDLE_HOVER),
        ("prev", VIDEO_CONTROLS_PREV),
        ("play", VIDEO_CONTROLS_PLAY),
        ("next", VIDEO_CONTROLS_NEXT),
        ("volume_icon", VIDEO_CONTROLS_VOLUME_ICON),
        ("volume_track", VIDEO_CONTROLS_VOLUME_TRACK),
        ("volume_fill", VIDEO_CONTROLS_VOLUME_FILL),
        ("volume_handle", VIDEO_CONTROLS_VOLUME_HANDLE),
        ("volume_handle_core", VIDEO_CONTROLS_VOLUME_HANDLE_CORE),
        ("volume_handle_hover", VIDEO_CONTROLS_VOLUME_HANDLE_HOVER),
        ("volume_level", VIDEO_CONTROLS_VOLUME_LEVEL),
        ("time_left", VIDEO_CONTROLS_TIME_LEFT),
        ("time_right", VIDEO_CONTROLS_TIME_RIGHT),
    ] {
        assert!(
            rect[0] >= 0.0 && rect[1] >= 0.0,
            "{name}: отрицательное начало {rect:?}"
        );
        assert!(
            rect[0] + rect[2] <= VIDEO_CONTROLS_DESIGN[0],
            "{name}: {rect:?} выходит за ширину канвы"
        );
        assert!(
            rect[1] + rect[3] <= VIDEO_CONTROLS_DESIGN[1],
            "{name}: {rect:?} выходит за высоту канвы"
        );
        assert!(
            rect[1] >= VIDEO_CONTROLS_STRIP_TOP,
            "{name}: {rect:?} выше текстового слоя"
        );
    }
    // Название — текстовый слой с нулевой шириной: её считает код (от
    // левого края до кнопки play), важны только позиция и высота.
    assert_eq!(VIDEO_CONTROLS_TITLE[2], 0.0);
    let title_top = VIDEO_CONTROLS_TITLE[1];
    let title_bottom = title_top + VIDEO_CONTROLS_TITLE[3];
    assert!(
        title_top >= VIDEO_CONTROLS_STRIP_TOP,
        "название выше текстового слоя"
    );
    assert!(
        title_bottom <= VIDEO_CONTROLS_DESIGN[1],
        "название выходит за высоту канвы"
    );
}

#[test]
fn video_notice_paints_text_inside_banner_only() {
    let font = load_ui_font().expect("UI font");
    let design = WindowKind::Main.design_size();
    let width = design[0] as u32;
    let height = design[1] as u32;
    let mut pixels = vec![0u8; (width * height * 4) as usize];
    let notice = VideoNotice {
        title: "HEVC/H.265: В WINDOWS НЕТ ДЕКОДЕРА".to_owned(),
        hint: "Установите HEVC Video Extensions из Microsoft Store \
               или конвертируйте видео в H.264"
            .to_owned(),
    };
    paint_video_notice(&mut pixels, width, height, &font, &notice, 1.0, 1.0);

    let banner = VIDEO_NOTICE_RECT;
    let mut text_pixels = 0;
    for y in 0..height {
        for x in 0..width {
            let index = ((y * width + x) * 4) as usize;
            let inside = (x as f32) >= banner[0]
                && (x as f32) < banner[0] + banner[2]
                && (y as f32) >= banner[1]
                && (y as f32) < banner[1] + banner[3];
            if !inside {
                assert_eq!(
                    &pixels[index..index + 4],
                    &[0, 0, 0, 0],
                    "пиксель вне баннера изменён: ({x}, {y})"
                );
                continue;
            }
            // Фон баннера полупрозрачный (235), буквы поднимают альфу
            // почти до 255 — по этому счётчику видно, что текст нарисован.
            if pixels[index + 3] > 240 {
                text_pixels += 1;
            }
        }
    }
    assert!(text_pixels > 500, "текст баннера не нарисован");
}

#[test]
fn video_controls_buttons_sit_under_the_seek_track() {
    // Шкала прогресса лежит над группой prev/play/next, иначе кнопки
    // перекрывали бы жёлоб и хит-тест отдавал бы клик не тому элементу.
    let track = VIDEO_CONTROLS_TRACK;
    assert!(
        track[1] + track[3] < VIDEO_CONTROLS_PLAY[1],
        "шкала {track:?} перекрывает кнопки"
    );

    let play_cx = VIDEO_CONTROLS_PLAY[0] + VIDEO_CONTROLS_PLAY[2] * 0.5;
    let prev_cx = VIDEO_CONTROLS_PREV[0] + VIDEO_CONTROLS_PREV[2] * 0.5;
    let next_cx = VIDEO_CONTROLS_NEXT[0] + VIDEO_CONTROLS_NEXT[2] * 0.5;
    // prev/next симметричны относительно play: в коде они откладываются
    // от его центра, поэтому группа не разъезжается на широком окне.
    assert!(
        ((play_cx - prev_cx) - (next_cx - play_cx)).abs() < 0.01,
        "prev/play/next несимметричны: {prev_cx}, {play_cx}, {next_cx}"
    );
    assert!(prev_cx < play_cx && play_cx < next_cx);

    // Ползунок позиционируется центром на концах шкалы: в 0 и 100 % он не
    // должен вылезать за канву (иначе его срежет край окна).
    let handle_half = VIDEO_CONTROLS_HANDLE[2] * 0.5;
    assert!(
        track[0] - handle_half >= 0.0,
        "ползунок в 0 % уходит за левый край"
    );
    assert!(
        track[0] + track[2] + handle_half <= VIDEO_CONTROLS_DESIGN[0],
        "ползунок в 100 % уходит за правый край"
    );

    // Громкость: иконка, шкала и процент идут слева направо без наложений.
    let icon_right = VIDEO_CONTROLS_VOLUME_ICON[0] + VIDEO_CONTROLS_VOLUME_ICON[2];
    let volume_track_right = VIDEO_CONTROLS_VOLUME_TRACK[0] + VIDEO_CONTROLS_VOLUME_TRACK[2];
    assert!(
        icon_right <= VIDEO_CONTROLS_VOLUME_TRACK[0],
        "иконка громкости заходит на шкалу"
    );
    assert!(
        volume_track_right <= VIDEO_CONTROLS_VOLUME_LEVEL[0],
        "процент громкости налезает на шкалу"
    );
    let level_right = VIDEO_CONTROLS_VOLUME_LEVEL[0] + VIDEO_CONTROLS_VOLUME_LEVEL[2];
    assert!(
        level_right <= VIDEO_CONTROLS_DESIGN[0],
        "процент громкости выходит за канву"
    );
    let volume_handle_half = VIDEO_CONTROLS_VOLUME_HANDLE[2] * 0.5;
    assert!(VIDEO_CONTROLS_VOLUME_TRACK[0] - volume_handle_half >= 0.0);
    assert!(volume_track_right + volume_handle_half <= VIDEO_CONTROLS_DESIGN[0]);
}
