use super::*;

#[test]
fn spectrum_grid_uses_all_eight_rows() {
    // В фоне сетка 16×8: нижний ряд заканчивается на 742.
    assert_eq!(SPECTRUM_ROWS, 8);
    let bottom = SPECTRUM_ORIGIN[1] + (SPECTRUM_ROWS - 1) as f32 * SPECTRUM_PITCH[1];
    assert!((bottom - 726.0).abs() < 0.5, "bottom row at {bottom}");
    assert!((bottom + SPECTRUM_CELL[1] - 742.0).abs() < 0.5);
    // Соседние ячейки не перекрываются и лежат внутри ряда.
    for (axis, (pitch, cell)) in SPECTRUM_PITCH.iter().zip(SPECTRUM_CELL.iter()).enumerate() {
        assert!(
            pitch >= cell,
            "шаг сетки по оси {axis} меньше ячейки: {pitch} < {cell}"
        );
    }
    // Последняя колонка попадает в замеренную сетку фона.
    let last_col = SPECTRUM_ORIGIN[0] + (SPECTRUM_COLS - 1) as f32 * SPECTRUM_PITCH[0];
    assert!((last_col - 2818.0).abs() < 1.0, "last column at {last_col}");
}

#[test]
fn list_rows_fill_whole_field() {
    // Библиотека: высота окна равна макету, и поле 333…2538 (2205
    // design-единиц) вмещает 18 строк по 120. Фиксированные 14 строк
    // оставляли нижнюю четверть поля пустой — это и была жалоба на
    // «неиспользуемое поле».
    assert_eq!(list_rows(PL_BASE_HEIGHT), 18);
    // Поле целиком: 2205 / 120 = 18.375 → 18 полных строк, остаток 45.
    let field = PL_LIST_BOTTOM - PL_ROW_RECT[1];
    assert_eq!(field, 18.0 * PL_ROW_RECT[3] + 45.0);
    // Уменьшенное окно: поле укорачивается вместе с высотой макета.
    assert_eq!(
        list_rows(PL_BASE_HEIGHT - (field - 14.0 * PL_ROW_RECT[3])),
        14
    );
    // Даже самое низкое окно показывает хотя бы одну строку.
    assert_eq!(list_rows(PL_BASE_HEIGHT - field), 1);
    // Выше макета строки добавляются в том же ритме.
    assert_eq!(list_rows(PL_BASE_HEIGHT + 10.0 * PL_ROW_RECT[3]), 28);
}

#[test]
fn text_quad_natural_is_top_left_anchored() {
    // Пока текст не пересобран под новый размер окна, текстура выводится
    // натуральным размером. Привязка к верхнему левому углу: шапка и
    // строки плейлиста остаются на месте, а не уезжают вниз вместе с
    // нижней гранью (раньше квад рос от нижнего левого угла).
    let vertices = text_quad_vertices([0.5, 0.25]);
    assert_eq!(vertices[0], [-1.0, 1.0, 0.0, 0.0]);
    assert_eq!(vertices[1], [0.0, 1.0, 1.0, 0.0]);
    assert_eq!(vertices[2], [-1.0, 0.5, 0.0, 1.0]);
    // [1, 1] — текстура натянута на всё окно без сдвигов.
    let full = text_quad_vertices([1.0, 1.0]);
    assert_eq!(full[1], [1.0, 1.0, 1.0, 0.0]);
    assert_eq!(full[5], [-1.0, -1.0, 0.0, 1.0]);
}

#[test]
fn shape_mask_keeps_beveled_corners() {
    // Полотно 8×8 с диагональным срезом в левом верхнем углу: строка y
    // непрозрачна начиная с x = y, как у фона с косым углом.
    let mut image = image::RgbaImage::from_pixel(8, 8, image::Rgba([20, 20, 20, 255]));
    for y in 0..4u32 {
        for x in 0..y {
            image.put_pixel(x, y, image::Rgba([0, 0, 0, 0]));
        }
    }
    let rows = alpha_span_rows(&image);
    assert_eq!(rows[0], vec![(0, 8)]);
    assert_eq!(rows[3], vec![(3, 8)]);
    assert_eq!(rows[4], vec![(0, 8)], "ниже среза строка снова полная");
}

#[test]
fn merged_spans_join_wheel_holes() {
    // Оболочка кассеты рвётся на куски вокруг прозрачных окон катушек;
    // прямоугольники колёс должны снова склеить силуэт в один отрезок.
    assert_eq!(
        merge_spans(vec![(8, 12), (0, 4), (3, 6), (10, 18)]),
        vec![(0, 6), (8, 18)]
    );
}

#[test]
fn nota_shape_disc_covers_reel_overhang() {
    // Фон «Ноты» непрозрачен только от x = 143 до x = 2448, а левая
    // катушка свисает левее корпуса. Диск, который она заметает при
    // вращении, должен расширить силуэт до кромки полотна — иначе
    // оконный регион обрежет катушку по корпусу.
    let mut mask = ShapeMask {
        layout: ShapeLayout::Direct,
        rows: vec![vec![(143, 2448)]; 2705],
        design_width: 2564,
        row_scale: 1.0,
    };
    mask.add_swept_disc([633.0, 682.0], 633.0);
    // Через центр катушки диск доходит до левой кромки полотна.
    assert_eq!(mask.row(682), &[(0, 2448)]);
    // Выше диска силуэт прежний: катушка туда не достаёт.
    assert_eq!(mask.row(10), &[(143, 2448)]);
}

#[test]
fn sprite_sweep_radius_uses_farthest_opaque_pixel() {
    let mut image = image::RgbaImage::from_pixel(9, 9, image::Rgba([0, 0, 0, 0]));
    image.put_pixel(0, 4, image::Rgba([20, 20, 20, 255]));
    image.put_pixel(8, 4, image::Rgba([20, 20, 20, 255]));
    let radius = sprite_sweep_radius(&image, [4.5, 4.5]).unwrap();
    assert!((radius - 4.0).abs() < 0.01, "radius = {radius}");
}

#[test]
fn list_shape_uses_full_width_in_middle() {
    // Маска плейлиста: срезы сверху и снизу, середина списка непрозрачна.
    let mask = ShapeMask {
        layout: ShapeLayout::List,
        rows: vec![vec![(10, 90)]; PL_BASE_HEIGHT as usize],
        design_width: 100,
        row_scale: 1.0,
    };
    let footer_top = PL_LIST_BOTTOM + 300.0;
    // Верхний срез берётся из маски 1:1.
    assert_eq!(mask.source_row(100.0, footer_top), Some(100));
    // Середина списка непрозрачна: силуэт — вся ширина окна.
    assert_eq!(mask.source_row(1000.0, footer_top), None);
    // Нижний срез сдвинут вместе с нижним блоком окна.
    assert_eq!(
        mask.source_row(footer_top + 5.5, footer_top),
        Some(PL_LIST_BOTTOM as isize + 5)
    );
}

#[test]
fn window_shape_scales_mask_to_window_size() {
    // Маска 100×100 с косым верхом: первые 10 строк уже срезаны по 10 px.
    let mask = ShapeMask {
        layout: ShapeLayout::Direct,
        rows: (0..100)
            .map(|y| vec![if y < 10 { (10, 90) } else { (0, 100) }])
            .collect(),
        design_width: 100,
        row_scale: 1.0,
    };
    let full = shape_to_window(&mask, [100.0, 100.0], 0.0, PhysicalSize::new(100, 100));
    for y in 0..100u32 {
        let expected = if y < 10 { (10, 90) } else { (0, 100) };
        assert_eq!(full[y as usize], (y, expected.0, expected.1), "row {y}");
    }
    // Вдвое меньшее окно: контур сохраняет форму, а не остаётся в design-
    // пикселях (иначе регион обрезал бы половину окна).
    let half = shape_to_window(&mask, [100.0, 100.0], 0.0, PhysicalSize::new(50, 50));
    for y in 0..50u32 {
        let expected = if y < 5 { (5, 45) } else { (0, 50) };
        assert_eq!(half[y as usize], (y, expected.0, expected.1), "row {y}");
    }
}

#[test]
fn nota_shape_fills_counter_hole_but_keeps_handle_gap_open() {
    // В фоне «Ноты» две прозрачные области: прорезь счётчика (под ней
    // нарисованы кадр и ленты) и зазор между ручкой и корпусом (за ним
    // рабочий стол). Прорезь закрывает прямоугольник кадра, зазор
    // остаётся дырой в регионе — иначе в фолбэке без premultiplied alpha
    // под ручкой был бы чёрный прямоугольник.
    let mut image = image::RgbaImage::from_pixel(20, 3, image::Rgba([40, 40, 40, 255]));
    for y in 0..3 {
        for x in 8..12 {
            image.put_pixel(x, y, image::Rgba([0, 0, 0, 0]));
        }
    }
    let mut mask = ShapeMask::from_image(&image, ShapeLayout::Direct, 3.0);
    assert_eq!(mask.row(0), &[(0, 8), (12, 20)], "пока прорезь не закрыта");
    // Прямоугольник кадра шире прорези — как NOTA_COUNTER_FRAME.
    mask.add_rect([7.0, 0.0, 6.0, 3.0]);
    assert_eq!(mask.row(0), &[(0, 20)]);
}

#[test]
fn main_background_shape_has_beveled_corners() {
    // Настоящий фон главного окна: полотно 3007×1189 вчетверо крупнее
    // design-пространства (751.75×297.25), а углы срезаны под 45°.
    let path = main_window_sprites().join("main_background.png");
    let image = image::open(&path)
        .unwrap_or_else(|error| panic!("open {}: {error}", path.display()))
        .to_rgba8();
    let design = WindowKind::Main.design_size();
    let mask = ShapeMask::from_image(&image, ShapeLayout::Direct, design[1]);
    // Окно почти в design-размере, но в целых физических пикселях.
    let size = PhysicalSize::new(752, 297);
    let spans = shape_to_window(&mask, design, 0.0, size);
    let width = size.width;

    // Верхняя и нижняя строки срезаны с обеих сторон: иначе на машинах
    // без premultiplied alpha уголки окна остались бы чёрным прямоугольником.
    for row in [0usize, spans.len() - 1] {
        let (y, left, right) = spans[row];
        assert_eq!(y as usize, row);
        assert!((3..=20).contains(&left), "row {row}: left {left}");
        assert!(
            (width - 20..=width - 3).contains(&right),
            "row {row}: right {right}"
        );
    }
    // Срез занимает всего несколько строк: 32 px текстуры = 8 px окна.
    // Если строку маски брать по design-y напрямую, срез растянулся бы
    // на 32 px и нижний угол никогда бы не попал в контур.
    assert_eq!(spans[10], (10, 0, width));
    // Середина окна непрозрачна на всю ширину.
    assert_eq!(spans[148], (148, 0, width));
}
