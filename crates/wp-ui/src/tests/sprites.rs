use super::*;

#[test]
fn vu_sprites_are_drawn_one_to_one() {
    // Спрайт рисуется по своей видимой части и всегда 1:1: размер берётся
    // из bbox непрозрачных пикселей, а не из draw-rect. Поэтому промах в
    // прямоугольнике больше не растягивает шкалу — он сдвигает её целиком.
    for (side, vu) in [("left", &VU_LEFT), ("right", &VU_RIGHT)] {
        for (part, rect, name) in vu_parts(vu) {
            let landed = landed_content(rect, name);
            let shifted = landed_content(
                [rect[0] + 37.0, rect[1] + 11.0, rect[2] * 1.3, rect[3] * 0.7],
                name,
            );
            assert!(
                (shifted[2] - landed[2]).abs() < 1e-4 && (shifted[3] - landed[3]).abs() < 1e-4,
                "{side} {part} ({name}): растянутый rect изменил размер видимой части \
                     {landed:?} -> {shifted:?}"
            );
            assert!(
                (shifted[0] - landed[0] - 37.0).abs() < 1e-4
                    && (shifted[1] - landed[1] - 11.0).abs() < 1e-4,
                "{side} {part} ({name}): сдвиг rect дал {landed:?} -> {shifted:?}"
            );
        }
    }
}

#[test]
fn content_quad_ignores_transparent_padding() {
    // Полотно 100×50, видимая часть 80×40 со сдвигом (10, 5) — так выглядит
    // слой, у которого в PSD осталась прозрачная рамка.
    let size = [100, 50];
    let content = [10.0, 5.0, 80.0, 40.0];
    let (quad, uv) = content_quad([200.0, 300.0, 100.0, 50.0], size, content).unwrap();
    // На экран попадает только видимая часть: 1:1, со сдвигом на поле.
    assert_eq!(quad, [210.0, 305.0, 80.0, 40.0]);
    assert_eq!(uv, [0.1, 0.1, 0.9, 0.9]);

    // Прямоугольник больше полотна: спрайт всё равно 1:1, «растягивать»
    // нечего — меняется только точка, вокруг которой он стоит.
    let (wide, uv_wide) = content_quad([200.0, 300.0, 250.0, 130.0], size, content).unwrap();
    assert_eq!(wide, quad);
    assert_eq!(uv_wide, uv);

    // Прозрачных полей нет — видимая часть занимает всё полотно, и это
    // ровно прежнее поведение: спрайт встаёт в свой прямоугольник.
    let (full, uv_full) =
        content_quad([0.0, 0.0, 40.0, 70.0], [40, 70], [0.0, 0.0, 40.0, 70.0]).unwrap();
    assert_eq!(full, [0.0, 0.0, 40.0, 70.0]);
    assert_eq!(uv_full, [0.0, 0.0, 1.0, 1.0]);

    // Полностью прозрачный спрайт рисовать нечем.
    assert!(content_quad([0.0, 0.0, 10.0, 10.0], [10, 10], [0.0, 0.0, 0.0, 0.0]).is_none());
}

#[test]
fn lcd_time_separators_blink_once_per_second() {
    // Первая половина секунды двоеточия горят, вторая — погашены.
    assert!(lcd_blink_lit(0.0));
    assert!(lcd_blink_lit(0.49));
    assert!(!lcd_blink_lit(0.5));
    assert!(!lcd_blink_lit(0.99));
    // Следующая секунда начинается с новой вспышки.
    assert!(lcd_blink_lit(1.0));
    assert!(lcd_blink_lit(1.49));
    assert!(!lcd_blink_lit(1.5));
    // Отрицательное время после сброса не должно гасить точки навсегда.
    assert!(!lcd_blink_lit(-0.1));
    assert!(lcd_blink_lit(-1.0));
}

#[test]
fn lcd_time_separator_sprites_match_psd_rects() {
    for (name, rect) in TIME_SEPARATORS {
        assert_eq!(
            sprite_canvas(name),
            (rect[2] as u32, rect[3] as u32),
            "{name}: полотно PNG не совпадает с draw-rect {rect:?} — \
                 пересоберите спрайты (`python tools/export_main_window.py`)"
        );
    }
    // Первое двоеточие стоит между часами и десятками минут, второе —
    // между минутами и секундами; обе точки на одной высоте.
    let first = TIME_SEPARATORS[0].1;
    let second = TIME_SEPARATORS[1].1;
    assert!(first[0] > TIME_CELLS[0][0] + TIME_CELLS[0][2]);
    assert!(first[0] + first[2] < TIME_CELLS[1][0]);
    assert!(second[0] > TIME_CELLS[2][0] + TIME_CELLS[2][2]);
    assert!(second[0] + second[2] < TIME_CELLS[3][0]);
    assert_eq!(first[1], second[1]);
    assert_eq!(first[3], second[3]);
}

#[test]
fn vu_sprites_do_not_jump_between_states() {
    // Включённый и погашенный варианты обязаны ставиться в одну и ту же
    // точку канвы и иметь полотно одного размера: только тогда рисунок
    // ложится в ту же систему координат, и при включении прибора подсветка
    // не перескакивает относительно корпуса.
    for (side, vu) in [("left", &VU_LEFT), ("right", &VU_RIGHT)] {
        for (part, lit, lit_name, off, off_name) in [
            ("dial", vu.dial, vu.dial_name, vu.dial_off, vu.dial_off_name),
            (
                "mechanism",
                vu.mechanism,
                vu.mechanism_name,
                vu.mechanism_off,
                vu.mechanism_off_name,
            ),
        ] {
            assert_eq!(
                sprite_canvas(lit_name),
                sprite_canvas(off_name),
                "{side} {part}: {lit_name} и {off_name} экспортированы разными полотнами"
            );
            assert!(
                (lit[0] - off[0]).abs() < 0.01 && (lit[1] - off[1]).abs() < 0.01,
                "{side} {part}: origin {lit:?} != {off:?}"
            );
            // Сам рисунок внутри полотна тоже не должен уезжать: допускаем
            // пару пикселей — у горящей и погашенной шкалы графика разная
            // (у левой горящей верхняя строка полотна пустая).
            let lit_content = landed_content(lit, lit_name);
            let off_content = landed_content(off, off_name);
            for axis in 0..4 {
                assert!(
                    (lit_content[axis] - off_content[axis]).abs() <= 2.0,
                    "{side} {part}: {lit_name} {lit_content:?} != {off_name} {off_content:?}"
                );
            }
        }
    }
}

#[test]
fn main_window_sprites_match_their_draw_rects() {
    // PNG копируется из PSD вместе с полотном слоя, а draw-rect — это его
    // координаты на канве. Растянуть спрайт теперь невозможно (видимая
    // часть рисуется 1:1 по альфа-каналу), но если слой в PSD подвинули или
    // пересобрали PNG, а прямоугольник в коде забыли — спрайт уедет на
    // разницу. Тест ловит такой промах сразу по всем спрайтам окна.
    let mut checked: Vec<(&str, [f32; 4])> = Vec::new();
    for vu in [&VU_LEFT, &VU_RIGHT] {
        for (_, rect, name) in vu_parts(vu) {
            checked.push((name, rect));
        }
    }
    for button in &MAIN_BUTTONS {
        for name in [button.normal, button.hover, button.pressed] {
            checked.push((name, button.rect));
        }
    }
    checked.extend(LCD_LABELS);
    checked.extend([
        ("main_ind_play", PLAY_INDICATOR_RECT),
        ("main_ind_pause", PAUSE_INDICATOR_RECT),
        ("main_mono", MONO_INDICATOR_RECT),
        ("main_stereo", STEREO_INDICATOR_RECT),
        (
            "main_spec_cell_lit",
            [
                SPECTRUM_ORIGIN[0],
                SPECTRUM_ORIGIN[1],
                SPECTRUM_CELL[0],
                SPECTRUM_CELL[1],
            ],
        ),
        (
            "backlighting_on",
            [0.0, 0.0, BACKLIGHT_SIZE, BACKLIGHT_SIZE],
        ),
        (
            "balance_lvl",
            [0.0, 0.0, BALANCE_LEVEL_SIZE[0], BALANCE_LEVEL_SIZE[1]],
        ),
    ]);

    for (name, rect) in checked {
        let path = main_window_sprites().join(format!("{name}.png"));
        let image = image::open(&path)
            .unwrap_or_else(|error| panic!("open {}: {error}", path.display()))
            .to_rgba8();
        assert_eq!(
            (image.width() as f32, image.height() as f32),
            (rect[2], rect[3]),
            "{name}: полотно PNG не совпадает с draw-rect {rect:?} — \
                 спрайт будет растянут; обновите прямоугольник по bbox слоя \
                 (`python tools/export_main_window.py` печатает таблицу)"
        );
    }
}
