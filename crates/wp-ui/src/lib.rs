use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use fontdue::{Font, FontSettings};
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::window::Window;
use wp_core::{DESIGN_SCALE, PL_VISIBLE_ROWS, WindowKind};

/// Общий GPU-контекст: один Instance, один Adapter, один Device и одна Queue
/// на все окна приложения. Создаётся один раз при старте, чтобы не дублировать
/// дорогую инициализацию WGPU (поиск адаптера, создание устройства,
/// компиляцию шейдеров) для каждого окна.
#[derive(Clone)]
pub struct GpuContext {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
}

const SHADER: &str = r#"
struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> VertexOutput {
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    var uvs = array<vec2<f32>, 3>(
        vec2<f32>(0.0, 1.0),
        vec2<f32>(2.0, 1.0),
        vec2<f32>(0.0, -1.0),
    );
    var output: VertexOutput;
    output.position = vec4<f32>(positions[index], 0.0, 1.0);
    output.uv = uvs[index];
    return output;
}

@group(0) @binding(0)
var background: texture_2d<f32>;

@group(0) @binding(1)
var background_sampler: sampler;

@fragment
fn fs_main(input: VertexOutput) -> @location(0) vec4<f32> {
    // Straight alpha (цвет в прозрачных пикселях может быть ненулевым,
    // например белый) некорректно compositing'ится на прозрачной поверхности.
    // Переводим в premultiplied alpha: в углах с A=0 цвет становится (0,0,0,0).
    // WGSL не позволяет присваивать swizzle (color.rgb), поэтому собираем vec4 вручную.
    var color = textureSample(background, background_sampler, input.uv);
    color = vec4<f32>(color.r * color.a, color.g * color.a, color.b * color.a, color.a);
    return color;
}
"#;

const TICKER_SHADER: &str = r#"
struct VertexOutput {
    @builtin(position) position: vec4<f32>,
};

@vertex
fn vs_dot(@location(0) position: vec2<f32>) -> VertexOutput {
    var output: VertexOutput;
    output.position = vec4<f32>(position, 0.0, 1.0);
    return output;
}

@fragment
fn fs_dot() -> @location(0) vec4<f32> {
    return vec4<f32>(0.9473065, 0.2704978, 0.0009106, 1.0);
}
"#;

const SPRITE_SHADER: &str = r#"
struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_sprite(@location(0) position: vec2<f32>, @location(1) uv: vec2<f32>) -> VertexOutput {
    var output: VertexOutput;
    output.position = vec4<f32>(position, 0.0, 1.0);
    output.uv = uv;
    return output;
}

@group(0) @binding(0)
var sprite_texture: texture_2d<f32>;

@group(0) @binding(1)
var sprite_sampler: sampler;

@fragment
fn fs_sprite(input: VertexOutput) -> @location(0) vec4<f32> {
    return textureSample(sprite_texture, sprite_sampler, input.uv);
}
"#;

/// Геометрия двух VU-приборов в новом главном окне.
const VU_LEFT: VuSpec = VuSpec {
    dial: [129.0, 166.0, 648.0, 522.0],
    needle: [208.0, 377.0, 264.0, 296.0],
    mechanism: [195.0, 543.0, 504.0, 150.0],
    // Центр кольца стрелки в её спрайте — точка вращения.
    pivot: [452.0, 653.0],
    dial_name: "vu_dial_left_channel",
    needle_name: "vu_needle_left_channel",
    mechanism_name: "vu_mechanism_left_channel",
};
const VU_RIGHT: VuSpec = VuSpec {
    dial: [893.0, 166.0, 648.0, 522.0],
    needle: [963.0, 376.0, 264.0, 296.0],
    mechanism: [953.0, 543.0, 504.0, 150.0],
    pivot: [1207.0, 652.0],
    dial_name: "vu_dial_right_channel",
    needle_name: "vu_needle_right_channel",
    mechanism_name: "vu_mechanism_right_channel",
};
/// Полный ход стрелки VU (от левого упора до правого).
const VU_SWEEP_RADIANS: f32 = 82.0 * std::f32::consts::PI / 180.0;
const PLAY_INDICATOR_RECT: [f32; 4] = [2219.0, 390.0, 52.0, 61.0];
const PAUSE_INDICATOR_RECT: [f32; 4] = [2295.0, 388.0, 65.0, 62.0];
/// Индикаторы каналов на ЖК-дисплее: координаты и размеры совпадают с bbox
/// слоёв `main_mono`/`main_stereo` в PSD (2441,390 / 2440,417), поэтому
/// спрайты ложатся ровно на погашенные надписи фона.
const MONO_INDICATOR_RECT: [f32; 4] = [2441.0, 390.0, 97.0, 23.0];
const STEREO_INDICATOR_RECT: [f32; 4] = [2440.0, 417.0, 112.0, 28.0];
/// Панель формата в главном окне (bbox слоя `audio_format_title` в PSD).
const FORMAT_PANEL_RECT: [f32; 4] = [2388.0, 462.0, 224.0, 91.0];
const TICKER_CELLS: usize = 26;
const TICKER_CELL_COLS: usize = 5;
const TICKER_ORIGIN_X: f32 = 1671.0;
const TICKER_CHAR_PITCH: f32 = 47.0;
const TICKER_COL_PITCH: f32 = 8.0;
const TICKER_ORIGIN_Y: f32 = 188.0;
const TICKER_ROW_PITCH: f32 = 9.0;
const TICKER_DOT_W: f32 = 5.0;
const TICKER_DOT_H: f32 = 7.0;
const MAX_TICKER_VERTICES: usize = TICKER_CELLS * TICKER_CELL_COLS * 7 * 6;
const MAX_SPRITE_VERTICES: usize = 640 * 6;

/// Строка плейлиста.
const PL_ROW_RECT: [f32; 4] = [109.0, 333.0, 2291.0, 155.0];
/// Высота одной строки плейлиста (высота области для одной строки).
const PL_TITLE_LEFT: f32 = 170.0;
const PL_TITLE_RIGHT: f32 = 2210.0;
const PL_TIME_RIGHT: f32 = 2360.0;
const PL_TIME_PANEL: [f32; 4] = [1423.0, 2600.0, 736.0, 120.0];
const PL_ROW_FONT: f32 = 62.0;
const PL_TIME_FONT: f32 = 58.0;
const PL_TOTAL_FONT: f32 = 64.0;
/// Базовая высота макета плейлиста (design-единицы, высота playlist.psd).
const PL_BASE_HEIGHT: f32 = 2981.0;
/// Граница неподвижной шапки: ниже неё фон можно растягивать по вертикали.
const PL_BACKGROUND_TOP: f32 = 500.0;
/// Нижняя граница списка треков: ниже начинается неподвижный блок кнопок.
const PL_LIST_BOTTOM: f32 = 2538.0;
const FORMAT_FONT: f32 = 56.0;
/// Цвет текста из скина.
const TEXT_COLOR: [u8; 4] = [250, 137, 3, 255];
const TEXT_COLOR_SELECTED: [u8; 4] = [255, 226, 170, 255];

const TIME_CELLS: [[f32; 4]; 5] = [
    [2158.0, 287.0, 40.0, 70.0],
    [2236.0, 287.0, 40.0, 70.0],
    [2284.0, 287.0, 40.0, 70.0],
    [2357.0, 286.0, 40.0, 71.0],
    [2406.0, 286.0, 40.0, 69.0],
];
const BITRATE_CELLS: [[f32; 4]; 3] = [
    [1872.0, 289.0, 40.0, 69.0],
    [1916.0, 289.0, 40.0, 69.0],
    [1960.0, 289.0, 40.0, 70.0],
];
const SAMPLE_RATE_CELLS: [[f32; 4]; 2] = [[2639.0, 287.0, 40.0, 70.0], [2683.0, 287.0, 40.0, 70.0]];
/// Ячейки индикатора «VOL LVL» на ЖК-дисплее: десятки и единицы уровня 0..10.
/// Координаты взяты из PSD (слои `vol_digit_1`/`vol_digit_0`), поэтому цифры
/// попадают точно в погашенные сегменты, нарисованные на фоне.
const VOL_LEVEL_CELLS: [[f32; 4]; 2] = [[1680.0, 286.0, 40.0, 70.0], [1724.0, 287.0, 40.0, 70.0]];
/// X-координаты девяти тёмно-бордовых прямоугольников шкалы баланса на
/// ЖК-дисплее. Спрайт `balance_lvl` (36x9, bbox в PSD — 1892,481) по размеру
/// совпадает с прямоугольником, поэтому он рисуется ровно поверх каждого из
/// них: центр шкалы — пятый прямоугольник, по 4 шага в каждую сторону.
const BALANCE_LEVEL_X: [f32; 9] = [
    1720.0, 1763.0, 1806.0, 1849.0, 1892.0, 1935.0, 1979.0, 2022.0, 2065.0,
];
/// Верхняя граница шкалы баланса в design-единицах (bbox слоя `balance_lvl`).
const BALANCE_LEVEL_Y: f32 = 481.0;
const BALANCE_LEVEL_SIZE: [f32; 2] = [36.0, 9.0];
/// Размер «лампочки» подсветки активной кнопки (спрайт `backlighting_on`).
const BACKLIGHT_SIZE: f32 = 30.0;
const SPECTRUM_COLS: usize = 16;
const SPECTRUM_ROWS: usize = 7;
const SPECTRUM_ORIGIN: [f32; 2] = [1677.0, 577.0];
const SPECTRUM_CELL: [f32; 2] = [57.0, 16.0];
const SPECTRUM_PITCH: [f32; 2] = [76.0, 25.0];
const SPECTRUM_FFT_SIZE: usize = 2048;
const SPECTRUM_DB_MIN: f32 = -60.0;
const SPECTRUM_DB_MAX: f32 = 0.0;

const SPECTRUM_DECAY_FACTOR: f32 = 0.85;
/// Позиция покоя VU-стрелки: между отметками -20 и 0 на шкале.
/// Без сигнала стрелка стоит в левой части шкалы (вблизи -20).
const VU_REST: f32 = 0.0;
/// IIR smoothing attack (при возрастании сигнала): быстрое следование вверх,
/// чтобы стрелка чётко реагировала на удары и пики громкости.
const VU_ATTACK: f32 = 0.3;
/// IIR smoothing release (при убывании сигнала): быстрый спад стрелки влево
/// при затихающем сигнале, реалистичный для обычного VU-прибора.
const VU_RELEASE: f32 = 0.05;

/// Сглаживание положения стрелки VU по IIR-фильтру.
fn smooth_vu(previous: f32, raw: f32) -> f32 {
    let raw = raw.clamp(0.0, 1.0);
    if raw >= previous {
        // Атака: быстро следует за ростом сигнала (реагирует на удары).
        previous * (1.0 - VU_ATTACK) + raw * VU_ATTACK
    } else {
        // Релиз: быстрое падение влево к позиции покоя.
        previous * VU_RELEASE + raw * (1.0 - VU_RELEASE)
    }
}

#[derive(Clone, Copy)]
struct VuSpec {
    dial: [f32; 4],
    needle: [f32; 4],
    mechanism: [f32; 4],
    pivot: [f32; 2],
    dial_name: &'static str,
    needle_name: &'static str,
    mechanism_name: &'static str,
}

/// Базовая дорожка скролла из PSD: X, верх, ширина, высота.
/// Для плейлиста фактическая высота считается от текущей высоты макета
/// (дорожка тянется вместе с областью треков), см. `scroll_track_rect`.
const PL_SCROLL_TRACK: [f32; 4] = [2536.0, 281.0, 19.0, 682.0];
/// Ширина бегунка: чуть шире дорожки, иначе тонкую полоску не видно.
const PL_SCROLL_THUMB_WIDTH: f32 = 26.0;
/// Минимальная высота бегунка, чтобы при очень длинном списке он
/// не превращался в точку.
const PL_SCROLL_THUMB_MIN_HEIGHT: f32 = 72.0;
/// Высота скруглённых кромок бегунка (радиус капсулы = половина ширины):
/// кромки рисуются без растяжения, иначе капсула «плывёт» при длинном списке.
const PL_SCROLL_THUMB_CAP: f32 = PL_SCROLL_THUMB_WIDTH * 0.5;
/// Отступ нижнего конца дорожки от неподвижного нижнего блока.
const PL_SCROLL_TRACK_GAP: f32 = 20.0;
/// Зона захвата бегунка шире самой дорожки (по краям), чтобы в него
/// было легко попасть мышью. В design-единицах (4 px на 1 px окна).
const PL_SCROLL_HIT_PADDING: f32 = 40.0;
/// Пределы высоты макета плейлиста при растягивании окна нижней гранью:
/// ниже минимума не помещаются шапка, строка трека и блок кнопок.
const PL_MIN_HEIGHT: f32 = 1100.0;
const PL_MAX_HEIGHT: f32 = 12000.0;
const RESIZE_CORNER_SIZE: f32 = 112.0;

/// Цвет названия трека на этикетке кассеты.
const KASSETTE_TITLE_COLOR: [u8; 4] = [22, 48, 196, 255];
/// Скорость вращения катушек (радиан в секунду). Приёмная крутится быстрее.
const KASSETTE_LEFT_WHEEL_SPEED: f32 = 1.35;
const KASSETTE_RIGHT_WHEEL_SPEED: f32 = 2.15;
const TAU: f32 = std::f32::consts::TAU;
/// Доля ширины/высоты кассеты для пропорциональной раскладки (fallback,
/// когда рядом со спрайтами нет layout.txt).
const KASSETTE_WHEEL_CENTER_X: [f32; 2] = [0.2935, 0.6975];
const KASSETTE_WHEEL_CENTER_Y: f32 = 0.4575;
const KASSETTE_WHEEL_SIZE: f32 = 0.2114;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonAction {
    Close,
    Play,
    Pause,
    TogglePlayPause,
    Stop,
    StopEject,
    Previous,
    Next,
    Eject,
    TogglePlaylist,
    ToggleKassette,
    ToggleShuffle,
    VolumeUp,
    VolumeDown,
    BalanceLeft,
    BalanceRight,
    BassUp,
    BassDown,
    TrebleUp,
    TrebleDown,
    PlAdd,
    PlRemove,
    PlSelect,
    PlMisc,
    PlListOptions,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaybackState {
    Playing,
    Paused,
    Stopped,
}

#[derive(Clone, Copy)]
struct ButtonSpec {
    rect: [f32; 4],
    normal: &'static str,
    hover: &'static str,
    pressed: &'static str,
    action: ButtonAction,
}

const MAIN_BUTTONS: [ButtonSpec; 16] = [
    // Верхняя панель: кассетный режим, плейлист, случайный порядок и закрытие.
    ButtonSpec {
        rect: [103.0, 1034.0, 50.0, 50.0],
        normal: "kassette_button",
        hover: "kassette_button",
        pressed: "kassette_button_pressed",
        action: ButtonAction::ToggleKassette,
    },
    ButtonSpec {
        rect: [103.0, 909.0, 50.0, 50.0],
        normal: "playlist_button",
        hover: "playlist_button",
        pressed: "playlist_button_pressed",
        action: ButtonAction::TogglePlaylist,
    },
    ButtonSpec {
        rect: [229.0, 1034.0, 50.0, 50.0],
        normal: "random_button",
        hover: "random_button",
        pressed: "random_button_pressed",
        action: ButtonAction::ToggleShuffle,
    },
    ButtonSpec {
        rect: [2916.0, 38.0, 41.0, 40.0],
        normal: "main_btn_close",
        hover: "main_btn_close",
        pressed: "main_btn_close_pressed",
        action: ButtonAction::Close,
    },
    // Транспорт: четыре круглые кнопки 131×131 по нижнему краю.
    ButtonSpec {
        rect: [2038.0, 910.0, 131.0, 131.0],
        normal: "main_btn_prev",
        hover: "main_btn_prev",
        pressed: "main_btn_prev_pressed",
        action: ButtonAction::Previous,
    },
    ButtonSpec {
        rect: [2272.0, 910.0, 131.0, 131.0],
        normal: "main_btn_play_pause",
        hover: "main_btn_play_pause",
        pressed: "main_btn_play_pause_pressed",
        action: ButtonAction::TogglePlayPause,
    },
    ButtonSpec {
        rect: [2506.0, 910.0, 131.0, 131.0],
        normal: "main_btn_next",
        hover: "main_btn_next",
        pressed: "main_btn_next_pressed",
        action: ButtonAction::Next,
    },
    ButtonSpec {
        rect: [2740.0, 910.0, 131.0, 131.0],
        normal: "main_btn_stop_eject",
        hover: "main_btn_stop_eject",
        pressed: "main_btn_stop_eject_pressed",
        action: ButtonAction::StopEject,
    },
    // Баланс.
    ButtonSpec {
        rect: [462.0, 929.0, 90.0, 90.0],
        normal: "main_btn_balance_left",
        hover: "main_btn_balance_left",
        pressed: "main_btn_balance_left_pressed",
        action: ButtonAction::BalanceLeft,
    },
    ButtonSpec {
        rect: [652.0, 930.0, 90.0, 90.0],
        normal: "main_btn_balance_right",
        hover: "main_btn_balance_right",
        pressed: "main_btn_balance_right_pressed",
        action: ButtonAction::BalanceRight,
    },
    // Громкость.
    ButtonSpec {
        rect: [918.0, 933.0, 89.0, 90.0],
        normal: "main_btn_volume_down",
        hover: "main_btn_volume_down",
        pressed: "main_btn_volume_down_pressed",
        action: ButtonAction::VolumeDown,
    },
    ButtonSpec {
        rect: [1108.0, 933.0, 90.0, 91.0],
        normal: "main_btn_volume_up",
        hover: "main_btn_volume_up",
        pressed: "main_btn_volume_up_pressed",
        action: ButtonAction::VolumeUp,
    },
    // Тембр: бас.
    ButtonSpec {
        rect: [1459.0, 847.0, 79.0, 80.0],
        normal: "main_btn_bass_up",
        hover: "main_btn_bass_up",
        pressed: "main_btn_bass_up_pressed",
        action: ButtonAction::BassUp,
    },
    ButtonSpec {
        rect: [1459.0, 1023.0, 78.0, 79.0],
        normal: "main_btn_bass_down",
        hover: "main_btn_bass_down",
        pressed: "main_btn_bass_down_pressed",
        action: ButtonAction::BassDown,
    },
    // Тембр: высокие.
    ButtonSpec {
        rect: [1713.0, 847.0, 79.0, 80.0],
        normal: "main_btn_treble_up",
        hover: "main_btn_treble_up",
        pressed: "main_btn_treble_up_pressed",
        action: ButtonAction::TrebleUp,
    },
    ButtonSpec {
        rect: [1713.0, 1023.0, 79.0, 80.0],
        normal: "main_btn_treble_down",
        hover: "main_btn_treble_down",
        pressed: "main_btn_treble_down_pressed",
        action: ButtonAction::TrebleDown,
    },
];

const PLAYLIST_BUTTONS: [ButtonSpec; 10] = [
    ButtonSpec {
        rect: [191.0, 2613.0, 131.0, 131.0],
        normal: "pl_btn_add",
        hover: "pl_btn_add",
        pressed: "pl_btn_add_pressed",
        action: ButtonAction::PlAdd,
    },
    ButtonSpec {
        rect: [500.0, 2613.0, 131.0, 131.0],
        normal: "pl_btn_rem",
        hover: "pl_btn_rem",
        pressed: "pl_btn_rem_pressed",
        action: ButtonAction::PlRemove,
    },
    ButtonSpec {
        rect: [807.0, 2616.0, 131.0, 131.0],
        normal: "pl_btn_sel",
        hover: "pl_btn_sel",
        pressed: "pl_btn_sel_pressed",
        action: ButtonAction::PlSelect,
    },
    ButtonSpec {
        rect: [1116.0, 2614.0, 131.0, 131.0],
        normal: "pl_btn_misc",
        hover: "pl_btn_misc",
        pressed: "pl_btn_misc_pressed",
        action: ButtonAction::PlMisc,
    },
    ButtonSpec {
        rect: [2512.0, 37.0, 41.0, 40.0],
        normal: "pl_btn_close",
        hover: "pl_btn_close",
        pressed: "pl_btn_close_pressed",
        action: ButtonAction::Close,
    },
    ButtonSpec {
        rect: [1435.0, 2751.0, 90.0, 90.0],
        normal: "pl_btn_mini_prev",
        hover: "pl_btn_mini_prev",
        pressed: "pl_btn_mini_prev_pressed",
        action: ButtonAction::Previous,
    },
    ButtonSpec {
        rect: [1644.0, 2751.0, 90.0, 90.0],
        normal: "pl_btn_mini_play_pause",
        hover: "pl_btn_mini_play_pause",
        pressed: "pl_btn_mini_play_pause_pressed",
        action: ButtonAction::TogglePlayPause,
    },
    ButtonSpec {
        rect: [1852.0, 2751.0, 90.0, 90.0],
        normal: "pl_btn_mini_next",
        hover: "pl_btn_mini_next",
        pressed: "pl_btn_mini_next_pressed",
        action: ButtonAction::Next,
    },
    ButtonSpec {
        rect: [2060.0, 2751.0, 90.0, 90.0],
        normal: "pl_btn_mini_stop",
        hover: "pl_btn_mini_stop",
        pressed: "pl_btn_mini_stop_pressed",
        action: ButtonAction::Stop,
    },
    ButtonSpec {
        rect: [2294.0, 2614.0, 131.0, 131.0],
        normal: "pl_btn_listopts",
        hover: "pl_btn_listopts",
        pressed: "pl_btn_listopts_pressed",
        action: ButtonAction::PlListOptions,
    },
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum DragTarget {
    PlaylistScroll,
    PlaylistRow { from: usize },
}
/// Координата X колонки точечной бегущей строки.
fn ticker_col_x(column: usize) -> f32 {
    let cell = column / TICKER_CELL_COLS;
    let col = column % TICKER_CELL_COLS;
    TICKER_ORIGIN_X + cell as f32 * TICKER_CHAR_PITCH + col as f32 * TICKER_COL_PITCH
}

/// Координата Y строки точечной бегущей строки.
fn ticker_row_y(row: usize) -> f32 {
    TICKER_ORIGIN_Y + row as f32 * TICKER_ROW_PITCH
}

#[derive(Clone, Copy)]
struct Glyph {
    bits: [[bool; 5]; 7],
}

struct Ticker {
    text: Vec<char>,
    offset: usize,
    gap_cells: usize,
}

impl Ticker {
    fn new(text: &str, gap_cells: usize) -> Self {
        Self {
            text: text.chars().collect(),
            offset: 0,
            gap_cells,
        }
    }

    fn advance(&mut self) {
        let length = self.text.len() + self.gap_cells;
        if length > 0 {
            self.offset = (self.offset + 1) % length;
        }
    }

    fn set_text(&mut self, text: &str) {
        let chars: Vec<char> = text.chars().collect();
        if self.text != chars {
            self.text = chars;
            self.offset = 0;
        }
    }

    fn character_at(&self, index: usize) -> Option<char> {
        let length = self.text.len() + self.gap_cells;
        if length == 0 {
            return None;
        }
        self.text.get(index % length).copied()
    }

    fn vertices(&mut self, design: [f32; 2], size: PhysicalSize<u32>) -> Vec<[f32; 2]> {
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
struct SpriteTexture {
    _texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
    /// Реальный размер текстуры в пикселях — нужно для сохранения пропорций
    /// спрайта при рендере (чтобы круглые кнопки не превращались в овалы).
    size: [u32; 2],
}

struct SpriteDraw {
    name: String,
    start: u32,
    count: u32,
}

/// Строка плейлиста для отрисовки.
#[derive(Clone, Debug, Default)]
pub struct PlaylistRow {
    pub title: String,
    pub duration_secs: f64,
}

struct TextLayer {
    _texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

struct DisplayState {
    time_seconds: u32,
    bitrate_kbps: u16,
    sample_rate_khz: u16,
    sample_rate_hz: u32,
    channels: u16,
    format: String,
    spectrum: [f32; SPECTRUM_COLS],
    seek: f32,
    volume: f32,
    balance: f32,
    bass_db: f32,
    treble_db: f32,
    scroll: f32,
    vu_left: f32,
    vu_right: f32,
}

impl DisplayState {
    fn new() -> Self {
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

    fn time_digits(&self) -> [u8; 5] {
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
    fn volume_level(&self) -> u8 {
        let level = (self.volume.clamp(0.0, 1.0) * 10.0).round() as i32;
        level.clamp(0, 10) as u8
    }
}

/// Индекс риски шкалы баланса для значения 0..1.
///
/// Шкала состоит из девяти рисок: 0 — крайняя левая, 4 — центр, 8 — правая.
/// Баланс всегда притягивается к ближайшей риске, поэтому спрайт бегунка
/// никогда не встаёт между прямоугольниками фона.
fn balance_level_index(balance: f32) -> usize {
    let balance = balance.clamp(0.0, 1.0);
    let index = (balance * 8.0).round() as usize;
    index.min(BALANCE_LEVEL_X.len() - 1)
}

/// Новая громкость после шага `delta`, притянутая к сетке из 10 ступеней.
///
/// Округление перед прибавлением шага убирает накопление погрешности float:
/// одиночное нажатие всегда даёт ровно один разряд индикатора «VOL LVL».
fn stepped_volume(volume: f32, delta: f32) -> f32 {
    let level = ((volume * 10.0).round() + delta * 10.0).clamp(0.0, 10.0);
    level / 10.0
}

/// Новый баланс после шага `delta`, притянутый к сетке из 9 рисок.
fn stepped_balance(balance: f32, delta: f32) -> f32 {
    let step = ((balance * 8.0).round() + delta * 8.0).clamp(0.0, 8.0);
    step / 8.0
}

fn button_specs(kind: WindowKind) -> &'static [ButtonSpec] {
    match kind {
        WindowKind::Main => &MAIN_BUTTONS,
        WindowKind::Playlist => &PLAYLIST_BUTTONS,
        WindowKind::Kassette => &[],
    }
}

fn point_in_rect(rect: [f32; 4], point: [f32; 2]) -> bool {
    point[0] >= rect[0]
        && point[0] <= rect[0] + rect[2]
        && point[1] >= rect[1]
        && point[1] <= rect[1] + rect[3]
}

fn three_digits(value: u16) -> [u8; 3] {
    let value = value.min(999);
    [
        (value / 100) as u8,
        ((value / 10) % 10) as u8,
        (value % 10) as u8,
    ]
}

fn two_digits(value: u16) -> [u8; 2] {
    let value = value.min(99);
    [(value / 10) as u8, (value % 10) as u8]
}

#[derive(Clone, Copy)]
enum TextAlign {
    Left,
    Center,
    Right,
}

/// Ширина строки в пикселях при заданном размере шрифта.
fn measure_text(font: &Font, text: &str, font_px: f32) -> f32 {
    let font_px = font_px.max(1.0);
    text.chars()
        .map(|character| font.metrics(character, font_px).advance_width)
        .sum()
}

fn format_duration(secs: f64) -> String {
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

/// Рисует строку TTF в RGBA-буфер (цвет + альфа покрытия).
#[allow(clippy::too_many_arguments)]
fn draw_text_block(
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

/// Radix-2 БПФ на месте (forward).
fn fft_in_place(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    debug_assert_eq!(n, im.len());
    debug_assert!(n.is_power_of_two());
    if n <= 1 {
        return;
    }

    // Перестановка битов.
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }

    let mut len = 2usize;
    while len <= n {
        let angle = -2.0 * std::f32::consts::PI / len as f32;
        let (sin, cos) = angle.sin_cos();
        let half = len / 2;
        let mut start = 0usize;
        while start < n {
            let mut wr = 1.0f32;
            let mut wi = 0.0f32;
            for offset in 0..half {
                let a = start + offset;
                let b = a + half;
                let tr = wr * re[b] - wi * im[b];
                let ti = wr * im[b] + wi * re[b];
                re[b] = re[a] - tr;
                im[b] = im[a] - ti;
                re[a] += tr;
                im[a] += ti;
                let next_wr = wr * cos - wi * sin;
                wi = wr * sin + wi * cos;
                wr = next_wr;
            }
            start += len;
        }
        len <<= 1;
    }
}

/// Преобразует буфер сэмплов в 10 логарифмических полос спектра (0..1).
fn spectrum_bands(
    samples: &[f32],
    sample_rate: u32,
    previous: &[f32; SPECTRUM_COLS],
) -> [f32; SPECTRUM_COLS] {
    let n = SPECTRUM_FFT_SIZE;
    let mut re = vec![0.0f32; n];
    let mut im = vec![0.0f32; n];
    let take = samples.len().min(n);
    if take == 0 {
        return [0.0; SPECTRUM_COLS];
    }
    let start = samples.len() - take;
    for (index, sample) in samples[start..].iter().enumerate() {
        // Окно Ханна.
        let window = 0.5
            - 0.5 * (2.0 * std::f32::consts::PI * index as f32 / (take.max(2) - 1) as f32).cos();
        re[index] = sample * window;
    }
    fft_in_place(&mut re, &mut im);

    let rate = sample_rate.max(8000) as f32;
    let nyquist = rate * 0.5;
    let f_min = 40.0f32;
    let f_max = 16000.0f32.min(nyquist);
    let mut bands = [0.0f32; SPECTRUM_COLS];
    for (column, band) in bands.iter_mut().enumerate() {
        let lo = f_min * (f_max / f_min).powf(column as f32 / SPECTRUM_COLS as f32);
        let hi = f_min * (f_max / f_min).powf((column + 1) as f32 / SPECTRUM_COLS as f32);
        let bin_lo = ((lo / rate * n as f32).floor() as usize).max(1);
        let bin_hi = ((hi / rate * n as f32).ceil() as usize).min(n / 2);
        if bin_hi <= bin_lo {
            continue;
        }
        let mut peak = 0.0f32;
        for bin in bin_lo..=bin_hi {
            let magnitude = (re[bin] * re[bin] + im[bin] * im[bin]).sqrt() / (n as f32 * 0.5);
            peak = peak.max(magnitude);
        }
        let db = 20.0 * (peak.max(1e-9)).log10();
        let normalized =
            ((db - SPECTRUM_DB_MIN) / (SPECTRUM_DB_MAX - SPECTRUM_DB_MIN)).clamp(0.0, 1.0);
        let target = normalized * SPECTRUM_ROWS as f32;
        // Мгновенная атака, плавный спад (multiplicative decay factor как в референсном плеере).
        *band = if target >= previous[column] {
            target
        } else {
            (previous[column] * SPECTRUM_DECAY_FACTOR).max(target)
        };
    }
    bands
}

fn glyph_for(character: char) -> Glyph {
    let rows = match character.to_ascii_uppercase() {
        'A' => [
            "01110", "10001", "10001", "11111", "10001", "10001", "10001",
        ],
        'B' => [
            "11110", "10001", "10001", "11110", "10001", "10001", "11110",
        ],
        'C' => [
            "01110", "10001", "10000", "10000", "10000", "10001", "01110",
        ],
        'D' => [
            "11110", "10001", "10001", "10001", "10001", "10001", "11110",
        ],
        'E' => [
            "11111", "10000", "10000", "11110", "10000", "10000", "11111",
        ],
        'F' => [
            "11111", "10000", "10000", "11110", "10000", "10000", "10000",
        ],
        'G' => [
            "01110", "10001", "10000", "10111", "10001", "10001", "01110",
        ],
        'H' => [
            "10001", "10001", "10001", "11111", "10001", "10001", "10001",
        ],
        'I' => [
            "11111", "00100", "00100", "00100", "00100", "00100", "11111",
        ],
        'J' => [
            "00111", "00010", "00010", "00010", "10010", "10010", "01100",
        ],
        'K' => [
            "10001", "10010", "10100", "11000", "10100", "10010", "10001",
        ],
        'L' => [
            "10000", "10000", "10000", "10000", "10000", "10000", "11111",
        ],
        'M' => [
            "10001", "11011", "10101", "10101", "10001", "10001", "10001",
        ],
        'N' => [
            "10001", "11001", "10101", "10011", "10001", "10001", "10001",
        ],
        'O' => [
            "01110", "10001", "10001", "10001", "10001", "10001", "01110",
        ],
        'P' => [
            "11110", "10001", "10001", "11110", "10000", "10000", "10000",
        ],
        'Q' => [
            "01110", "10001", "10001", "10001", "10101", "10010", "01101",
        ],
        'R' => [
            "11110", "10001", "10001", "11110", "10100", "10010", "10001",
        ],
        'S' => [
            "01111", "10000", "10000", "01110", "00001", "00001", "11110",
        ],
        'T' => [
            "11111", "00100", "00100", "00100", "00100", "00100", "00100",
        ],
        'U' => [
            "10001", "10001", "10001", "10001", "10001", "10001", "01110",
        ],
        'V' => [
            "10001", "10001", "10001", "10001", "10001", "01010", "00100",
        ],
        'W' => [
            "10001", "10001", "10001", "10101", "10101", "10101", "01010",
        ],
        'X' => [
            "10001", "10001", "01010", "00100", "01010", "10001", "10001",
        ],
        'Y' => [
            "10001", "10001", "01010", "00100", "00100", "00100", "00100",
        ],
        'Z' => [
            "11111", "00001", "00010", "00100", "01000", "10000", "11111",
        ],
        '0' => [
            "01110", "10001", "10011", "10101", "11001", "10001", "01110",
        ],
        '1' => [
            "00100", "01100", "00100", "00100", "00100", "00100", "01110",
        ],
        '2' => [
            "01110", "10001", "00001", "00010", "00100", "01000", "11111",
        ],
        '3' => [
            "11111", "00010", "00100", "00010", "00001", "10001", "01110",
        ],
        '4' => [
            "00010", "00110", "01010", "10010", "11111", "00010", "00010",
        ],
        '5' => [
            "11111", "10000", "11110", "00001", "00001", "10001", "01110",
        ],
        '6' => [
            "00110", "01000", "10000", "11110", "10001", "10001", "01110",
        ],
        '7' => [
            "11111", "00001", "00010", "00100", "01000", "01000", "01000",
        ],
        '8' => [
            "01110", "10001", "10001", "01110", "10001", "10001", "01110",
        ],
        '9' => [
            "01110", "10001", "10001", "01111", "00001", "00010", "01100",
        ],
        '-' => [
            "00000", "00000", "00000", "11111", "00000", "00000", "00000",
        ],
        '.' => [
            "00000", "00000", "00000", "00000", "00000", "00110", "00110",
        ],
        ':' => [
            "00000", "00110", "00110", "00000", "00110", "00110", "00000",
        ],
        '/' => [
            "00001", "00010", "00010", "00100", "01000", "01000", "10000",
        ],
        '\'' => [
            "00100", "00100", "00000", "00000", "00000", "00000", "00000",
        ],
        '!' => [
            "00100", "00100", "00100", "00100", "00100", "00000", "00100",
        ],
        '?' => [
            "01110", "10001", "00001", "00010", "00100", "00000", "00100",
        ],
        '+' => [
            "00000", "00100", "00100", "11111", "00100", "00100", "00000",
        ],
        '(' => [
            "00010", "00100", "01000", "01000", "01000", "00100", "00010",
        ],
        ')' => [
            "01000", "00100", "00010", "00010", "00010", "00100", "01000",
        ],
        _ => [
            "00000", "00000", "00000", "00000", "00000", "00000", "00000",
        ],
    };
    let mut bits = [[false; 5]; 7];
    for (y, row) in rows.iter().enumerate() {
        for (x, cell) in row.bytes().enumerate() {
            bits[y][x] = cell == b'1';
        }
    }
    Glyph { bits }
}

fn push_quad(out: &mut Vec<[f32; 2]>, x: f32, y: f32, design: [f32; 2]) {
    let x0 = x / design[0] * 2.0 - 1.0;
    let x1 = (x + TICKER_DOT_W) / design[0] * 2.0 - 1.0;
    let y0 = 1.0 - (y + TICKER_DOT_H) / design[1] * 2.0;
    let y1 = 1.0 - y / design[1] * 2.0;
    out.extend_from_slice(&[[x0, y0], [x1, y0], [x0, y1], [x1, y0], [x1, y1], [x0, y1]]);
}

fn push_sprite_quad_uv(out: &mut Vec<[f32; 4]>, rect: [f32; 4], uv: [f32; 4], design: [f32; 2]) {
    let x0 = rect[0] / design[0] * 2.0 - 1.0;
    let x1 = (rect[0] + rect[2]) / design[0] * 2.0 - 1.0;
    let y0 = 1.0 - rect[1] / design[1] * 2.0;
    let y1 = 1.0 - (rect[1] + rect[3]) / design[1] * 2.0;
    let u0 = uv[0];
    let v0 = uv[1];
    let u1 = uv[2];
    let v1 = uv[3];
    out.extend_from_slice(&[
        [x0, y0, u0, v0],
        [x1, y0, u1, v0],
        [x0, y1, u0, v1],
        [x1, y0, u1, v0],
        [x1, y1, u1, v1],
        [x0, y1, u0, v1],
    ]);
}

fn push_sprite_quad_rotated_uv(
    out: &mut Vec<[f32; 4]>,
    rect: [f32; 4],
    uv: [f32; 4],
    design: [f32; 2],
    pivot: [f32; 2],
    angle: f32,
) {
    let (sin, cos) = angle.sin_cos();
    let corners = [
        (rect[0], rect[1], uv[0], uv[1]),
        (rect[0] + rect[2], rect[1], uv[2], uv[1]),
        (rect[0], rect[1] + rect[3], uv[0], uv[3]),
        (rect[0] + rect[2], rect[1] + rect[3], uv[2], uv[3]),
    ];
    let mut points = [[0.0f32; 4]; 4];
    for (index, (x, y, u, v)) in corners.iter().enumerate() {
        let dx = *x - pivot[0];
        let dy = *y - pivot[1];
        let rx = pivot[0] + dx * cos - dy * sin;
        let ry = pivot[1] + dx * sin + dy * cos;
        points[index] = [
            rx / design[0] * 2.0 - 1.0,
            1.0 - ry / design[1] * 2.0,
            *u,
            *v,
        ];
    }
    out.extend_from_slice(&[
        points[0], points[1], points[2], points[1], points[3], points[2],
    ]);
}

#[allow(clippy::too_many_arguments)]
fn push_sprite_rotated(
    draws: &mut Vec<SpriteDraw>,
    vertices: &mut Vec<[f32; 4]>,
    sprites: &HashMap<String, SpriteTexture>,
    design: [f32; 2],
    name: String,
    rect: [f32; 4],
    pivot: [f32; 2],
    angle: f32,
) {
    if !sprites.contains_key(&name) {
        return;
    }
    let start = vertices.len() as u32;
    push_sprite_quad_rotated_uv(vertices, rect, [0.0, 0.0, 1.0, 1.0], design, pivot, angle);
    draws.push(SpriteDraw {
        name,
        start,
        count: 6,
    });
}

fn push_vu(
    draws: &mut Vec<SpriteDraw>,
    vertices: &mut Vec<[f32; 4]>,
    sprites: &HashMap<String, SpriteTexture>,
    design: [f32; 2],
    spec: &VuSpec,
    value: f32,
) {
    push_sprite(
        draws,
        vertices,
        sprites,
        design,
        spec.dial_name.to_owned(),
        spec.dial,
    );
    push_sprite_rotated(
        draws,
        vertices,
        sprites,
        design,
        spec.needle_name.to_owned(),
        spec.needle,
        spec.pivot,
        // value ∈ [0..1], прибавляем VU_REST, чтобы при отсутствии
        // сигнала стрелка держалась чуть ниже «20».
        (value + VU_REST).clamp(0.0, 1.0) * VU_SWEEP_RADIANS,
    );
    push_sprite(
        draws,
        vertices,
        sprites,
        design,
        spec.mechanism_name.to_owned(),
        spec.mechanism,
    );
}

fn push_sprite_uv(
    draws: &mut Vec<SpriteDraw>,
    vertices: &mut Vec<[f32; 4]>,
    sprites: &HashMap<String, SpriteTexture>,
    design: [f32; 2],
    name: String,
    rect: [f32; 4],
    uv: [f32; 4],
) {
    if !sprites.contains_key(&name) {
        return;
    }
    let start = vertices.len() as u32;
    push_sprite_quad_uv(vertices, rect, uv, design);
    draws.push(SpriteDraw {
        name,
        start,
        count: 6,
    });
}

fn push_sprite(
    draws: &mut Vec<SpriteDraw>,
    vertices: &mut Vec<[f32; 4]>,
    sprites: &HashMap<String, SpriteTexture>,
    design: [f32; 2],
    name: String,
    rect: [f32; 4],
) {
    push_sprite_uv(
        draws,
        vertices,
        sprites,
        design,
        name,
        rect,
        [0.0, 0.0, 1.0, 1.0],
    );
}

/// Рисует спрайт вертикальными срезами: `cap` design-единиц сверху и снизу
/// берутся из текстуры 1:1, середина растягивается.
///
/// Нужно для «капсульных» элементов (бегунок скролла): при простом растяжении
/// скругления превращались бы в эллипсы и ползунок «плыл» при длинном списке.
/// Если элемент ниже двух кромок, спрайт рисуется целиком.
fn push_sprite_vslice(
    draws: &mut Vec<SpriteDraw>,
    vertices: &mut Vec<[f32; 4]>,
    sprites: &HashMap<String, SpriteTexture>,
    design: [f32; 2],
    name: String,
    rect: [f32; 4],
    cap: f32,
) {
    let Some(texture) = sprites.get(&name) else {
        return;
    };
    let tex_height = texture.size[1].max(1) as f32;
    let cap = cap.max(0.0).min(tex_height * 0.5);
    if cap <= 0.0 || rect[3] <= cap * 2.0 {
        push_sprite(draws, vertices, sprites, design, name, rect);
        return;
    }
    let v = cap / tex_height;
    push_sprite_uv(
        draws,
        vertices,
        sprites,
        design,
        name.clone(),
        [rect[0], rect[1], rect[2], cap],
        [0.0, 0.0, 1.0, v],
    );
    push_sprite_uv(
        draws,
        vertices,
        sprites,
        design,
        name.clone(),
        [rect[0], rect[1] + cap, rect[2], rect[3] - cap * 2.0],
        [0.0, v, 1.0, 1.0 - v],
    );
    push_sprite_uv(
        draws,
        vertices,
        sprites,
        design,
        name,
        [rect[0], rect[1] + rect[3] - cap, rect[2], cap],
        [0.0, 1.0 - v, 1.0, 1.0],
    );
}

// ── Кассеты (минималистичный режим) ────────────────────────────────────────

#[derive(Clone, Debug)]
struct KassetteTitle {
    texture: String,
    path: PathBuf,
    draw_rect: [f32; 4],
    text_rect: [f32; 4],
}

#[derive(Clone, Debug)]
struct KassetteSpec {
    name: String,
    canvas: [f32; 2],
    shell: String,
    shell_path: PathBuf,
    wheel_1: String,
    wheel_1_path: PathBuf,
    wheel_1_rect: [f32; 4],
    wheel_2: String,
    wheel_2_path: PathBuf,
    wheel_2_rect: [f32; 4],
    title: Option<KassetteTitle>,
}

struct KassetteState {
    specs: Vec<KassetteSpec>,
    current: usize,
    angle_1: f32,
    angle_2: f32,
    title: String,
    rng: u64,
}

impl KassetteState {
    fn new(specs: Vec<KassetteSpec>) -> Option<Self> {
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

    fn current_spec(&self) -> Option<&KassetteSpec> {
        self.specs.get(self.current)
    }

    /// Выбирает другую кассету (визуализация меняется при смене трека).
    fn randomize(&mut self) -> bool {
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

fn next_random(seed: &mut u64) -> u64 {
    let mut value = *seed;
    value ^= value << 13;
    value ^= value >> 7;
    value ^= value << 17;
    *seed = value;
    value
}

#[derive(Default)]
struct KassetteLayout {
    canvas: Option<[f32; 2]>,
    wheel_1: Option<[f32; 4]>,
    wheel_2: Option<[f32; 4]>,
    title_sprite: Option<String>,
    title_rect: Option<[f32; 4]>,
    title_draw: Option<[f32; 4]>,
}

fn parse_numbers<const N: usize>(value: &str) -> Option<[f32; N]> {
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

fn parse_canvas(value: &str) -> Option<[f32; 2]> {
    let (width, height) = value.split_once('x').or_else(|| value.split_once('X'))?;
    Some([width.trim().parse().ok()?, height.trim().parse().ok()?])
}

/// Читает layout.txt рядом со спрайтами кассеты (см. README в папке).
fn read_kassette_layout(path: &Path) -> KassetteLayout {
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

fn png_paths(folder: &Path) -> Vec<PathBuf> {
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

fn kassette_shell_path(folder: &Path, name: &str) -> Option<PathBuf> {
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

fn kassette_title_path(folder: &Path, layout: &KassetteLayout) -> Option<PathBuf> {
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

/// Границы непрозрачных пикселей — область этикетки на полном спрайте.
fn alpha_bounding_box(image: &image::RgbaImage) -> Option<[f32; 4]> {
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

/// Сканирует папку кассет: каждая подпапка — отдельный скин.
///
/// Достаточно положить `kassette_N.png`, `wheel_1.png`, `wheel_2.png` и
/// (необязательно) `title_N.png`. Точные координаты берутся из `layout.txt`,
/// который генерирует `tools/build_kassette_layouts.py`; без него работает
/// пропорциональная раскладка.
fn discover_kassettes(dir: &Path) -> Result<Vec<KassetteSpec>> {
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

fn load_sprite_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    path: &Path,
) -> Result<SpriteTexture> {
    let image = image::open(path)
        .with_context(|| format!("open sprite {}", path.display()))?
        .to_rgba8();
    let mips = build_mip_chain(image);
    let (width, height) = mips[0].dimensions();
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("sprite texture"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: mips.len() as u32,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    for (level, mip) in mips.iter().enumerate() {
        let mip_width = mip.width();
        let mip_height = mip.height();
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: level as u32,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            mip,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4 * mip_width),
                rows_per_image: Some(mip_height),
            },
            wgpu::Extent3d {
                width: mip_width,
                height: mip_height,
                depth_or_array_layers: 1,
            },
        );
    }
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("sprite bind group"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    });
    Ok(SpriteTexture {
        _texture: texture,
        bind_group,
        size: [width, height],
    })
}

fn build_mip_chain(mut image: image::RgbaImage) -> Vec<image::RgbaImage> {
    let mut mips = vec![image.clone()];
    loop {
        let (width, height) = image.dimensions();
        if width == 1 && height == 1 {
            break;
        }
        let next_width = (width / 2).max(1);
        let next_height = (height / 2).max(1);
        image = image::imageops::resize(
            &image,
            next_width,
            next_height,
            image::imageops::FilterType::Lanczos3,
        );
        mips.push(image.clone());
    }
    mips
}

fn load_font(candidates: &[&str], label: &str) -> Option<Font> {
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".to_owned());
    for name in candidates {
        let path = Path::new(&windir).join("Fonts").join(name);
        if let Ok(bytes) = std::fs::read(&path)
            && let Ok(font) = Font::from_bytes(bytes, FontSettings::default())
        {
            log::info!("{label} font: {}", path.display());
            return Some(font);
        }
    }
    log::warn!("no {label} TTF font found");
    None
}

fn load_ui_font() -> Option<Font> {
    load_font(
        &[
            "bahnschrift.ttf",
            "segoeui.ttf",
            "arial.ttf",
            "tahoma.ttf",
            "verdana.ttf",
        ],
        "text",
    )
}

/// Курсивный шрифт для названия трека на этикетке кассеты.
fn load_italic_font() -> Option<Font> {
    load_font(
        &["segoeuii.ttf", "ariali.ttf", "calibrii.ttf", "timesi.ttf"],
        "italic",
    )
}

fn create_text_layer(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    width: u32,
    height: u32,
) -> TextLayer {
    let width = width.max(1);
    let height = height.max(1);
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("text overlay"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("text bind group"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    });
    TextLayer {
        _texture: texture,
        bind_group,
        width,
        height,
        pixels: vec![0; (width * height * 4) as usize],
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderError {
    Lost,
    Outdated,
    Validation,
}

pub struct Renderer {
    kind: WindowKind,
    buttons: &'static [ButtonSpec],
    pressed_button: Option<usize>,
    /// Кнопка под курсором: её «лампочка» (`backlighting_on`) подсвечивается.
    hovered_button: Option<usize>,
    drag: Option<DragTarget>,
    /// Смещение курсора внутри бегунка скролла в момент захвата
    /// (design-единицы): бегунок не «прыгает» под курсор, а тянется за ним.
    scroll_grab: f32,
    playback: PlaybackState,
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
    bind_group: wgpu::BindGroup,
    size: PhysicalSize<u32>,
    design_size: [f32; 2],
    sprite_pipeline: wgpu::RenderPipeline,
    sprite_buffer: wgpu::Buffer,
    _sprite_sampler: wgpu::Sampler,
    sprites: HashMap<String, SpriteTexture>,
    sprite_draws: Vec<SpriteDraw>,
    sprite_vertices: u32,
    display: DisplayState,
    ticker_pipeline: wgpu::RenderPipeline,
    ticker_buffer: wgpu::Buffer,
    ticker_vertices: u32,
    ticker: Option<Ticker>,

    // Текстовый слой (TTF) поверх спрайтов.
    font: Option<Font>,
    italic_font: Option<Font>,
    text_pipeline: wgpu::RenderPipeline,
    text_buffer: wgpu::Buffer,
    text_vertices: u32,
    text_layout: wgpu::BindGroupLayout,
    text_layer: TextLayer,
    text_dirty: bool,

    // Плейлист.
    playlist_rows: Vec<PlaylistRow>,
    playlist_scroll: usize,
    playlist_selected: Vec<usize>,
    playlist_current: Option<usize>,
    playlist_total_secs: f64,
    row_activation: Option<usize>,
    /// Куда будет вставлена перетаскиваемая строка (для подсветки).
    playlist_drop: Option<usize>,
    /// Готовое перемещение строки: (откуда, куда). Забирает приложение.
    row_move: Option<(usize, usize)>,
    seek_dirty: bool,
    /// Включён ли случайный порядок воспроизведения (кнопка RANDOM).
    shuffle: bool,
    /// Открыт ли плейлист и включён ли кассетный режим: по этим флагам
    /// подсвечиваются кнопки PLAYLIST и KASSETTE главного окна.
    playlist_visible: bool,
    kassette_mode: bool,
    /// Скины кассет и текущее состояние минималистичного окна.
    kassette: Option<KassetteState>,
}

impl Renderer {
    pub fn new(
        gpu: &GpuContext,
        window: Arc<Window>,
        kind: WindowKind,
        background_path: &Path,
        sprite_dir: &Path,
        size: PhysicalSize<u32>,
    ) -> Result<Self> {
        log::info!("Renderer::new({}) starting...", kind.title());
        let surface = gpu
            .instance
            .create_surface(window)
            .context("create wgpu surface")?;
        log::info!("Renderer::new({}) surface created", kind.title());
        log::info!("Renderer::new({}) adapter obtained", kind.title());

        let device = gpu.device.clone();
        let queue = gpu.queue.clone();

        log::info!("Renderer::new({}) capabilities obtained", kind.title());
        let capabilities = surface.get_capabilities(&gpu.adapter);
        let format = capabilities
            .formats
            .iter()
            .copied()
            .find(wgpu::TextureFormat::is_srgb)
            .unwrap_or(capabilities.formats[0]);
        let present_mode = if capabilities
            .present_modes
            .contains(&wgpu::PresentMode::Fifo)
        {
            wgpu::PresentMode::Fifo
        } else {
            capabilities.present_modes[0]
        };
        // Шейдер фона уже переводит цвет в premultiplied alpha
        // (color.rgb *= color.a), поэтому поверхность должна использовать
        // Premultiplied, иначе прозрачные пиксели compositing'атся неверно.
        let alpha_mode = capabilities
            .alpha_modes
            .iter()
            .copied()
            .find(|mode| *mode == wgpu::CompositeAlphaMode::PreMultiplied)
            .unwrap_or(capabilities.alpha_modes[0]);
        log::info!(
            "window {} surface alpha_mode: {:?} (available: {:?})",
            kind.title(),
            alpha_mode,
            capabilities.alpha_modes
        );
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode,
            alpha_mode,
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&device, &config);
        log::info!(
            "Renderer::new({}) surface configured, loading background",
            kind.title()
        );

        // У кассеты нет общего фона: оболочка рисуется спрайтом поверх
        // катушек, поэтому фон делаем прозрачным.
        let image = if kind == WindowKind::Kassette {
            image::RgbaImage::from_pixel(1, 1, image::Rgba([0, 0, 0, 0]))
        } else {
            image::open(background_path)
                .with_context(|| format!("open background {}", background_path.display()))?
                .to_rgba8()
        };
        let (width, height) = image.dimensions();
        let mips = build_mip_chain(image);
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("main background"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: mips.len() as u32,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        for (level, mip) in mips.iter().enumerate() {
            let mip_width = mip.width();
            let mip_height = mip.height();
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &texture,
                    mip_level: level as u32,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                mip,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(4 * mip_width),
                    rows_per_image: Some(mip_height),
                },
                wgpu::Extent3d {
                    width: mip_width,
                    height: mip_height,
                    depth_or_array_layers: 1,
                },
            );
        }
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("background sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("background bind group layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("background bind group"),
            layout: &bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("background pipeline layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("background shader"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("background pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        log::info!(
            "Renderer::new({}) background shader & pipeline created",
            kind.title()
        );
        let ticker_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ticker shader"),
            source: wgpu::ShaderSource::Wgsl(TICKER_SHADER.into()),
        });
        let ticker_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("ticker pipeline"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &ticker_shader,
                entry_point: Some("vs_dot"),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: 8,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &[wgpu::VertexAttribute {
                        offset: 0,
                        shader_location: 0,
                        format: wgpu::VertexFormat::Float32x2,
                    }],
                })],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &ticker_shader,
                entry_point: Some("fs_dot"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        let sprite_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("sprite sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });
        let sprite_bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("sprite bind group layout"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                ],
            });
        let sprite_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("sprite pipeline layout"),
                bind_group_layouts: &[Some(&sprite_bind_group_layout)],
                immediate_size: 0,
            });
        let sprite_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("sprite shader"),
            source: wgpu::ShaderSource::Wgsl(SPRITE_SHADER.into()),
        });
        let sprite_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("sprite pipeline"),
            layout: Some(&sprite_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &sprite_shader,
                entry_point: Some("vs_sprite"),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: 16,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &[
                        wgpu::VertexAttribute {
                            offset: 0,
                            shader_location: 0,
                            format: wgpu::VertexFormat::Float32x2,
                        },
                        wgpu::VertexAttribute {
                            offset: 8,
                            shader_location: 1,
                            format: wgpu::VertexFormat::Float32x2,
                        },
                    ],
                })],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &sprite_shader,
                entry_point: Some("fs_sprite"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        let sprite_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("sprite vertices"),
            size: (MAX_SPRITE_VERTICES * 16) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let text_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("text pipeline"),
            layout: Some(&sprite_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &sprite_shader,
                entry_point: Some("vs_sprite"),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: 16,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &[
                        wgpu::VertexAttribute {
                            offset: 0,
                            shader_location: 0,
                            format: wgpu::VertexFormat::Float32x2,
                        },
                        wgpu::VertexAttribute {
                            offset: 8,
                            shader_location: 1,
                            format: wgpu::VertexFormat::Float32x2,
                        },
                    ],
                })],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &sprite_shader,
                entry_point: Some("fs_sprite"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        let text_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("text quad"),
            size: 6 * 16,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let text_quad: [[f32; 4]; 6] = [
            [-1.0, -1.0, 0.0, 1.0],
            [1.0, -1.0, 1.0, 1.0],
            [-1.0, 1.0, 0.0, 0.0],
            [1.0, -1.0, 1.0, 1.0],
            [1.0, 1.0, 1.0, 0.0],
            [-1.0, 1.0, 0.0, 0.0],
        ];
        let mut text_data = Vec::with_capacity(text_quad.len() * 16);
        for vertex in text_quad {
            for value in vertex {
                text_data.extend_from_slice(&value.to_le_bytes());
            }
        }
        queue.write_buffer(&text_buffer, 0, &text_data);
        let font = load_ui_font();
        log::info!("Renderer::new({}) UI font loaded", kind.title());
        let italic_font = load_italic_font();
        log::info!("Renderer::new({}) italic font loaded", kind.title());
        let text_layer = create_text_layer(
            &device,
            &sprite_bind_group_layout,
            &sprite_sampler,
            size.width,
            size.height,
        );
        log::info!(
            "Renderer::new({}) text layer created, loading sprites",
            kind.title()
        );
        let mut sprites = HashMap::new();
        if kind == WindowKind::Playlist {
            // Фон плейлиста рисуем через sprite-пайплайн тремя вертикальными
            // срезами, чтобы растягивать только область со списком треков.
            let background_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("playlist background sprite bind group"),
                layout: &sprite_bind_group_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&sampler),
                    },
                ],
            });
            let bg_size = [texture.width(), texture.height()];
            sprites.insert(
                "pl_background".to_owned(),
                SpriteTexture {
                    _texture: texture,
                    bind_group: background_bind_group,
                    size: bg_size,
                },
            );
        }
        let sprite_names: &[&str] = match kind {
            WindowKind::Main => &[
                "main_digit_0",
                "main_digit_1",
                "main_digit_2",
                "main_digit_3",
                "main_digit_4",
                "main_digit_5",
                "main_digit_6",
                "main_digit_7",
                "main_digit_8",
                "main_digit_9",
                "kbps_digit_0",
                "kbps_digit_1",
                "kbps_digit_2",
                "kbps_digit_3",
                "kbps_digit_4",
                "kbps_digit_5",
                "kbps_digit_6",
                "kbps_digit_7",
                "kbps_digit_8",
                "kbps_digit_9",
                "kHz_digit_0",
                "kHz_digit_1",
                "kHz_digit_2",
                "kHz_digit_3",
                "kHz_digit_4",
                "kHz_digit_5",
                "kHz_digit_6",
                "kHz_digit_7",
                "kHz_digit_8",
                "kHz_digit_9",
                "main_spec_cell_lit",
                "vu_dial_left_channel",
                "vu_needle_left_channel",
                "vu_mechanism_left_channel",
                "vu_dial_right_channel",
                "vu_needle_right_channel",
                "vu_mechanism_right_channel",
                "main_ind_play",
                "main_ind_pause",
                "main_mono",
                "main_stereo",
                "backlighting_on",
                "balance_lvl",
                "vol_digit_0",
                "vol_digit_1",
                "vol_digit_2",
                "vol_digit_3",
                "vol_digit_4",
                "vol_digit_5",
                "vol_digit_6",
                "vol_digit_7",
                "vol_digit_8",
                "vol_digit_9",
            ],
            WindowKind::Playlist => &["pl_scroll_thumb", "pl_scroll_handle", "backlighting_on"],
            WindowKind::Kassette => &[],
        };
        for name in sprite_names {
            let path = sprite_dir.join(format!("{name}.png"));
            log::info!("Renderer::new({}) loading sprite {}", kind.title(), name);
            let texture = load_sprite_texture(
                &device,
                &queue,
                &sprite_bind_group_layout,
                &sprite_sampler,
                &path,
            )?;
            sprites.insert((*name).to_owned(), texture);
            log::info!("Renderer::new({}) sprite {} loaded", kind.title(), name);
        }
        log::info!(
            "Renderer::new({}) sprite names loaded, loading button sprites",
            kind.title()
        );
        for button in button_specs(kind) {
            for name in [button.normal, button.hover, button.pressed] {
                if sprites.contains_key(name) {
                    continue;
                }
                let path = sprite_dir.join(format!("{name}.png"));
                if !path.exists() {
                    continue;
                }
                log::info!(
                    "Renderer::new({}) loading button sprite {}",
                    kind.title(),
                    name
                );
                let texture = load_sprite_texture(
                    &device,
                    &queue,
                    &sprite_bind_group_layout,
                    &sprite_sampler,
                    &path,
                )?;
                log::info!(
                    "Renderer::new({}) button sprite {} loaded",
                    kind.title(),
                    name
                );
                sprites.insert(name.to_owned(), texture);
            }
        }
        log::info!(
            "Renderer::new({}) button sprites loaded, kassette={}",
            kind.title(),
            kind == WindowKind::Kassette
        );

        // Все скины кассет загружаются заранее, чтобы смена трека (и скина)
        // не вызывала подвисание на декодировании больших PNG.
        log::info!("Renderer::new({}) discovering kassettes", kind.title());
        let kassette = if kind == WindowKind::Kassette {
            let specs = discover_kassettes(sprite_dir)?;
            for spec in &specs {
                let mut load = |name: &str, path: &Path| -> Result<()> {
                    let texture = load_sprite_texture(
                        &device,
                        &queue,
                        &sprite_bind_group_layout,
                        &sprite_sampler,
                        path,
                    )?;
                    sprites.insert(name.to_owned(), texture);
                    Ok(())
                };
                load(&spec.shell, &spec.shell_path)?;
                load(&spec.wheel_1, &spec.wheel_1_path)?;
                load(&spec.wheel_2, &spec.wheel_2_path)?;
                if let Some(title) = &spec.title {
                    load(&title.texture, &title.path)?;
                }
            }
            KassetteState::new(specs)
        } else {
            None
        };

        log::info!(
            "Renderer::new({}) about to create ticker_buffer",
            kind.title()
        );
        let ticker_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ticker vertices"),
            size: (MAX_TICKER_VERTICES * 8) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        log::info!("Renderer::new({}) ticker_buffer created", kind.title());
        let ticker = if kind == WindowKind::Main {
            Some(Ticker::new("", 3))
        } else {
            None
        };
        log::info!("Renderer::new({}) ticker variable set", kind.title());

        log::info!(
            "renderer ready: adapter={:?}, format={:?}, surface={}x{}",
            gpu.adapter.get_info().name,
            format,
            config.width,
            config.height
        );

        let mut renderer = Self {
            kind,
            buttons: button_specs(kind),
            pressed_button: None,
            hovered_button: None,
            drag: None,
            scroll_grab: 0.0,
            playback: PlaybackState::Stopped,
            surface,
            device,
            queue,
            config,
            pipeline,
            bind_group,
            size,
            design_size: kassette
                .as_ref()
                .and_then(|state| state.current_spec().map(|spec| spec.canvas))
                .unwrap_or_else(|| kind.design_size()),
            sprite_pipeline,
            sprite_buffer,
            _sprite_sampler: sprite_sampler,
            sprites,
            sprite_draws: Vec::new(),
            sprite_vertices: 0,
            display: DisplayState::new(),
            ticker_pipeline,
            ticker_buffer,
            ticker_vertices: 0,
            ticker,
            font,
            italic_font,
            text_pipeline,
            text_buffer,
            text_vertices: 6,
            text_layout: sprite_bind_group_layout,
            text_layer,
            text_dirty: true,
            playlist_rows: Vec::new(),
            playlist_scroll: 0,
            playlist_selected: Vec::new(),
            playlist_current: None,
            playlist_total_secs: 0.0,
            row_activation: None,
            playlist_drop: None,
            row_move: None,
            seek_dirty: false,
            kassette,
            shuffle: false,
            playlist_visible: false,
            kassette_mode: false,
        };
        renderer.refresh_design_size();
        renderer.clamp_playlist_scroll();
        renderer.rebuild_ticker();
        renderer.rebuild_sprites();
        renderer.rebuild_text();
        Ok(renderer)
    }

    pub fn resize(&mut self, size: PhysicalSize<u32>) {
        if size.width == 0 || size.height == 0 || size == self.size {
            return;
        }
        self.size = size;
        self.refresh_design_size();
        self.clamp_playlist_scroll();
        self.config.width = size.width;
        self.config.height = size.height;
        self.surface.configure(&self.device, &self.config);
        self.text_layer = create_text_layer(
            &self.device,
            &self.text_layout,
            &self._sprite_sampler,
            size.width,
            size.height,
        );
        self.rebuild_ticker();
        self.rebuild_sprites();
        self.rebuild_text();
    }

    pub fn set_scale(&mut self, _scale: f64) {
        // Дизайн-координаты не зависят от размера окна: масштаб применяется
        // при преобразовании координат в NDC в push_sprite/push_quad.
        // Умножать design_size на scale нельзя — спрайты сдвигаются
        // (кнопки плейлиста уезжают за пределы окна).
        self.refresh_design_size();
        self.clamp_playlist_scroll();
        self.rebuild_ticker();
        self.rebuild_sprites();
        self.rebuild_text();
    }

    /// Логический размер окна кассеты для текущего скина (canvas / 4).
    pub fn kassette_base_size(&self) -> Option<[f32; 2]> {
        let state = self.kassette.as_ref()?;
        let canvas = state.current_spec()?.canvas;
        Some([canvas[0] / DESIGN_SCALE, canvas[1] / DESIGN_SCALE])
    }

    /// Имя папки текущего скина кассеты (например, `kassette_2`).
    pub fn kassette_skin_name(&self) -> Option<&str> {
        let state = self.kassette.as_ref()?;
        Some(state.current_spec()?.name.as_str())
    }

    /// Название трека на этикетке. При смене трека выбирается случайный скин.
    /// Возвращает true, если скин изменился (нужно подогнать размер окна).
    pub fn set_kassette_title(&mut self, title: &str) -> bool {
        let (changed_skin, canvas) = {
            let Some(state) = self.kassette.as_mut() else {
                return false;
            };
            if state.title == title {
                return false;
            }
            state.title.clear();
            state.title.push_str(title);
            let changed = state.randomize();
            (changed, state.current_spec().map(|spec| spec.canvas))
        };
        if let Some(canvas) = canvas {
            self.design_size = canvas;
        }
        self.text_dirty = true;
        self.rebuild_sprites();
        self.rebuild_text();
        changed_skin
    }

    /// Прокручивает катушки (только во время воспроизведения).
    pub fn advance_kassette(&mut self, dt_secs: f32, spinning: bool) {
        let Some(state) = self.kassette.as_mut() else {
            return;
        };
        if !spinning || state.specs.is_empty() {
            return;
        }
        state.angle_1 = (state.angle_1 + dt_secs * KASSETTE_LEFT_WHEEL_SPEED) % TAU;
        state.angle_2 = (state.angle_2 + dt_secs * KASSETTE_RIGHT_WHEEL_SPEED) % TAU;
        self.rebuild_sprites();
    }

    pub fn advance_ticker(&mut self) {
        if self.kind != WindowKind::Main {
            return;
        }
        if let Some(ticker) = self.ticker.as_mut() {
            ticker.advance();
        }
        self.rebuild_ticker();
    }

    pub fn advance_time(&mut self, audio_position_secs: Option<f64>) {
        if self.kind != WindowKind::Main {
            return;
        }
        if let Some(pos) = audio_position_secs {
            self.display.time_seconds = pos as u32;
        }
        self.rebuild_sprites();
    }

    /// Синхронизирует позицию seek и время из реального аудио.
    pub fn set_seek_from_audio(&mut self, pos_secs: f64, dur_secs: f64) {
        if self.kind != WindowKind::Main {
            return;
        }
        if dur_secs > 0.0 {
            self.display.seek = (pos_secs / dur_secs).clamp(0.0, 1.0) as f32;
        } else {
            self.display.seek = 0.0;
        }
        self.display.time_seconds = pos_secs as u32;
        self.rebuild_sprites();
    }

    /// Синхронизирует громкость/баланс из реального аудио.
    pub fn set_mix_from_audio(&mut self, volume: f64, balance: f64) {
        if self.kind != WindowKind::Main {
            return;
        }
        self.display.volume = volume.clamp(0.0, 1.0) as f32;
        self.display.balance = (balance * 0.5 + 0.5).clamp(0.0, 1.0) as f32;
        self.rebuild_sprites();
    }

    /// Синхронизирует тембр (бас/высокие) из аудиодвижка.
    pub fn set_tone_from_audio(&mut self, bass_db: f64, treble_db: f64) {
        if self.kind != WindowKind::Main {
            return;
        }
        self.display.bass_db = bass_db as f32;
        self.display.treble_db = treble_db as f32;
    }

    /// Информация о текущем треке: формат, битрейт, частота, каналы.
    pub fn set_track_info(
        &mut self,
        format: &str,
        bitrate_kbps: u16,
        sample_rate_hz: u32,
        channels: u16,
    ) {
        let changed = self.display.format != format
            || self.display.bitrate_kbps != bitrate_kbps
            || self.display.sample_rate_hz != sample_rate_hz
            || self.display.channels != channels;
        if !changed {
            return;
        }
        self.display.format = format.to_uppercase();
        self.display.bitrate_kbps = bitrate_kbps;
        self.display.sample_rate_hz = sample_rate_hz;
        self.display.sample_rate_khz = ((sample_rate_hz as f32 / 1000.0).round() as u16).min(99);
        self.display.channels = channels;
        self.text_dirty = true;
        self.rebuild_sprites();
        self.rebuild_text();
    }

    /// Устанавливает текст бегущей строки.
    pub fn set_ticker_text(&mut self, text: &str) {
        if self.kind != WindowKind::Main {
            return;
        }
        if let Some(ticker) = self.ticker.as_mut() {
            ticker.set_text(text);
        }
        self.rebuild_ticker();
    }

    /// Обновляет состояние транспорта (для всех окон).
    pub fn set_playback(&mut self, state: PlaybackState) {
        if self.playback == state {
            return;
        }
        self.playback = state;
        if state == PlaybackState::Stopped {
            self.display.spectrum = [0.0; SPECTRUM_COLS];
            self.display.vu_left = 0.0;
            self.display.vu_right = 0.0;
        }
        self.rebuild_sprites();
    }

    pub fn update_audio_spectrum(&mut self, samples: &[f32], vu_left: f32, vu_right: f32) {
        if self.kind != WindowKind::Main {
            return;
        }
        if self.playback != PlaybackState::Playing {
            // В режиме STOP/PAUSE стрелки плавно падают к позиции покоя.
            self.display.vu_left = (self.display.vu_left * VU_RELEASE).max(VU_REST);
            self.display.vu_right = (self.display.vu_right * VU_RELEASE).max(VU_REST);
            if self.display.spectrum.iter().any(|value| *value > 0.0) {
                self.display.spectrum = [0.0; SPECTRUM_COLS];
            }
            self.rebuild_sprites();
            return;
        }
        if samples.is_empty() {
            // Сэмплов нет — стрелки к позиции покоя.
            self.display.vu_left = (self.display.vu_left * VU_RELEASE).max(VU_REST);
            self.display.vu_right = (self.display.vu_right * VU_RELEASE).max(VU_REST);
            self.display.spectrum = [0.0; SPECTRUM_COLS];
            self.rebuild_sprites();
            return;
        }
        self.display.spectrum =
            spectrum_bands(samples, self.display.sample_rate_hz, &self.display.spectrum);
        // IIR smoothing: attack (быстро вверх — на каждый удар/пик громкости),
        // release (быстрый спад влево при затихающем сигнале).
        self.display.vu_left = smooth_vu(self.display.vu_left, vu_left);
        self.display.vu_right = smooth_vu(self.display.vu_right, vu_right);
        self.rebuild_sprites();
    }

    /// Значение seek (0..1).
    pub fn seek(&self) -> f32 {
        self.display.seek
    }

    /// Забирает «грязное» значение seek (после перетаскивания ползунка).
    pub fn take_seek(&mut self) -> Option<f32> {
        if self.seek_dirty {
            self.seek_dirty = false;
            Some(self.display.seek)
        } else {
            None
        }
    }

    /// Громкость (0..1).
    pub fn volume(&self) -> f32 {
        self.display.volume
    }

    /// Баланс (0..1, 0.5 — центр).
    pub fn balance(&self) -> f32 {
        self.display.balance
    }

    /// Текущее усиление баса в дБ (−12..+12).
    pub fn bass_db(&self) -> f32 {
        self.display.bass_db
    }

    /// Текущее усиление высоких в дБ (−12..+12).
    pub fn treble_db(&self) -> f32 {
        self.display.treble_db
    }

    pub fn nudge_seek(&mut self, delta: f32) {
        self.display.seek = (self.display.seek + delta).clamp(0.0, 1.0);
        self.seek_dirty = true;
        self.rebuild_sprites();
    }

    /// Меняет громкость на `delta` (0.1 = одна цифра индикатора).
    ///
    /// Значение притягивается к сетке из 10 ступеней, чтобы одиночное нажатие
    /// всегда давало ровно один шаг индикатора, а не «полшага» из-за
    /// накопления погрешности float.
    pub fn nudge_volume(&mut self, delta: f32) {
        self.display.volume = stepped_volume(self.display.volume, delta);
        self.rebuild_sprites();
    }

    /// Меняет баланс на `delta` (0.125 = одна риска шкалы из девяти).
    pub fn nudge_balance(&mut self, delta: f32) {
        self.display.balance = stepped_balance(self.display.balance, delta);
        self.rebuild_sprites();
    }

    /// Меняет бас на `delta` дБ в диапазоне ±12 дБ.
    pub fn nudge_bass(&mut self, delta: f32) {
        self.display.bass_db = (self.display.bass_db + delta).clamp(-12.0, 12.0);
    }

    /// Меняет высокие на `delta` дБ в диапазоне ±12 дБ.
    pub fn nudge_treble(&mut self, delta: f32) {
        self.display.treble_db = (self.display.treble_db + delta).clamp(-12.0, 12.0);
    }

    /// Включает/выключает подсветку кнопки RANDOM (случайный порядок).
    pub fn set_shuffle(&mut self, shuffle: bool) {
        if self.shuffle == shuffle {
            return;
        }
        self.shuffle = shuffle;
        self.rebuild_sprites();
    }

    /// Подсветка кнопки PLAYLIST в главном окне, пока список открыт.
    pub fn set_playlist_visible(&mut self, visible: bool) {
        if self.playlist_visible == visible {
            return;
        }
        self.playlist_visible = visible;
        self.rebuild_sprites();
    }

    /// Подсветка кнопки KASSETTE, пока включён кассетный режим.
    pub fn set_kassette_mode(&mut self, active: bool) {
        if self.kassette_mode == active {
            return;
        }
        self.kassette_mode = active;
        self.rebuild_sprites();
    }

    pub fn scroll_rows(&mut self, delta: i32) {
        if self.kind != WindowKind::Playlist {
            return;
        }
        let max_scroll = self.playlist_rows.len().saturating_sub(self.visible_rows()) as i32;
        let next = (self.playlist_scroll as i32 + delta).clamp(0, max_scroll) as usize;
        if next != self.playlist_scroll {
            self.playlist_scroll = next;
            self.sync_scroll_value();
            self.rebuild_sprites();
            self.rebuild_text();
        }
    }

    /// Прокрутка плейлиста в процентах (для клавиатуры/колеса).
    pub fn nudge_scroll(&mut self, delta: f32) {
        let max_scroll = self.playlist_rows.len().saturating_sub(self.visible_rows()) as f32;
        if max_scroll <= 0.0 {
            return;
        }
        let rows = (delta * max_scroll).round() as i32;
        if rows != 0 {
            self.scroll_rows(rows);
        }
    }

    fn sync_scroll_value(&mut self) {
        let max_scroll = self.playlist_rows.len().saturating_sub(self.visible_rows());
        self.display.scroll = if max_scroll == 0 {
            0.0
        } else {
            (self.playlist_scroll as f32 / max_scroll as f32).clamp(0.0, 1.0)
        };
    }

    /// Устанавливает список треков для плейлиста.
    pub fn set_playlist(
        &mut self,
        rows: Vec<PlaylistRow>,
        current: Option<usize>,
        total_secs: f64,
    ) {
        if self.kind != WindowKind::Playlist {
            return;
        }
        self.playlist_rows = rows;
        self.playlist_current = current;
        self.playlist_total_secs = total_secs;
        let max_scroll = self.playlist_rows.len().saturating_sub(self.visible_rows());
        if self.playlist_scroll > max_scroll {
            self.playlist_scroll = max_scroll;
        }
        self.playlist_selected
            .retain(|index| *index < self.playlist_rows.len());
        self.sync_scroll_value();
        self.rebuild_sprites();
        self.rebuild_text();
    }

    pub fn playlist_current(&self) -> Option<usize> {
        self.playlist_current
    }

    /// Забирает (сбрасывая) индекс строки, на которую указывает `playlist_current`.
    /// Используется для одинарного клика — чтобы не запустить тот же трек повторно.
    /// DEPRECATED: Use playlist_current() instead, value is no longer reset after click.
    #[deprecated = "Use playlist_current() instead, value is no longer reset after click"]
    pub fn take_playlist_current(&mut self) -> Option<usize> {
        self.playlist_current.take()
    }

    pub fn set_playlist_current(&mut self, current: Option<usize>) {
        if self.kind != WindowKind::Playlist || self.playlist_current == current {
            return;
        }
        self.playlist_current = current;
        self.rebuild_sprites();
        self.rebuild_text();
    }

    pub fn playlist_selection(&self) -> &[usize] {
        &self.playlist_selected
    }

    pub fn set_playlist_selection(&mut self, selection: Vec<usize>) {
        if self.kind != WindowKind::Playlist {
            return;
        }
        let mut selection: Vec<usize> = selection
            .into_iter()
            .filter(|index| *index < self.playlist_rows.len())
            .collect();
        selection.sort_unstable();
        selection.dedup();
        if self.playlist_selected == selection {
            return;
        }
        self.playlist_selected = selection;
        self.rebuild_sprites();
        self.rebuild_text();
    }

    /// Забирает индекс строки, активированной одиночным щелчком.
    pub fn take_row_activation(&mut self) -> Option<usize> {
        self.row_activation.take()
    }

    /// Забирает готовое перемещение строки (перетаскивание мышью).
    pub fn take_row_move(&mut self) -> Option<(usize, usize)> {
        self.row_move.take()
    }

    /// Выбирает строку плейлиста программно (например, стрелками).
    pub fn select_row(&mut self, index: usize) {
        if self.kind != WindowKind::Playlist || index >= self.playlist_rows.len() {
            return;
        }
        self.playlist_selected = vec![index];
        self.ensure_row_visible(index);
        self.rebuild_sprites();
        self.rebuild_text();
    }

    fn ensure_row_visible(&mut self, index: usize) {
        let rows = self.visible_rows();
        if index < self.playlist_scroll {
            self.playlist_scroll = index;
        } else if index >= self.playlist_scroll + rows {
            self.playlist_scroll = index + 1 - rows;
        }
        self.sync_scroll_value();
    }

    pub fn is_titlebar(&self, position: PhysicalPosition<f64>) -> bool {
        let point = self.design_point(position);
        let limit = match self.kind {
            WindowKind::Main => 145.0,
            WindowKind::Playlist => 170.0,
            // Всё окно кассеты можно тянуть (кроме зоны ресайза).
            WindowKind::Kassette => f32::INFINITY,
        };
        point[1] < limit
    }

    pub fn is_resize_corner(&self, position: PhysicalPosition<f64>) -> bool {
        let point = self.design_point(position);
        point[0] >= self.design_size[0] - RESIZE_CORNER_SIZE
            && point[1] >= self.design_size[1] - RESIZE_CORNER_SIZE
    }

    fn button_active(&self, button: &ButtonSpec) -> bool {
        match button.action {
            // Мини-транспорт плейлиста подсвечивается по текущему состоянию.
            ButtonAction::Play => self.playback == PlaybackState::Playing,
            ButtonAction::Pause => self.playback == PlaybackState::Paused,
            ButtonAction::Stop => self.playback == PlaybackState::Stopped,
            _ => false,
        }
    }

    fn button_texture(&self, index: usize) -> Option<&'static str> {
        let button = self.buttons.get(index)?;
        if self.pressed_button == Some(index) {
            Some(button.pressed)
        } else if self.button_active(button) {
            Some(button.hover)
        } else {
            Some(button.normal)
        }
    }

    /// Горит ли «лампочка» (`backlighting_on`) под кнопкой.
    ///
    /// Подсветка показывает активность кнопки: наведение и нажатие мыши, а
    /// также устойчивые состояния — включённый RANDOM, открытый плейлист,
    /// кассетный режим и идущее воспроизведение.
    fn button_lit(&self, index: usize) -> bool {
        let Some(button) = self.buttons.get(index) else {
            return false;
        };
        if self.pressed_button == Some(index) || self.hovered_button == Some(index) {
            return true;
        }
        match button.action {
            ButtonAction::Play | ButtonAction::TogglePlayPause => {
                self.playback == PlaybackState::Playing
            }
            ButtonAction::Pause => self.playback == PlaybackState::Paused,
            ButtonAction::ToggleShuffle => self.shuffle,
            ButtonAction::TogglePlaylist => self.playlist_visible,
            ButtonAction::ToggleKassette => self.kassette_mode,
            _ => false,
        }
    }

    pub fn play(&mut self) {
        self.set_playback(PlaybackState::Playing);
    }

    pub fn pause(&mut self) {
        self.set_playback(PlaybackState::Paused);
    }

    pub fn stop(&mut self) {
        self.set_playback(PlaybackState::Stopped);
    }

    pub fn playback_state(&self) -> PlaybackState {
        self.playback
    }

    /// Design-размер окна.
    ///
    /// Для главного окна и кассеты — фиксированное полотно PSD. Для плейлиста
    /// высота макета следует за пропорциями окна: ширина окна неизменна, а
    /// высоту пользователь меняет нижней гранью. Благодаря этому масштаб по X
    /// и по Y совпадает, и кнопки/шрифты не расплющиваются в овалы при
    /// растягивании, а растущая высота уходит в список треков (см. `playlist_dy`).
    fn refresh_design_size(&mut self) {
        let base = self
            .kassette
            .as_ref()
            .and_then(|state| state.current_spec().map(|spec| spec.canvas))
            .unwrap_or_else(|| self.kind.design_size());
        self.design_size = base;
        if self.kind != WindowKind::Playlist {
            return;
        }
        let width = self.size.width.max(1) as f32;
        let height = self.size.height.max(1) as f32;
        self.design_size = [
            base[0],
            (base[0] * height / width).clamp(PL_MIN_HEIGHT, PL_MAX_HEIGHT),
        ];
    }

    /// Сдвиг нижнего блока плейлиста относительно базового макета.
    fn playlist_dy(&self) -> f32 {
        self.design_size[1] - PL_BASE_HEIGHT
    }

    /// Верхняя граница неподвижного нижнего блока (кнопки, время).
    fn playlist_footer_top(&self) -> f32 {
        PL_LIST_BOTTOM + self.playlist_dy()
    }

    /// Сколько строк треков полностью помещается между шапкой и нижним блоком.
    fn visible_rows(&self) -> usize {
        if self.kind != WindowKind::Playlist {
            return PL_VISIBLE_ROWS;
        }
        let area = (self.playlist_footer_top() - PL_ROW_RECT[1]).max(PL_ROW_RECT[3]);
        ((area / PL_ROW_RECT[3]).floor() as usize).max(1)
    }

    /// Сдвигает элемент нижнего блока вместе с ним; шапка и список остаются на месте.
    fn layout_rect(&self, rect: [f32; 4]) -> [f32; 4] {
        if self.kind == WindowKind::Playlist && rect[1] >= PL_LIST_BOTTOM {
            [rect[0], rect[1] + self.playlist_dy(), rect[2], rect[3]]
        } else {
            rect
        }
    }

    /// Положение спрайта `balance_lvl` на шкале баланса в ЖК-дисплее.
    ///
    /// Баланс хранится как 0..1 (0.5 — центр), шкала состоит из 9 рисок,
    /// поэтому бегунок всегда стоит строго на одной из них: индекс 0 —
    /// крайний левый, 4 — центр, 8 — крайний правый.
    fn balance_level_rect(&self) -> [f32; 4] {
        let index = balance_level_index(self.display.balance);
        [
            BALANCE_LEVEL_X[index],
            BALANCE_LEVEL_Y,
            BALANCE_LEVEL_SIZE[0],
            BALANCE_LEVEL_SIZE[1],
        ]
    }

    /// Дорожка скролла: начинается под шапкой и тянется до нижнего блока,
    /// т.е. на всю область треков (раньше она обрывалась на 963 design-единице
    /// и бегунок «не доезжал» до конца списка).
    fn scroll_track_rect(&self) -> [f32; 4] {
        if self.kind != WindowKind::Playlist {
            return PL_SCROLL_TRACK;
        }
        let top = PL_SCROLL_TRACK[1];
        let bottom =
            (self.playlist_footer_top() - PL_SCROLL_TRACK_GAP).max(top + PL_ROW_RECT[3]);
        [
            PL_SCROLL_TRACK[0],
            top,
            PL_SCROLL_TRACK[2],
            bottom - top,
        ]
    }

    /// Геометрия бегунка скролла в design-координатах.
    ///
    /// Высота пропорциональна доле видимых строк, положение — текущей
    /// прокрутке, поэтому бегунок соответствует тому, что показано в списке
    /// (раньше он был фиксированного размера 58×422 и прыгал по короткому
    /// отрезку дорожки). Если прокручивать нечего, бегунка нет — остаётся
    /// только жёлоб.
    fn scroll_thumb_rect(&self) -> Option<[f32; 4]> {
        let total = self.playlist_rows.len();
        let visible = self.visible_rows().min(total);
        if total <= visible || total == 0 {
            return None;
        }
        let track = self.scroll_track_rect();
        let ratio = (visible as f32 / total as f32).clamp(0.0, 1.0);
        // Кромки (по PL_SCROLL_THUMB_CAP сверху и снизу) не должны
        // наезжать друг на друга даже при очень длинном списке.
        let min_height = PL_SCROLL_THUMB_MIN_HEIGHT
            .max(PL_SCROLL_THUMB_CAP * 2.0)
            .min(track[3]);
        let height = (track[3] * ratio).clamp(min_height, track[3]);
        let span = (track[3] - height).max(0.0);
        let y = track[1] + (self.display.scroll.clamp(0.0, 1.0) * span).round();
        let width = PL_SCROLL_THUMB_WIDTH.max(track[2]);
        let x = track[0] + (track[2] - width) * 0.5;
        Some([x, y, width, height])
    }

    /// После изменения высоты окна список не должен «уезжать» за нижнюю границу.
    fn clamp_playlist_scroll(&mut self) {
        if self.kind != WindowKind::Playlist {
            return;
        }
        let max_scroll = self.playlist_rows.len().saturating_sub(self.visible_rows());
        if self.playlist_scroll > max_scroll {
            self.playlist_scroll = max_scroll;
        }
        self.sync_scroll_value();
    }

    fn design_point(&self, position: PhysicalPosition<f64>) -> [f32; 2] {
        let width = self.size.width.max(1) as f32;
        let height = self.size.height.max(1) as f32;
        // Дизайн-пространство фиксировано (base_size * DESIGN_SCALE), а окно
        // может быть любого размера — переводим пиксели окна в дизайн-координаты.
        [
            position.x as f32 / width * self.design_size[0],
            position.y as f32 / height * self.design_size[1],
        ]
    }

    fn button_at(&self, point: [f32; 2]) -> Option<usize> {
        self.buttons
            .iter()
            .position(|button| point_in_rect(self.layout_rect(button.rect), point))
    }

    fn control_at(&self, point: [f32; 2]) -> Option<DragTarget> {
        if self.kind != WindowKind::Playlist {
            return None;
        }
        // Прокручивать нечего — бегунка нет, и зона скролла не перехватывает
        // клики, чтобы они доходили до списка/фона.
        self.scroll_thumb_rect()?;
        // Зона захвата скролла шире самой дорожки: 19 design-единиц — это
        // меньше 5 px окна, попасть в такую полоску мышью нереально.
        let track = self.scroll_track_rect();
        let hit = [
            track[0] - PL_SCROLL_HIT_PADDING,
            track[1],
            track[2] + PL_SCROLL_HIT_PADDING * 2.0,
            track[3],
        ];
        if point_in_rect(hit, point) {
            return Some(DragTarget::PlaylistScroll);
        }
        None
    }

    fn update_drag(&mut self, position: PhysicalPosition<f64>) {
        let Some(target) = self.drag else {
            return;
        };
        let point = self.design_point(position);
        match target {
            DragTarget::PlaylistScroll => {
                let Some(thumb) = self.scroll_thumb_rect() else {
                    return;
                };
                let track = self.scroll_track_rect();
                let span = (track[3] - thumb[3]).max(1.0);
                // Бегунок тянется за курсором с сохранением точки захвата,
                // поэтому он не «прыгает» под мышь при начале перетаскивания.
                let value =
                    ((point[1] - self.scroll_grab - track[1]) / span).clamp(0.0, 1.0);
                self.display.scroll = value;
                let max_scroll = self.playlist_rows.len().saturating_sub(self.visible_rows());
                let next = (value * max_scroll as f32).round() as usize;
                if next != self.playlist_scroll {
                    self.playlist_scroll = next;
                    self.rebuild_text();
                }
            }
            DragTarget::PlaylistRow { .. } => {
                let target = self.row_index_for_drag(point);
                if target != self.playlist_drop {
                    self.playlist_drop = target;
                    if let Some(index) = target
                        && self.playlist_selected != [index]
                    {
                        self.playlist_selected = vec![index];
                        self.rebuild_text();
                    }
                }
            }
        }
    }

    /// Индекс строки под курсором (строгая проверка границ списка).
    fn row_at(&self, point: [f32; 2]) -> Option<usize> {
        if self.kind != WindowKind::Playlist || self.playlist_rows.is_empty() {
            return None;
        }
        let rows = self.visible_rows();
        let area = [
            PL_ROW_RECT[0],
            PL_ROW_RECT[1],
            PL_ROW_RECT[2],
            PL_ROW_RECT[3] * rows as f32,
        ];
        if !point_in_rect(area, point) {
            return None;
        }
        let visible = ((point[1] - PL_ROW_RECT[1]) / PL_ROW_RECT[3]).floor() as usize;
        if visible >= rows {
            return None;
        }
        let index = self.playlist_scroll + visible;
        (index < self.playlist_rows.len()).then_some(index)
    }

    /// Индекс строки для перетаскивания: у краёв списка прижимаем к первой/последней.
    fn row_index_for_drag(&self, point: [f32; 2]) -> Option<usize> {
        if self.kind != WindowKind::Playlist || self.playlist_rows.is_empty() {
            return None;
        }
        if point[0] < PL_ROW_RECT[0] || point[0] > PL_ROW_RECT[0] + PL_ROW_RECT[2] {
            return None;
        }
        let rows = self.visible_rows();
        let top = PL_ROW_RECT[1];
        let bottom = top + PL_ROW_RECT[3] * rows as f32;
        let visible = if point[1] < top {
            0
        } else if point[1] >= bottom {
            rows - 1
        } else {
            ((point[1] - top) / PL_ROW_RECT[3]).floor() as usize
        };
        Some((self.playlist_scroll + visible).min(self.playlist_rows.len() - 1))
    }

    /// Публичный хит-тест строки по координатам окна.
    pub fn row_at_position(&self, position: PhysicalPosition<f64>) -> Option<usize> {
        self.row_at(self.design_point(position))
    }

    pub fn pointer_down(&mut self, position: PhysicalPosition<f64>) -> bool {
        let point = self.design_point(position);
        if let Some(index) = self.button_at(point) {
            self.pressed_button = Some(index);
            self.hovered_button = Some(index);
            self.rebuild_sprites();
            return true;
        }
        if let Some(index) = self.row_at(point) {
            self.playlist_selected = vec![index];
            self.drag = Some(DragTarget::PlaylistRow { from: index });
            self.playlist_drop = Some(index);
            self.rebuild_sprites();
            self.rebuild_text();
            return true;
        }
        // Клик по пустому месту плейлиста снимает выделение,
        // но не сбрасывает подсветку играющего трека.
        if self.kind == WindowKind::Playlist && !self.playlist_selected.is_empty() {
            self.playlist_selected.clear();
            self.rebuild_text();
        }
        if let Some(target) = self.control_at(point) {
            if matches!(target, DragTarget::PlaylistScroll)
                && let Some(thumb) = self.scroll_thumb_rect()
            {
                // Запоминаем, за какую точку бегунка взялись (или центрируем
                // его, если кликнули по дорожке мимо бегунка).
                let inside = point[1] >= thumb[1] && point[1] <= thumb[1] + thumb[3];
                self.scroll_grab = if inside {
                    point[1] - thumb[1]
                } else {
                    thumb[3] * 0.5
                };
            }
            self.drag = Some(target);
            self.update_drag(position);
            self.rebuild_sprites();
            return true;
        }
        false
    }

    pub fn pointer_move(&mut self, position: PhysicalPosition<f64>) -> bool {
        if self.drag.is_some() {
            self.update_drag(position);
            self.rebuild_sprites();
            true
        } else {
            // Пересчитываем кнопку под курсором: её «лампочка» загорается при
            // наведении, поэтому смена кнопки требует перерисовки.
            let hovered = self.button_at(self.design_point(position));
            if hovered != self.hovered_button {
                self.hovered_button = hovered;
                self.rebuild_sprites();
                true
            } else {
                false
            }
        }
    }

    /// Действие кнопки, которая сейчас нажата (нужно для автоповтора:
    /// удержание VOL/BALANCE/BASS/TREBLE продолжает менять значение).
    pub fn pressed_action(&self) -> Option<ButtonAction> {
        self.pressed_button
            .and_then(|index| self.buttons.get(index).map(|button| button.action))
    }

    pub fn pointer_up(&mut self) -> Option<ButtonAction> {
        let action = self
            .pressed_button
            .and_then(|index| self.buttons.get(index).map(|button| button.action));
        self.pressed_button = None;
        match self.drag.take() {
            Some(DragTarget::PlaylistRow { from }) => {
                let to = self.playlist_drop.take().unwrap_or(from);
                if to != from {
                    self.row_move = Some((from, to));
                    self.playlist_selected = vec![to];
                } else {
                    self.playlist_selected = vec![from];
                    self.playlist_current = Some(from);
                    // Одиночный клик по строке — запуск трека.
                    self.row_activation = Some(from);
                }
                self.rebuild_sprites();
                self.rebuild_text();
            }
            Some(DragTarget::PlaylistScroll) => {
                // После отпускания бегунок встаёт точно по прокрученным строкам,
                // чтобы его положение совпадало с первой видимой строкой.
                self.sync_scroll_value();
                self.rebuild_sprites();
            }
            None if action.is_some() => self.rebuild_sprites(),
            None => {}
        }
        action
    }

    pub fn pointer_cancel(&mut self) {
        let pressed = self.pressed_button.take().is_some();
        let hovered = self.hovered_button.take().is_some();
        let dragged = self.drag.take();
        if let Some(DragTarget::PlaylistRow { from }) = dragged {
            self.playlist_selected = vec![from];
            self.playlist_drop = None;
            self.rebuild_text();
        }
        if pressed || hovered || dragged.is_some() {
            self.rebuild_sprites();
        }
    }

    fn rebuild_sprites(&mut self) {
        let mut vertices = Vec::with_capacity(MAX_SPRITE_VERTICES);
        let mut draws = Vec::new();
        match self.kind {
            WindowKind::Main => {
                for (cell, digit) in TIME_CELLS.iter().zip(self.display.time_digits()) {
                    push_sprite(
                        &mut draws,
                        &mut vertices,
                        &self.sprites,
                        self.design_size,
                        format!("main_digit_{digit}"),
                        *cell,
                    );
                }
                for (cell, digit) in BITRATE_CELLS
                    .iter()
                    .zip(three_digits(self.display.bitrate_kbps))
                {
                    push_sprite(
                        &mut draws,
                        &mut vertices,
                        &self.sprites,
                        self.design_size,
                        format!("kbps_digit_{digit}"),
                        *cell,
                    );
                }
                for (cell, digit) in SAMPLE_RATE_CELLS
                    .iter()
                    .zip(two_digits(self.display.sample_rate_khz))
                {
                    push_sprite(
                        &mut draws,
                        &mut vertices,
                        &self.sprites,
                        self.design_size,
                        format!("kHz_digit_{digit}"),
                        *cell,
                    );
                }
                // Уровень громкости 1..10 на индикаторе «VOL LVL»: старший
                // разряд показываем только для десятки, иначе он остаётся
                // погашенным, как на настоящем семисегментном индикаторе.
                let volume_level = self.display.volume_level();
                if volume_level >= 10 {
                    push_sprite(
                        &mut draws,
                        &mut vertices,
                        &self.sprites,
                        self.design_size,
                        format!("vol_digit_{}", volume_level / 10),
                        VOL_LEVEL_CELLS[0],
                    );
                }
                push_sprite(
                    &mut draws,
                    &mut vertices,
                    &self.sprites,
                    self.design_size,
                    format!("vol_digit_{}", volume_level % 10),
                    VOL_LEVEL_CELLS[1],
                );
                // Баланс: спрайт `balance_lvl` едет по шкале ЖК-дисплея.
                push_sprite(
                    &mut draws,
                    &mut vertices,
                    &self.sprites,
                    self.design_size,
                    "balance_lvl".to_owned(),
                    self.balance_level_rect(),
                );
                for (column, height) in self.display.spectrum.iter().enumerate() {
                    let height = (*height).round().clamp(0.0, SPECTRUM_ROWS as f32) as usize;
                    for row in 0..height {
                        let x = SPECTRUM_ORIGIN[0] + column as f32 * SPECTRUM_PITCH[0];
                        let y = SPECTRUM_ORIGIN[1]
                            + (SPECTRUM_ROWS - 1 - row) as f32 * SPECTRUM_PITCH[1];
                        push_sprite(
                            &mut draws,
                            &mut vertices,
                            &self.sprites,
                            self.design_size,
                            "main_spec_cell_lit".to_owned(),
                            [x, y, SPECTRUM_CELL[0], SPECTRUM_CELL[1]],
                        );
                    }
                }
                push_vu(
                    &mut draws,
                    &mut vertices,
                    &self.sprites,
                    self.design_size,
                    &VU_LEFT,
                    self.display.vu_left,
                );
                push_vu(
                    &mut draws,
                    &mut vertices,
                    &self.sprites,
                    self.design_size,
                    &VU_RIGHT,
                    self.display.vu_right,
                );
                match self.playback {
                    PlaybackState::Playing => push_sprite(
                        &mut draws,
                        &mut vertices,
                        &self.sprites,
                        self.design_size,
                        "main_ind_play".to_owned(),
                        PLAY_INDICATOR_RECT,
                    ),
                    PlaybackState::Paused => push_sprite(
                        &mut draws,
                        &mut vertices,
                        &self.sprites,
                        self.design_size,
                        "main_ind_pause".to_owned(),
                        PAUSE_INDICATOR_RECT,
                    ),
                    PlaybackState::Stopped => {}
                }
                // Индикатор каналов: подсвечиваем mono/stereo.
                if self.display.channels == 1 {
                    push_sprite(
                        &mut draws,
                        &mut vertices,
                        &self.sprites,
                        self.design_size,
                        "main_mono".to_owned(),
                        MONO_INDICATOR_RECT,
                    );
                } else if self.display.channels >= 2 {
                    push_sprite(
                        &mut draws,
                        &mut vertices,
                        &self.sprites,
                        self.design_size,
                        "main_stereo".to_owned(),
                        STEREO_INDICATOR_RECT,
                    );
                }
            }
            WindowKind::Playlist => {
                // Нет подсветки строки через спрайт pl_row_selected
                // Выбор строки учитывается только при отрисовке текста
                // Три вертикальных среза фона: шапка и низ фиксированы, а
                // середина (область треков) растягивается вместе с окном.
                let base_width = WindowKind::Playlist.design_size()[0];
                let base_height = PL_BASE_HEIGHT;
                let footer_top = self.playlist_footer_top();
                let middle_height = (footer_top - PL_BACKGROUND_TOP).max(1.0);
                push_sprite_uv(
                    &mut draws,
                    &mut vertices,
                    &self.sprites,
                    self.design_size,
                    "pl_background".to_owned(),
                    [0.0, 0.0, base_width, PL_BACKGROUND_TOP],
                    [0.0, 0.0, 1.0, PL_BACKGROUND_TOP / base_height],
                );
                push_sprite_uv(
                    &mut draws,
                    &mut vertices,
                    &self.sprites,
                    self.design_size,
                    "pl_background".to_owned(),
                    [0.0, PL_BACKGROUND_TOP, base_width, middle_height],
                    [
                        0.0,
                        PL_BACKGROUND_TOP / base_height,
                        1.0,
                        PL_LIST_BOTTOM / base_height,
                    ],
                );
                push_sprite_uv(
                    &mut draws,
                    &mut vertices,
                    &self.sprites,
                    self.design_size,
                    "pl_background".to_owned(),
                    [0.0, footer_top, base_width, base_height - PL_LIST_BOTTOM],
                    [0.0, PL_LIST_BOTTOM / base_height, 1.0, 1.0],
                );

                // Жёлоб скролла: тянется от шапки до нижнего блока, поэтому при
                // изменении высоты окна он растягивается, а бегунок едет по нему.
                let track = self.scroll_track_rect();
                push_sprite(
                    &mut draws,
                    &mut vertices,
                    &self.sprites,
                    self.design_size,
                    "pl_scroll_thumb".to_owned(),
                    track,
                );
                // Бегунок — отдельный спрайт-«капсула»: кромки не растягиваются,
                // так что скругления остаются круглыми при любой длине списка.
                if let Some(thumb) = self.scroll_thumb_rect() {
                    push_sprite_vslice(
                        &mut draws,
                        &mut vertices,
                        &self.sprites,
                        self.design_size,
                        "pl_scroll_handle".to_owned(),
                        thumb,
                        PL_SCROLL_THUMB_CAP,
                    );
                }
            }
            WindowKind::Kassette => {
                if let Some(state) = self.kassette.as_ref()
                    && let Some(spec) = state.current_spec()
                {
                    let wheel_1_pivot = [
                        spec.wheel_1_rect[0] + spec.wheel_1_rect[2] * 0.5,
                        spec.wheel_1_rect[1] + spec.wheel_1_rect[3] * 0.5,
                    ];
                    let wheel_2_pivot = [
                        spec.wheel_2_rect[0] + spec.wheel_2_rect[2] * 0.5,
                        spec.wheel_2_rect[1] + spec.wheel_2_rect[3] * 0.5,
                    ];
                    // Катушки лежат ПОД оболочкой: она перекрывает их,
                    // остаются видны только окна.
                    push_sprite_rotated(
                        &mut draws,
                        &mut vertices,
                        &self.sprites,
                        self.design_size,
                        spec.wheel_2.clone(),
                        spec.wheel_2_rect,
                        wheel_2_pivot,
                        state.angle_2,
                    );
                    push_sprite_rotated(
                        &mut draws,
                        &mut vertices,
                        &self.sprites,
                        self.design_size,
                        spec.wheel_1.clone(),
                        spec.wheel_1_rect,
                        wheel_1_pivot,
                        state.angle_1,
                    );
                    push_sprite(
                        &mut draws,
                        &mut vertices,
                        &self.sprites,
                        self.design_size,
                        spec.shell.clone(),
                        [0.0, 0.0, spec.canvas[0], spec.canvas[1]],
                    );
                    if let Some(title) = &spec.title {
                        push_sprite(
                            &mut draws,
                            &mut vertices,
                            &self.sprites,
                            self.design_size,
                            title.texture.clone(),
                            title.draw_rect,
                        );
                    }
                }
            }
        }
        for index in 0..self.buttons.len() {
            let button = self.buttons[index];
            let rect = self.layout_rect(button.rect);
            // «Лампочка» подсветки лежит ПОД кнопкой: свечение видно через
            // отверстие в её центре, поэтому спрайт рисуется до кнопки.
            if self.button_lit(index) {
                let glow = [
                    rect[0] + (rect[2] - BACKLIGHT_SIZE) * 0.5,
                    rect[1] + (rect[3] - BACKLIGHT_SIZE) * 0.5,
                    BACKLIGHT_SIZE,
                    BACKLIGHT_SIZE,
                ];
                push_sprite(
                    &mut draws,
                    &mut vertices,
                    &self.sprites,
                    self.design_size,
                    "backlighting_on".to_owned(),
                    glow,
                );
            }
            if let Some(name) = self.button_texture(index) {
                // Рисуем спрайт кнопки, отцентрированный внутри зоны rect на
                // фоне. rect задаёт зону кнопки (из PSD), спрайт рисуется по
                // центру этой зоны с натуральным размером — без растяжения в
                // овал и без привязки к левому верхнему углу.
                let draw_rect = if let Some(sprite) = self.sprites.get(name) {
                    let [tw, th] = sprite.size;
                    if tw > 0 && th > 0 {
                        let tex_aspect = tw as f32 / th as f32;
                        let rect_aspect = rect[2] / rect[3];
                        if (tex_aspect - rect_aspect).abs() > 0.001 {
                            if tex_aspect > rect_aspect {
                                // Спрайт шире зоны — ограничиваем по ширине,
                                // центрируем по высоте.
                                let h = rect[2] / tex_aspect;
                                let y = rect[1] + (rect[3] - h) * 0.5;
                                [rect[0], y, rect[2], h]
                            } else {
                                // Спрайт выше зоны — ограничиваем по высоте,
                                // центрируем по ширине.
                                let w = rect[3] * tex_aspect;
                                let x = rect[0] + (rect[2] - w) * 0.5;
                                [x, rect[1], w, rect[3]]
                            }
                        } else {
                            rect
                        }
                    } else {
                        rect
                    }
                } else {
                    rect
                };
                push_sprite(
                    &mut draws,
                    &mut vertices,
                    &self.sprites,
                    self.design_size,
                    name.to_owned(),
                    draw_rect,
                );
            }
        }
        self.sprite_vertices = vertices.len() as u32;
        self.sprite_draws = draws;
        if vertices.is_empty() {
            return;
        }
        let mut data = Vec::with_capacity(vertices.len() * 16);
        for vertex in vertices {
            for value in vertex {
                data.extend_from_slice(&value.to_le_bytes());
            }
        }
        self.queue.write_buffer(&self.sprite_buffer, 0, &data);
    }

    fn rebuild_ticker(&mut self) {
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

    fn rebuild_text(&mut self) {
        let width = self.text_layer.width;
        let height = self.text_layer.height;
        self.text_layer.pixels.fill(0);
        self.text_dirty = false;
        let playlist_visible_rows = self.visible_rows();
        let playlist_time_panel = self.layout_rect(PL_TIME_PANEL);
        let Some(font) = self.font.as_ref() else {
            return;
        };
        let sy = height.max(1) as f32 / self.design_size[1];
        let sx = width.max(1) as f32 / self.design_size[0];
        let pixels = &mut self.text_layer.pixels;
        let mut draw = |font: &Font,
                        text: &str,
                        rect: [f32; 4],
                        font_design: f32,
                        align: TextAlign,
                        color: [u8; 4]| {
            let rect = [rect[0] * sx, rect[1] * sy, rect[2] * sx, rect[3] * sy];
            draw_text_block(
                pixels,
                width,
                height,
                font,
                text,
                rect,
                (font_design * sy).max(1.0),
                align,
                color,
                Some(rect),
            );
        };

        match self.kind {
            WindowKind::Main => {
                if !self.display.format.is_empty() {
                    draw(
                        font,
                        &self.display.format,
                        FORMAT_PANEL_RECT,
                        FORMAT_FONT,
                        TextAlign::Center,
                        TEXT_COLOR,
                    );
                }
            }
            WindowKind::Playlist => {
                for visible in 0..playlist_visible_rows {
                    let index = self.playlist_scroll + visible;
                    let Some(row) = self.playlist_rows.get(index) else {
                        break;
                    };
                    let y = PL_ROW_RECT[1] + visible as f32 * PL_ROW_RECT[3];
                    let selected = self.playlist_selected.contains(&index)
                        || self.playlist_current == Some(index);
                    let color = if selected {
                        TEXT_COLOR_SELECTED
                    } else {
                        TEXT_COLOR
                    };
                    draw(
                        font,
                        &row.title,
                        [
                            PL_TITLE_LEFT,
                            y,
                            PL_TITLE_RIGHT - PL_TITLE_LEFT,
                            PL_ROW_RECT[3],
                        ],
                        PL_ROW_FONT,
                        TextAlign::Left,
                        color,
                    );
                    let time = format_duration(row.duration_secs);
                    draw(
                        font,
                        &time,
                        [PL_TIME_RIGHT - 420.0, y, 420.0, PL_ROW_RECT[3]],
                        PL_TIME_FONT,
                        TextAlign::Right,
                        color,
                    );
                }
                if !self.playlist_rows.is_empty() {
                    let total = format!(
                        "{} TRACKS   {}",
                        self.playlist_rows.len(),
                        format_duration(self.playlist_total_secs)
                    );
                    draw(
                        font,
                        &total,
                        playlist_time_panel,
                        PL_TOTAL_FONT,
                        TextAlign::Center,
                        TEXT_COLOR,
                    );
                }
            }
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
                        let font_design = px / sy.max(0.001);
                        draw(
                            label_font,
                            &text,
                            rect,
                            font_design,
                            TextAlign::Center,
                            KASSETTE_TITLE_COLOR,
                        );
                    }
                }
            }
        }

        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.text_layer._texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &self.text_layer.pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4 * width),
                rows_per_image: Some(height),
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
    }

    pub fn render(&mut self) -> Result<(), RenderError> {
        if self.text_dirty {
            self.rebuild_text();
        }
        let output = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(texture)
            | wgpu::CurrentSurfaceTexture::Suboptimal(texture) => texture,
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                return Ok(());
            }
            wgpu::CurrentSurfaceTexture::Outdated => return Err(RenderError::Outdated),
            wgpu::CurrentSurfaceTexture::Lost => return Err(RenderError::Lost),
            wgpu::CurrentSurfaceTexture::Validation => return Err(RenderError::Validation),
        };
        let view = output
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("frame encoder"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("background pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        // Прозрачный старт кадра: там, где у фонового спрайта
                        // альфа = 0 (скругленные уголки), проявится стол/окна за ним.
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.0,
                            g: 0.0,
                            b: 0.0,
                            a: 0.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            // У плейлиста фон собирается из трёх sprite-срезов (см. rebuild_sprites),
            // поэтому общий полноэкранный фон здесь не рисуем.
            if self.kind != WindowKind::Playlist {
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, &self.bind_group, &[]);
                pass.draw(0..3, 0..1);
            }
            if self.sprite_vertices > 0 {
                pass.set_pipeline(&self.sprite_pipeline);
                pass.set_vertex_buffer(0, self.sprite_buffer.slice(..));
                for draw in &self.sprite_draws {
                    if let Some(sprite) = self.sprites.get(&draw.name) {
                        pass.set_bind_group(0, &sprite.bind_group, &[]);
                        pass.draw(draw.start..draw.start + draw.count, 0..1);
                    }
                }
            }
            if self.ticker_vertices > 0 {
                pass.set_pipeline(&self.ticker_pipeline);
                pass.set_vertex_buffer(0, self.ticker_buffer.slice(..));
                pass.draw(0..self.ticker_vertices, 0..1);
            }
            if self.text_vertices > 0 && self.font.is_some() {
                pass.set_pipeline(&self.text_pipeline);
                pass.set_bind_group(0, &self.text_layer.bind_group, &[]);
                pass.set_vertex_buffer(0, self.text_buffer.slice(..));
                pass.draw(0..self.text_vertices, 0..1);
            }
        }
        self.queue.submit(Some(encoder.finish()));
        self.queue.present(output);
        Ok(())
    }

    pub fn size(&self) -> PhysicalSize<u32> {
        self.size
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_level_covers_zero_to_ten() {
        let mut display = DisplayState::new();
        for level in 0..=10u8 {
            display.volume = f32::from(level) / 10.0;
            assert_eq!(display.volume_level(), level, "volume {}", display.volume);
        }
        // Границы диапазона не должны вылезать за 0..10 даже при мусоре
        // в значении (например, после загрузки сохранённых настроек).
        display.volume = -1.0;
        assert_eq!(display.volume_level(), 0);
        display.volume = 2.0;
        assert_eq!(display.volume_level(), 10);
    }

    #[test]
    fn volume_steps_snap_to_digit_grid() {
        assert_eq!(stepped_volume(0.7, 0.1), 0.8);
        assert_eq!(stepped_volume(0.7, -0.1), 0.6);
        // Упор в границы: лишние шаги не накапливаются.
        assert_eq!(stepped_volume(0.0, -0.1), 0.0);
        assert_eq!(stepped_volume(1.0, 0.1), 1.0);

        // Десять шагов вверх и вниз возвращают ровно в исходное состояние,
        // хотя 0.1 в float не представимо точно.
        let mut volume = 0.0;
        for _ in 0..10 {
            volume = stepped_volume(volume, 0.1);
            assert_eq!(volume, (volume * 10.0).round() / 10.0, "volume {volume}");
        }
        assert_eq!(volume, 1.0);
        for _ in 0..10 {
            volume = stepped_volume(volume, -0.1);
        }
        assert_eq!(volume, 0.0);
    }

    #[test]
    fn balance_steps_land_on_each_scale_tick() {
        let mut balance = 0.5;
        for step in 5..=8u8 {
            balance = stepped_balance(balance, 0.125);
            assert_eq!(balance_level_index(balance), usize::from(step));
        }
        assert_eq!(balance, 1.0);
        for step in (0..=7u8).rev() {
            balance = stepped_balance(balance, -0.125);
            assert_eq!(balance_level_index(balance), usize::from(step));
        }
        assert_eq!(balance, 0.0);
        // Дальше левого края шкала не уезжает.
        assert_eq!(stepped_balance(0.0, -0.125), 0.0);
        assert_eq!(stepped_balance(1.0, 0.125), 1.0);
    }

    #[test]
    fn balance_level_index_uses_all_nine_ticks() {
        for index in 0..BALANCE_LEVEL_X.len() {
            let balance = index as f32 / 8.0;
            assert_eq!(balance_level_index(balance), index);
        }
        // Центр шкалы — пятая риска (bbox спрайта из PSD).
        assert_eq!(BALANCE_LEVEL_X[balance_level_index(0.5)], 1892.0);
        // Значения между рисками притягиваются к ближайшей, а не «висят» между.
        assert_eq!(balance_level_index(0.175), 1);
        assert_eq!(balance_level_index(0.56), 4);
        assert_eq!(balance_level_index(1.5), BALANCE_LEVEL_X.len() - 1);
    }
}
