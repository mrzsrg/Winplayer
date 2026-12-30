//! Состояние дисплея, тикер, текстовые слои и утилиты.

use super::*;

pub(crate) fn ticker_col_x(column: usize) -> f32 {
    let cell = column / TICKER_CELL_COLS;
    let col = column % TICKER_CELL_COLS;
    TICKER_ORIGIN_X + cell as f32 * TICKER_CHAR_PITCH + col as f32 * TICKER_COL_PITCH
}

/// Координата Y строки точечной бегущей строки.
pub(crate) fn ticker_row_y(row: usize) -> f32 {
    TICKER_ORIGIN_Y + row as f32 * TICKER_ROW_PITCH
}

#[derive(Clone, Copy)]
pub(crate) struct Glyph {
    pub(crate) bits: [[bool; 5]; 7],
}

pub(crate) struct Ticker {
    pub(crate) text: Vec<char>,
    pub(crate) offset: usize,
    pub(crate) gap_cells: usize,
}

impl Ticker {
    pub(crate) fn new(text: &str, gap_cells: usize) -> Self {
        Self {
            text: text.chars().collect(),
            offset: 0,
            gap_cells,
        }
    }

    pub(crate) fn advance(&mut self) {
        let length = self.text.len() + self.gap_cells;
        if length > 0 {
            self.offset = (self.offset + 1) % length;
        }
    }

    pub(crate) fn set_text(&mut self, text: &str) {
        let chars: Vec<char> = text.chars().collect();
        if self.text != chars {
            self.text = chars;
            self.offset = 0;
        }
    }

    pub(crate) fn character_at(&self, index: usize) -> Option<char> {
        let length = self.text.len() + self.gap_cells;
        if length == 0 {
            return None;
        }
        self.text.get(index % length).copied()
    }

    pub(crate) fn vertices(&mut self, design: [f32; 2], size: PhysicalSize<u32>) -> Vec<[f32; 2]> {
        let mut vertices = Vec::with_capacity(MAX_TICKER_VERTICES);
        if size.width == 0 || size.height == 0 {
            return vertices;
        }
        'cells: for cell in 0..TICKER_CELLS {
            let Some(character) = self.character_at(self.offset + cell) else {
                continue;
            };
            let glyph = glyph_for(character);
            for (row, bits) in glyph.bits.iter().enumerate() {
                for (col, lit) in bits.iter().enumerate() {
                    if !lit {
                        continue;
                    }
                    if vertices.len() + 6 > MAX_TICKER_VERTICES {
                        break 'cells;
                    }
                    let x = ticker_col_x(cell * TICKER_CELL_COLS + col);
                    let y = ticker_row_y(row);
                    push_quad(&mut vertices, x, y, design);
                }
            }
        }
        vertices
    }
}
pub(crate) struct SpriteTexture {
    pub(crate) _texture: wgpu::Texture,
    pub(crate) bind_group: wgpu::BindGroup,
    /// Реальный размер текстуры в пикселях — нужно для сохранения пропорций
    /// спрайта при рендере (чтобы круглые кнопки не превращались в овалы).
    pub(crate) size: [u32; 2],
    /// Видимая (непрозрачная) часть спрайта внутри его полотна:
    /// `[x, y, w, h]` в пикселях текстуры.
    ///
    /// Прозрачные поля PNG — это рамка слоя из PSD, к рисунку они отношения не
    /// имеют. Поэтому рисуем не полотно, а именно эту область: спрайт попадает
    /// 1:1 в `draw_rect + [x, y]`, и любое поле вокруг него (нажатая кнопка,
    /// подрезанный слой) ничего не растягивает и не сдвигает.
    pub(crate) content: [f32; 4],
}

pub(crate) struct SpriteDraw {
    pub(crate) name: String,
    pub(crate) start: u32,
    pub(crate) count: u32,
}

/// Строка плейлиста или библиотеки для отрисовки.
#[derive(Clone, Debug, Default)]
pub struct PlaylistRow {
    pub title: String,
    pub duration_secs: f64,
    /// Правая колонка: для плейлиста — длительность, для библиотеки —
    /// количество треков в папке. Если `None`, выводится `duration_secs`.
    pub detail: Option<String>,
}

pub(crate) struct TextLayer {
    pub(crate) _texture: wgpu::Texture,
    pub(crate) bind_group: wgpu::BindGroup,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) pixels: Vec<u8>,
}

/// Геометрия, под которую сейчас растеризован текст окна со списком.
///
/// Пока ширина окна не меняется (перетаскивание нижней грани), строки списка
/// остаются на своих местах: их положение зависит только от масштаба по X.
/// Меняются лишь количество видимых строк и положение нижнего блока. Поэтому
/// при таком ресайзе не нужно заново рисовать весь список — достаточно стереть
/// старый нижний блок, дорисовать новые строки и подписи (см.
/// [`Renderer::relayout_list_text_live`]).
#[derive(Clone, Copy, Debug)]
pub(crate) struct ListTextLayout {
    /// Ширина окна, под которую растеризован слой.
    pub(crate) window_width: u32,
    /// Высота окна, под которую растеризован слой.
    pub(crate) window_height: u32,
    /// Верх нижнего блока в пикселях текстуры.
    pub(crate) footer_top: f32,
    /// Сколько строк списка было нарисовано.
    pub(crate) visible_rows: usize,
    /// Прокрутка, при которой рисовались строки.
    pub(crate) scroll: usize,
}

pub(crate) struct DisplayState {
    pub(crate) time_seconds: u32,
    pub(crate) bitrate_kbps: u16,
    pub(crate) sample_rate_khz: u16,
    pub(crate) sample_rate_hz: u32,
    pub(crate) channels: u16,
    pub(crate) format: String,
    pub(crate) spectrum: [f32; SPECTRUM_COLS],
    pub(crate) seek: f32,
    pub(crate) volume: f32,
    pub(crate) balance: f32,
    pub(crate) bass_db: f32,
    pub(crate) treble_db: f32,
    pub(crate) scroll: f32,
    pub(crate) vu_left: f32,
    pub(crate) vu_right: f32,
}

impl DisplayState {
    pub(crate) fn new() -> Self {
        Self {
            time_seconds: 0,
            bitrate_kbps: 0,
            sample_rate_khz: 0,
            sample_rate_hz: 44100,
            channels: 0,
            format: String::new(),
            spectrum: [0.0; SPECTRUM_COLS],
            seek: 0.0,
            volume: 0.7,
            balance: 0.5,
            bass_db: 0.0,
            treble_db: 0.0,
            scroll: 0.0,
            vu_left: 0.0,
            vu_right: 0.0,
        }
    }

    pub(crate) fn time_digits(&self) -> [u8; 5] {
        let hours = (self.time_seconds / 3600).min(9);
        let minutes = (self.time_seconds / 60) % 60;
        let seconds = self.time_seconds % 60;
        [
            hours as u8,
            (minutes / 10) as u8,
            (minutes % 10) as u8,
            (seconds / 10) as u8,
            (seconds % 10) as u8,
        ]
    }

    /// Уровень громкости для индикатора «VOL LVL»: 0..10.
    ///
    /// Один шаг регулятора (0.1) — ровно одна цифра индикатора, поэтому
    /// минимум показывает «0», а максимум — «10».
    pub(crate) fn volume_level(&self) -> u8 {
        let level = (self.volume.clamp(0.0, 1.0) * 10.0).round() as i32;
        level.clamp(0, 10) as u8
    }
}

/// Индекс риски шкалы баланса для значения 0..1.
///
/// Шкала состоит из девяти рисок: 0 — крайняя левая, 4 — центр, 8 — правая.
/// Баланс всегда притягивается к ближайшей риске, поэтому спрайт бегунка
/// никогда не встаёт между прямоугольниками фона.
pub(crate) fn balance_level_index(balance: f32) -> usize {
    let balance = balance.clamp(0.0, 1.0);
    let index = (balance * 8.0).round() as usize;
    index.min(BALANCE_LEVEL_X.len() - 1)
}

/// Новая громкость после шага `delta`, притянутая к сетке из 10 ступеней.
///
/// Округление перед прибавлением шага убирает накопление погрешности float:
/// одиночное нажатие всегда даёт ровно один разряд индикатора «VOL LVL».
pub(crate) fn stepped_volume(volume: f32, delta: f32) -> f32 {
    let level = ((volume * 10.0).round() + delta * 10.0).clamp(0.0, 10.0);
    level / 10.0
}

/// Новый баланс после шага `delta`, притянутый к сетке из 9 рисок.
pub(crate) fn stepped_balance(balance: f32, delta: f32) -> f32 {
    let step = ((balance * 8.0).round() + delta * 8.0).clamp(0.0, 8.0);
    step / 8.0
}

pub(crate) fn button_specs(kind: WindowKind) -> &'static [ButtonSpec] {
    match kind {
        WindowKind::Main => &MAIN_BUTTONS,
        WindowKind::Playlist => &PLAYLIST_BUTTONS,
        WindowKind::Library => &LIBRARY_BUTTONS,
        WindowKind::Kassette => &[],
        WindowKind::Vinyl | WindowKind::VinylDj => &VINYL_BUTTONS,
        WindowKind::Nota => &NOTA_BUTTONS,
    }
}

pub(crate) fn point_in_rect(rect: [f32; 4], point: [f32; 2]) -> bool {
    point[0] >= rect[0]
        && point[0] <= rect[0] + rect[2]
        && point[1] >= rect[1]
        && point[1] <= rect[1] + rect[3]
}

pub(crate) fn three_digits(value: u16) -> [u8; 3] {
    let value = value.min(999);
    [
        (value / 100) as u8,
        ((value / 10) % 10) as u8,
        (value % 10) as u8,
    ]
}

/// Четыре цифры значения 0..9999, старшая — первой. Нужна для индикатора
/// «KBPS»: на четырёх разрядах помещается и 320 кбит/с, и 1411 кбит/с.
pub(crate) fn four_digits(value: u16) -> [u8; 4] {
    let value = value.min(9999);
    [
        (value / 1000) as u8,
        ((value / 100) % 10) as u8,
        ((value / 10) % 10) as u8,
        (value % 10) as u8,
    ]
}
