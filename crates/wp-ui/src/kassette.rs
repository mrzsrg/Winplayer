//! Скины кассет: макет, поиск и состояние мини-режима.

use super::*;

// ── Кассеты (минималистичный режим) ────────────────────────────────────────

#[derive(Clone, Debug)]
pub(crate) struct KassetteTitle {
    pub(crate) texture: String,
    pub(crate) path: PathBuf,
    pub(crate) draw_rect: [f32; 4],
    pub(crate) text_rect: [f32; 4],
}

#[derive(Clone, Debug)]
pub(crate) struct KassetteSpec {
    pub(crate) name: String,
    pub(crate) canvas: [f32; 2],
    pub(crate) shell: String,
    pub(crate) shell_path: PathBuf,
    pub(crate) wheel_1: String,
    pub(crate) wheel_1_path: PathBuf,
    pub(crate) wheel_1_rect: [f32; 4],
    pub(crate) wheel_2: String,
    pub(crate) wheel_2_path: PathBuf,
    pub(crate) wheel_2_rect: [f32; 4],
    pub(crate) title: Option<KassetteTitle>,
}

pub(crate) struct KassetteState {
    pub(crate) specs: Vec<KassetteSpec>,
    pub(crate) current: usize,
    pub(crate) angle_1: f32,
    pub(crate) angle_2: f32,
    pub(crate) title: String,
    pub(crate) rng: u64,
}

impl KassetteState {
    pub(crate) fn new(specs: Vec<KassetteSpec>) -> Option<Self> {
        if specs.is_empty() {
            return None;
        }
        let mut rng = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos() as u64)
            .unwrap_or(0x9E37_79B9_7F4A_7C15)
            | 1;
        let current = (next_random(&mut rng) as usize) % specs.len();
        Some(Self {
            specs,
            current,
            angle_1: 0.0,
            angle_2: 0.0,
            title: String::new(),
            rng,
        })
    }

    pub(crate) fn current_spec(&self) -> Option<&KassetteSpec> {
        self.specs.get(self.current)
    }

    /// Выбирает другую кассету (визуализация меняется при смене трека).
    pub(crate) fn randomize(&mut self) -> bool {
        if self.specs.len() < 2 {
            return false;
        }
        let mut index = self.current;
        for _ in 0..8 {
            index = (next_random(&mut self.rng) as usize) % self.specs.len();
            if index != self.current {
                break;
            }
        }
        if index == self.current {
            index = (self.current + 1) % self.specs.len();
        }
        self.current = index;
        self.angle_1 = 0.0;
        self.angle_2 = 0.0;
        true
    }
}

pub(crate) fn next_random(seed: &mut u64) -> u64 {
    let mut value = *seed;
    value ^= value << 13;
    value ^= value >> 7;
    value ^= value << 17;
    *seed = value;
    value
}

#[derive(Default)]
pub(crate) struct KassetteLayout {
    pub(crate) canvas: Option<[f32; 2]>,
    pub(crate) wheel_1: Option<[f32; 4]>,
    pub(crate) wheel_2: Option<[f32; 4]>,
    pub(crate) title_sprite: Option<String>,
    pub(crate) title_rect: Option<[f32; 4]>,
    pub(crate) title_draw: Option<[f32; 4]>,
}

pub(crate) fn parse_numbers<const N: usize>(value: &str) -> Option<[f32; N]> {
    let parts: Vec<&str> = value.split(',').map(str::trim).collect();
    if parts.len() != N {
        return None;
    }
    let mut values = [0.0f32; N];
    for (slot, part) in values.iter_mut().zip(parts) {
        *slot = part.parse::<f32>().ok()?;
    }
    Some(values)
}

pub(crate) fn parse_canvas(value: &str) -> Option<[f32; 2]> {
    let (width, height) = value.split_once('x').or_else(|| value.split_once('X'))?;
    Some([width.trim().parse().ok()?, height.trim().parse().ok()?])
}

/// Читает layout.txt рядом со спрайтами кассеты (см. README в папке).
pub(crate) fn read_kassette_layout(path: &Path) -> KassetteLayout {
    let mut layout = KassetteLayout::default();
    let Ok(text) = std::fs::read_to_string(path) else {
        return layout;
    };
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.split('#').next().unwrap_or(value).trim();
        match key {
            "canvas" => layout.canvas = parse_canvas(value),
            "wheel_1" => layout.wheel_1 = parse_numbers::<4>(value),
            "wheel_2" => layout.wheel_2 = parse_numbers::<4>(value),
            "title_sprite" if !value.is_empty() => {
                layout.title_sprite = Some(value.to_owned());
            }
            "title_rect" => layout.title_rect = parse_numbers::<4>(value),
            "title_draw" => layout.title_draw = parse_numbers::<4>(value),
            _ => {}
        }
    }
    layout
}

pub(crate) fn png_paths(folder: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("png"))
        })
        .collect();
    paths.sort();
    paths
}

pub(crate) fn kassette_shell_path(folder: &Path, name: &str) -> Option<PathBuf> {
    let direct = folder.join(format!("{name}.png"));
    if direct.exists() {
        return Some(direct);
    }
    png_paths(folder).into_iter().find(|path| {
        let stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or_default();
        !stem.starts_with("wheel_") && !stem.starts_with("title_")
    })
}

pub(crate) fn kassette_title_path(folder: &Path, layout: &KassetteLayout) -> Option<PathBuf> {
    if let Some(name) = &layout.title_sprite {
        let path = folder.join(name);
        if path.exists() {
            return Some(path);
        }
    }
    png_paths(folder).into_iter().find(|path| {
        path.file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(|stem| stem.starts_with("title_"))
    })
}

/// Границы непрозрачных пикселей: `[x, y, w, h]` внутри полотна спрайта.
///
/// Используется и для этикетки кассеты (область текста), и для отрисовки
/// спрайтов «по альфа-каналу»: прозрачные поля PNG не должны участвовать
/// ни в масштабировании, ни в позиционировании.
pub(crate) fn alpha_bounding_box(image: &image::RgbaImage) -> Option<[f32; 4]> {
    let (width, height) = image.dimensions();
    let mut min_x = width;
    let mut min_y = height;
    let mut max_x = 0u32;
    let mut max_y = 0u32;
    let mut found = false;
    for (x, y, pixel) in image.enumerate_pixels() {
        if pixel[3] <= 8 {
            continue;
        }
        found = true;
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    found.then_some([
        min_x as f32,
        min_y as f32,
        (max_x + 1 - min_x) as f32,
        (max_y + 1 - min_y) as f32,
    ])
}

/// Геометрия спрайта, нарисованного «по альфа-каналу».
///
/// Возвращает прямоугольник для вершин и uv-окно внутрь текстуры. Видимая
/// часть PNG встаёт 1:1 (в design-единицах) со сдвигом на прозрачное поле:
/// `[draw_rect.x + content.x, draw_rect.y + content.y]`. Поэтому поля вокруг
/// рисунка (рамка слоя в PSD, «нажатая» копия кнопки, подрезанный экспорт)
/// не растягивают спрайт и не сдвигают его видимую часть — важно только,
/// куда поставлен сам `draw_rect` (левый верхний угол полотна слоя).
///
/// `None` — в спрайте нет непрозрачных пикселей, рисовать нечего.
pub(crate) fn content_quad(
    draw_rect: [f32; 4],
    size: [u32; 2],
    content: [f32; 4],
) -> Option<([f32; 4], [f32; 4])> {
    let canvas = [size[0].max(1) as f32, size[1].max(1) as f32];
    let [offset_x, offset_y, width, height] = content;
    if width <= 0.0 || height <= 0.0 {
        return None;
    }
    Some((
        [
            draw_rect[0] + offset_x,
            draw_rect[1] + offset_y,
            width,
            height,
        ],
        [
            offset_x / canvas[0],
            offset_y / canvas[1],
            (offset_x + width) / canvas[0],
            (offset_y + height) / canvas[1],
        ],
    ))
}

/// Сканирует папку кассет: каждая подпапка — отдельный скин.
///
/// Достаточно положить `kassette_N.png`, `wheel_1.png`, `wheel_2.png` и
/// (необязательно) `title_N.png`. Точные координаты берутся из `layout.txt`,
/// который генерирует `tools/build_kassette_layouts.py`; без него работает
/// пропорциональная раскладка.
pub(crate) fn discover_kassettes(dir: &Path) -> Result<Vec<KassetteSpec>> {
    let mut folders: Vec<PathBuf> = std::fs::read_dir(dir)
        .with_context(|| format!("read kassette directory {}", dir.display()))?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    folders.sort();
    let mut specs = Vec::new();
    for folder in folders {
        let name = folder
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("kassette")
            .to_owned();
        let Some(shell_path) = kassette_shell_path(&folder, &name) else {
            log::warn!("kassette {name}: shell png not found, skipped");
            continue;
        };
        let Ok((canvas_width, canvas_height)) = image::image_dimensions(&shell_path) else {
            log::warn!("kassette {name}: cannot read shell size, skipped");
            continue;
        };
        let wheel_1_path = folder.join("wheel_1.png");
        let wheel_2_path = folder.join("wheel_2.png");
        if !wheel_1_path.exists() || !wheel_2_path.exists() {
            log::warn!("kassette {name}: wheel_1/wheel_2 png missing, skipped");
            continue;
        }
        let layout = read_kassette_layout(&folder.join("layout.txt"));
        let canvas = layout
            .canvas
            .unwrap_or([canvas_width as f32, canvas_height as f32]);
        let default_size = canvas[0] * KASSETTE_WHEEL_SIZE;
        let default_y = canvas[1] * KASSETTE_WHEEL_CENTER_Y - default_size * 0.5;
        let wheel_1_rect = layout.wheel_1.unwrap_or([
            canvas[0] * KASSETTE_WHEEL_CENTER_X[0] - default_size * 0.5,
            default_y,
            default_size,
            default_size,
        ]);
        let wheel_2_rect = layout.wheel_2.unwrap_or([
            canvas[0] * KASSETTE_WHEEL_CENTER_X[1] - default_size * 0.5,
            default_y,
            default_size,
            default_size,
        ]);

        let index = specs.len();
        let texture = |suffix: &str| format!("kassette_{index}_{suffix}");
        let title = kassette_title_path(&folder, &layout).and_then(|path| {
            let image = match image::open(&path) {
                Ok(image) => image.to_rgba8(),
                Err(error) => {
                    log::warn!("kassette {name}: title {}: {error}", path.display());
                    return None;
                }
            };
            let (title_width, title_height) = image.dimensions();
            let full_canvas = (title_width as f32, title_height as f32) == (canvas[0], canvas[1]);
            let (draw_rect, text_rect) = match (layout.title_draw, layout.title_rect) {
                (Some(draw), Some(text)) => (draw, text),
                _ if full_canvas => {
                    let bbox =
                        alpha_bounding_box(&image).unwrap_or([0.0, 0.0, canvas[0], canvas[1]]);
                    ([0.0, 0.0, canvas[0], canvas[1]], bbox)
                }
                _ => {
                    let x = ((canvas[0] - title_width as f32) * 0.5).max(0.0);
                    let y = canvas[1] * 0.09;
                    let rect = [x, y, title_width as f32, title_height as f32];
                    (rect, rect)
                }
            };
            Some(KassetteTitle {
                texture: texture("title"),
                path,
                draw_rect,
                text_rect,
            })
        });

        specs.push(KassetteSpec {
            name: name.clone(),
            canvas,
            shell: texture("shell"),
            shell_path,
            wheel_1: texture("wheel_1"),
            wheel_1_path,
            wheel_1_rect,
            wheel_2: texture("wheel_2"),
            wheel_2_path,
            wheel_2_rect,
            title,
        });
        log::info!("kassette skin loaded: {name} ({}x{})", canvas[0], canvas[1]);
    }
    if specs.is_empty() {
        log::warn!("no kassette skins found in {}", dir.display());
    }
    Ok(specs)
}
