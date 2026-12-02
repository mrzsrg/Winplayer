//! Альфа-маски окон: силуэт, регионы и катушки «Ноты».

use super::*;

/// Порог альфы, с которого пиксель считается частью силуэта окна.
///
/// Порог намеренно низкий: там, где поверхность не умеет premultiplied alpha,
/// пиксели с малой альфой всё равно выводятся (потемневшими из-за
/// предумножения цвета). Если их отрезать регионом, по кромке появится
/// «дырка» вместо плавного края.
pub(crate) const SHAPE_ALPHA_MIN: u8 = 8;

/// Как альфа-маска «обложки» соотносится с design-пространством окна.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShapeLayout {
    /// Маска растягивается на всё design-пространство окна: у главного окна
    /// полотно фона крупнее макета в `DESIGN_SCALE` раз, у кассеты совпадает.
    Direct,
    /// Плейлист и библиотека: верхний и нижний срезы фона рисуются 1:1,
    /// а середина (список) растягивается и всегда непрозрачна.
    List,
}

/// Силуэт окна по альфа-каналу его «обложки».
///
/// Нужен только там, где поверхность окна не поддерживает premultiplied alpha
/// (например, DX12 в wgpu): тогда прозрачные уголки фона выводятся чёрным
/// прямоугольником, и форму приходится задавать оконным регионом Windows.
#[derive(Clone)]
pub(crate) struct ShapeMask {
    pub(crate) layout: ShapeLayout,
    /// Отрезки силуэта по строкам маски: `(x0, x1)` в пикселях маски.
    pub(crate) rows: Vec<Vec<(u32, u32)>>,
    /// Ширина полотна маски в пикселях: по ней нормируются отрезки `rows`.
    pub(crate) design_width: u32,
    /// Во сколько строк маски превращается одна design-единица по вертикали.
    ///
    /// У главного окна полотно фона крупнее design-пространства в
    /// `DESIGN_SCALE` раз, поэтому строку маски нельзя брать прямо по
    /// `design_y`. У списка и кассеты строки маски уже в design-единицах —
    /// множитель 1.
    pub(crate) row_scale: f32,
}

impl ShapeMask {
    pub(crate) fn from_image(
        image: &image::RgbaImage,
        layout: ShapeLayout,
        design_height: f32,
    ) -> Self {
        let (width, height) = image.dimensions();
        let row_scale = match layout {
            ShapeLayout::Direct => height as f32 / design_height.max(1.0),
            ShapeLayout::List => 1.0,
        };
        Self {
            layout,
            rows: alpha_span_rows(image),
            design_width: width,
            row_scale,
        }
    }

    /// Отрезки силуэта в строке `row`; пусто, если строка вне маски.
    pub(crate) fn row(&self, row: isize) -> &[(u32, u32)] {
        usize::try_from(row)
            .ok()
            .and_then(|row| self.rows.get(row))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Добавляет в силуэт прямоугольник (design-единицы).
    ///
    /// Нужен для узлов, которые лежат под фоном в прорези: у «Ноты» это окно
    /// счётчика — кадр и ленты рисуются ДО фона, и без прямоугольника регион
    /// вырезал бы счётчик из окна.
    pub(crate) fn add_rect(&mut self, rect: [f32; 4]) {
        if rect[2] <= 0.0 || rect[3] <= 0.0 || self.row_scale <= 0.0 {
            return;
        }
        let scale = self.row_scale;
        let top = (rect[1] * scale).floor().max(0.0) as usize;
        let bottom = (((rect[1] + rect[3]) * scale).ceil().max(0.0) as usize).min(self.rows.len());
        let span = (
            (rect[0] * scale).floor().max(0.0) as u32,
            ((rect[0] + rect[2]) * scale).ceil().max(0.0) as u32,
        );
        for (_, spans) in self.rows.iter_mut().enumerate().take(bottom).skip(top) {
            let mut merged = std::mem::take(spans);
            merged.push(span);
            *spans = merge_spans(merged);
        }
    }

    /// Добавляет в силуэт диск, который заметает вращающийся спрайт.
    ///
    /// `center` и `radius` — в design-единицах. У раскладки `Direct` полотно
    /// маски совпадает с design-пространством пиксель в пиксель
    /// (`row_scale` = 1), поэтому координаты диска ложатся прямо в строки
    /// маски. Пересекающиеся с корпусом отрезки склеиваются, чтобы
    /// [`shape_to_window`] не строил наложение прямоугольников.
    pub(crate) fn add_swept_disc(&mut self, center: [f32; 2], radius: f32) {
        if radius <= 0.0 || self.row_scale <= 0.0 {
            return;
        }
        let scale = self.row_scale;
        let top = ((center[1] - radius) * scale).floor().max(0.0) as usize;
        let bottom = (((center[1] + radius) * scale).ceil().max(0.0) as usize).min(self.rows.len());
        for (row, spans) in self.rows.iter_mut().enumerate().take(bottom).skip(top) {
            let design_y = (row as f32 + 0.5) / scale;
            let dy = design_y - center[1];
            let half_squared = radius * radius - dy * dy;
            if half_squared <= 0.0 {
                continue;
            }
            let half = half_squared.sqrt();
            let span = (
                ((center[0] - half) * scale).floor().max(0.0) as u32,
                ((center[0] + half) * scale).ceil().max(0.0) as u32,
            );
            let mut merged = std::mem::take(spans);
            merged.push(span);
            *spans = merge_spans(merged);
        }
    }

    /// Переводит design-строку в строку маски с учётом раскладки.
    ///
    /// `None` — непрозрачная середина списка: её силуэт занимает всю ширину,
    /// и отдельная маска для неё не нужна.
    pub(crate) fn source_row(&self, design_y: f32, footer_top: f32) -> Option<isize> {
        match self.layout {
            ShapeLayout::Direct => Some((design_y * self.row_scale).floor() as isize),
            ShapeLayout::List => {
                if design_y < PL_BACKGROUND_TOP {
                    Some(design_y.floor() as isize)
                } else if design_y < footer_top {
                    None
                } else {
                    Some((PL_LIST_BOTTOM + (design_y - footer_top)).floor() as isize)
                }
            }
        }
    }
}

/// Считает отрезки непрозрачных пикселей по каждой строке изображения.
pub(crate) fn alpha_span_rows(image: &image::RgbaImage) -> Vec<Vec<(u32, u32)>> {
    let (width, height) = image.dimensions();
    let mut rows = Vec::with_capacity(height as usize);
    for y in 0..height {
        let mut spans = Vec::new();
        let mut start = None;
        for x in 0..width {
            let visible = image.get_pixel(x, y).0[3] >= SHAPE_ALPHA_MIN;
            match (visible, start) {
                (true, None) => start = Some(x),
                (false, Some(begin)) => {
                    spans.push((begin, x));
                    start = None;
                }
                _ => {}
            }
        }
        if let Some(begin) = start {
            spans.push((begin, width));
        }
        rows.push(spans);
    }
    rows
}

/// Объединяет пересекающиеся отрезки одной строки (сортирует и склеивает).
pub(crate) fn merge_spans(mut spans: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
    spans.retain(|(start, end)| end > start);
    spans.sort_unstable();
    let mut merged: Vec<(u32, u32)> = Vec::with_capacity(spans.len());
    for (start, end) in spans {
        match merged.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    merged
}

/// Переводит силуэт в контур окна: строки `(y, x0, x1)` в физических пикселях.
pub(crate) fn shape_to_window(
    mask: &ShapeMask,
    design_size: [f32; 2],
    footer_top: f32,
    size: PhysicalSize<u32>,
) -> Vec<(u32, u32, u32)> {
    let width = size.width.max(1);
    let height = size.height.max(1);
    let design_width = mask.design_width.max(1) as f32;
    let design_height = design_size[1].max(1.0);
    let mut spans = Vec::with_capacity(height as usize);
    for y in 0..height {
        let design_y = (y as f32 + 0.5) * design_height / height as f32;
        let Some(row) = mask.source_row(design_y, footer_top) else {
            // Непрозрачная середина списка: силуэт занимает всю ширину.
            spans.push((y, 0, width));
            continue;
        };
        for &(x0, x1) in mask.row(row) {
            let left = (x0 as f32 / design_width * width as f32).round();
            let right = (x1 as f32 / design_width * width as f32).round();
            let left = left.clamp(0.0, width as f32) as u32;
            let right = right.clamp(0.0, width as f32) as u32;
            if right > left {
                spans.push((y, left, right));
            }
        }
    }
    spans
}

/// Силуэт окна кассеты: оболочка скина плюс прямоугольники катушек.
///
/// В оболочке окна катушек прозрачные (катушки лежат под ней), поэтому маску
/// оболочки нужно объединить с прямоугольниками колёс — иначе регион вырезал
/// бы в кассете дырки.
pub(crate) fn kassette_shape_mask(spec: &KassetteSpec) -> Option<ShapeMask> {
    let image = match image::open(&spec.shell_path) {
        Ok(image) => image.to_rgba8(),
        Err(error) => {
            log::warn!(
                "kassette {}: shell alpha {}: {error}",
                spec.name,
                spec.shell_path.display()
            );
            return None;
        }
    };
    let (shell_width, shell_height) = image.dimensions();
    let shell_rows = alpha_span_rows(&image);
    let canvas_width = spec.canvas[0].max(1.0);
    let canvas_height = spec.canvas[1].max(1.0);
    let rows_count = canvas_height.round().max(1.0) as u32;
    let mut rows = Vec::with_capacity(rows_count as usize);
    for y in 0..rows_count {
        let source_y = ((y as f32 + 0.5) * shell_height as f32 / canvas_height)
            .floor()
            .min((shell_height - 1) as f32)
            .max(0.0) as usize;
        let mut spans: Vec<(u32, u32)> = shell_rows
            .get(source_y)
            .map(Vec::as_slice)
            .unwrap_or(&[])
            .iter()
            .map(|&(x0, x1)| {
                let start = (x0 as f32 * canvas_width / shell_width as f32).round();
                let end = (x1 as f32 * canvas_width / shell_width as f32).round();
                (
                    start.clamp(0.0, canvas_width) as u32,
                    end.clamp(0.0, canvas_width) as u32,
                )
            })
            .collect();
        // Катушки видны через прозрачные окна оболочки: добавляем их
        // прямоугольники, чтобы силуэт не разрезался на куски.
        for wheel in [spec.wheel_1_rect, spec.wheel_2_rect] {
            let top = wheel[1].max(0.0).floor() as u32;
            let bottom = (wheel[1] + wheel[3]).max(0.0).ceil() as u32;
            if y >= top && y < bottom {
                let start = wheel[0].max(0.0).round().clamp(0.0, canvas_width) as u32;
                let end = (wheel[0] + wheel[2])
                    .max(0.0)
                    .round()
                    .clamp(0.0, canvas_width) as u32;
                spans.push((start, end));
            }
        }
        rows.push(merge_spans(spans));
    }
    Some(ShapeMask {
        layout: ShapeLayout::Direct,
        rows,
        design_width: canvas_width as u32,
        row_scale: 1.0,
    })
}

/// Радиус диска, который заметает спрайт при вращении вокруг `pivot`.
///
/// `pivot` — в пикселях самого спрайта. `None` — в спрайте нет непрозрачных
/// пикселей, и добавлять в силуэт нечего.
pub(crate) fn sprite_sweep_radius(image: &image::RgbaImage, pivot: [f32; 2]) -> Option<f32> {
    let mut radius: f32 = 0.0;
    for (x, y, pixel) in image.enumerate_pixels() {
        if pixel.0[3] < SHAPE_ALPHA_MIN {
            continue;
        }
        let dx = x as f32 + 0.5 - pivot[0];
        let dy = y as f32 + 0.5 - pivot[1];
        radius = radius.max((dx * dx + dy * dy).sqrt());
    }
    (radius > 0.0).then_some(radius)
}

/// Силуэты окна «Ноты»: с катушками и без них.
pub(crate) struct NotaShapeMasks {
    /// Корпус вместе с катушками: обычное состояние, когда лента заправлена.
    pub(crate) with_reels: ShapeMask,
    /// Только корпус: без треков катушек и плёнки нет, и оконный регион не
    /// должен оставлять под них невидимые «уши» за кромкой корпуса.
    pub(crate) plain: ShapeMask,
}

/// Собирает силуэт окна «Ноты»: фон, прорезь счётчика и катушки.
///
/// Отверстия в фоне не заливаются все подряд. Прорезь счётчика — не дырка в
/// окне: под ней нарисованы кадр и ленты (они лежат ДО фона), поэтому её
/// закрывает прямоугольник кадра. Зазор между ручкой и корпусом — наоборот,
/// честная прозрачность: через неё видно рабочий стол, и в регионе её нужно
/// оставить дырой. Раньше `alpha_span_rows_filled` заливал оба отверстия, и
/// на системах без premultiplied alpha под ручкой был чёрный прямоугольник.
///
/// Катушки попадают только в силуэт с лентой: без треков их нет и в окне.
pub(crate) fn nota_shape_masks(image: &image::RgbaImage, sprite_dir: &Path) -> NotaShapeMasks {
    let design_height = WindowKind::Nota.design_size()[1];
    let mut plain = ShapeMask::from_image(image, ShapeLayout::Direct, design_height);
    plain.add_rect(NOTA_COUNTER_FRAME);
    let mut with_reels = plain.clone();
    add_nota_reels(&mut with_reels, sprite_dir);
    NotaShapeMasks { with_reels, plain }
}

/// Достраивает силуэт окна «Ноты» катушками.
///
/// Полотно фона шире корпуса: левая катушка свисает левее непрозрачной кромки
/// (x ≈ 143), правая — правее (x ≈ 2448). Регион, посчитанный по одному фону,
/// обрезал катушки по кромке корпуса — так окно выглядело на системах, где
/// поверхность не умеет premultiplied alpha (DX12/WARP/GL) и форму задаёт
/// `SetWindowRgn`. Катушка вращается вокруг оси, поэтому в силуэт добавляется
/// весь диск, который она заметает: радиус — самое дальнее непрозрачное ребро
/// спрайта.
pub(crate) fn add_nota_reels(mask: &mut ShapeMask, sprite_dir: &Path) {
    for (file, rect, pivot) in NOTA_REEL_SHAPE_SPRITES {
        let path = sprite_dir.join(file);
        let reel = match image::open(&path) {
            Ok(reel) => reel.to_rgba8(),
            Err(error) => {
                log::warn!("nota silhouette: open reel {}: {error}", path.display());
                continue;
            }
        };
        let local_pivot = [pivot[0] - rect[0], pivot[1] - rect[1]];
        if let Some(radius) = sprite_sweep_radius(&reel, local_pivot) {
            mask.add_swept_disc(pivot, radius + NOTA_REEL_SHAPE_MARGIN);
        }
    }
}
