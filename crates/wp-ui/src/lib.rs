use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result};
use fontdue::{Font, FontSettings};
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::window::Window;
use wp_core::WindowKind;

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
    return textureSample(background, background_sampler, input.uv);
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

const VU_DIAL_RECT: [f32; 4] = [2162.0, 209.0, 648.0, 522.0];
const VU_NEEDLE_RECT: [f32; 4] = [2246.0, 386.0, 264.0, 296.0];
const VU_MECHANISM_RECT: [f32; 4] = [2229.0, 587.0, 504.0, 150.0];
const VU_PIVOT: [f32; 2] = [2484.5, 690.0];
/// Полный ход стрелки VU: от −20 дБ (покой) до +5 дБ.
const VU_SWEEP_RADIANS: f32 = 82.0 * std::f32::consts::PI / 180.0;
const PLAY_INDICATOR_RECT: [f32; 4] = [88.0, 259.0, 86.0, 98.0];
const PAUSE_INDICATOR_RECT: [f32; 4] = [88.0, 360.0, 84.0, 83.0];
const MONO_INDICATOR_RECT: [f32; 4] = [103.0, 496.0, 231.0, 71.0];
const STEREO_INDICATOR_RECT: [f32; 4] = [398.0, 495.0, 251.0, 69.0];
/// Панель формата в главном окне (пустая в фоне).
const FORMAT_PANEL_RECT: [f32; 4] = [674.0, 483.0, 224.0, 91.0];
const TICKER_CELLS: usize = 20;
const TICKER_CELL_COLS: usize = 5;
const TICKER_DOT_W: f32 = 5.0;
const TICKER_DOT_H: f32 = 7.0;
const MAX_TICKER_VERTICES: usize = TICKER_CELLS * TICKER_CELL_COLS * 7 * 6;
const MAX_SPRITE_VERTICES: usize = 640 * 6;

/// Строка плейлиста.
const PL_ROW_RECT: [f32; 4] = [109.0, 333.0, 2291.0, 155.0];
/// Высота одной строки плейлиста (высота области для одной строки).
const PL_VISIBLE_ROWS: usize = 14;
const PL_TITLE_LEFT: f32 = 170.0;
const PL_TITLE_RIGHT: f32 = 2210.0;
const PL_TIME_RIGHT: f32 = 2360.0;
const PL_TIME_PANEL: [f32; 4] = [1423.0, 2600.0, 736.0, 120.0];
const PL_ROW_FONT: f32 = 62.0;
const PL_TIME_FONT: f32 = 58.0;
const PL_TOTAL_FONT: f32 = 64.0;
const FORMAT_FONT: f32 = 56.0;
/// Цвет текста из скина.
const TEXT_COLOR: [u8; 4] = [250, 137, 3, 255];
const TEXT_COLOR_SELECTED: [u8; 4] = [255, 226, 170, 255];

const TIME_CELLS: [[f32; 4]; 5] = [
    [217.0, 263.0, 100.0, 180.0],
    [403.0, 261.0, 100.0, 179.0],
    [526.0, 261.0, 100.0, 180.0],
    [708.0, 263.0, 100.0, 180.0],
    [823.0, 263.0, 100.0, 180.0],
];
const BITRATE_CELLS: [[f32; 4]; 3] = [
    [1157.0, 421.0, 40.0, 70.0],
    [1202.0, 421.0, 40.0, 70.0],
    [1246.0, 421.0, 40.0, 70.0],
];
const SAMPLE_RATE_CELLS: [[f32; 4]; 2] = [[1640.0, 419.0, 40.0, 70.0], [1685.0, 419.0, 40.0, 70.0]];
const SPECTRUM_COLS: usize = 10;
const SPECTRUM_ROWS: usize = 7;
const EQ_BAND_COUNT: usize = 10;
const SPECTRUM_ORIGIN: [f32; 2] = [138.0, 603.0];
const SPECTRUM_CELL: [f32; 2] = [57.0, 16.0];
const SPECTRUM_PITCH: [f32; 2] = [76.0, 25.0];
const SPECTRUM_FFT_SIZE: usize = 2048;
const SPECTRUM_DB_MIN: f32 = -60.0;
const SPECTRUM_DB_MAX: f32 = 0.0;
const SPECTRUM_DECAY: f32 = 0.5;
const SPECTRUM_DECAY_FACTOR: f32 = 0.85;
/// IIR smoothing attack: быстрое следование вверх.
/// Чем ниже коэффициент, тем быстрее стрелка откликается на рост сигнала.
const VU_ATTACK: f32 = 0.1;
/// IIR smoothing release: падение стрелки. Чем выше коэффициент, тем медленнее.
const VU_RELEASE: f32 = 0.5;
#[derive(Clone, Copy)]
struct SliderSpec {
    track: [f32; 4],
    thumb_size: [f32; 2],
    thumb_y: f32,
    track_name: &'static str,
    thumb_name: &'static str,
    fill: bool,
    fill_from_center: bool,
}

const SEEK_SLIDER: SliderSpec = SliderSpec {
    track: [110.0, 854.0, 1886.0, 41.0],
    thumb_size: [84.0, 84.0],
    thumb_y: 832.0,
    track_name: "main_posbar_track",
    thumb_name: "main_posbar_thumb",
    fill: true,
    fill_from_center: false,
};
const VOLUME_SLIDER: SliderSpec = SliderSpec {
    track: [2197.0, 1024.0, 381.0, 34.0],
    thumb_size: [71.0, 69.0],
    thumb_y: 1008.0,
    track_name: "main_slider_volume_track",
    thumb_name: "main_slider_volume_thumb",
    fill: true,
    fill_from_center: false,
};
const BALANCE_SLIDER: SliderSpec = SliderSpec {
    track: [2198.0, 1171.0, 380.0, 34.0],
    thumb_size: [71.0, 69.0],
    thumb_y: 1156.0,
    track_name: "main_slider_balance_track",
    thumb_name: "main_slider_balance_thumb",
    fill: true,
    fill_from_center: true,
};

#[derive(Clone, Copy)]
struct VerticalKnobSpec {
    track: [f32; 4],
    knob_size: [f32; 2],
    track_name: &'static str,
    knob_name: &'static str,
}

const EQ_KNOB_SIZE: [f32; 2] = [80.0, 82.0];
const EQ_PREAMP: VerticalKnobSpec = VerticalKnobSpec {
    track: [220.0, 388.0, 25.0, 407.0],
    knob_size: EQ_KNOB_SIZE,
    track_name: "eq_preamp_track",
    knob_name: "eq_preamp_knob",
};
const EQ_BANDS: [VerticalKnobSpec; EQ_BAND_COUNT] = [
    VerticalKnobSpec {
        track: [863.0, 389.0, 25.0, 407.0],
        knob_size: EQ_KNOB_SIZE,
        track_name: "eq_slider_track",
        knob_name: "eq_slider_knob",
    },
    VerticalKnobSpec {
        track: [1078.0, 390.0, 25.0, 407.0],
        knob_size: EQ_KNOB_SIZE,
        track_name: "eq_slider_track",
        knob_name: "eq_slider_knob",
    },
    VerticalKnobSpec {
        track: [1279.0, 388.0, 25.0, 407.0],
        knob_size: EQ_KNOB_SIZE,
        track_name: "eq_slider_track",
        knob_name: "eq_slider_knob",
    },
    VerticalKnobSpec {
        track: [1470.0, 389.0, 25.0, 407.0],
        knob_size: EQ_KNOB_SIZE,
        track_name: "eq_slider_track",
        knob_name: "eq_slider_knob",
    },
    VerticalKnobSpec {
        track: [1661.0, 389.0, 25.0, 407.0],
        knob_size: EQ_KNOB_SIZE,
        track_name: "eq_slider_track",
        knob_name: "eq_slider_knob",
    },
    VerticalKnobSpec {
        track: [1855.0, 389.0, 25.0, 407.0],
        knob_size: EQ_KNOB_SIZE,
        track_name: "eq_slider_track",
        knob_name: "eq_slider_knob",
    },
    VerticalKnobSpec {
        track: [2049.0, 389.0, 25.0, 407.0],
        knob_size: EQ_KNOB_SIZE,
        track_name: "eq_slider_track",
        knob_name: "eq_slider_knob",
    },
    VerticalKnobSpec {
        track: [2245.0, 390.0, 25.0, 407.0],
        knob_size: EQ_KNOB_SIZE,
        track_name: "eq_slider_track",
        knob_name: "eq_slider_knob",
    },
    VerticalKnobSpec {
        track: [2439.0, 389.0, 25.0, 407.0],
        knob_size: EQ_KNOB_SIZE,
        track_name: "eq_slider_track",
        knob_name: "eq_slider_knob",
    },
    VerticalKnobSpec {
        track: [2644.0, 389.0, 25.0, 407.0],
        knob_size: EQ_KNOB_SIZE,
        track_name: "eq_slider_track",
        knob_name: "eq_slider_knob",
    },
];
const PL_SCROLL_TRACK: [f32; 4] = [2454.0, 285.0, 116.0, 2253.0];
const PL_SCROLL_THUMB_SIZE: [f32; 2] = [58.0, 422.0];
const RESIZE_CORNER_SIZE: f32 = 112.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonAction {
    Minimize,
    Close,
    Play,
    Pause,
    Stop,
    Previous,
    Next,
    Eject,
    Shuffle,
    Repeat,
    ToggleEqualizer,
    TogglePlaylist,
    EqOn,
    EqAuto,
    EqPresets,
    PlAdd,
    PlRemove,
    PlSelect,
    PlMisc,
    PlShade,
    PlListOptions,
    Settings,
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

const MAIN_BUTTONS: [ButtonSpec; 13] = [
    ButtonSpec {
        rect: [128.0, 1025.0, 268.0, 151.0],
        normal: "main_btn_prev",
        hover: "main_btn_prev_hover",
        pressed: "main_btn_prev_pressed",
        action: ButtonAction::Previous,
    },
    ButtonSpec {
        rect: [459.0, 1025.0, 298.0, 151.0],
        normal: "main_btn_play",
        hover: "main_btn_play_hover",
        pressed: "main_btn_play_pressed",
        action: ButtonAction::Play,
    },
    ButtonSpec {
        rect: [815.0, 1025.0, 243.0, 153.0],
        normal: "main_btn_pause",
        hover: "main_btn_pause_hover",
        pressed: "main_btn_pause_pressed",
        action: ButtonAction::Pause,
    },
    ButtonSpec {
        rect: [1115.0, 1026.0, 251.0, 152.0],
        normal: "main_btn_stop",
        hover: "main_btn_stop_hover",
        pressed: "main_btn_stop_pressed",
        action: ButtonAction::Stop,
    },
    ButtonSpec {
        rect: [1427.0, 1022.0, 264.0, 156.0],
        normal: "main_btn_next",
        hover: "main_btn_next_hover",
        pressed: "main_btn_next_pressed",
        action: ButtonAction::Next,
    },
    ButtonSpec {
        rect: [1784.0, 1024.0, 212.0, 154.0],
        normal: "main_btn_eject",
        hover: "main_btn_eject_hover",
        pressed: "main_btn_eject_hover_pressed",
        action: ButtonAction::Eject,
    },
    ButtonSpec {
        rect: [1097.0, 615.0, 332.0, 86.0],
        normal: "main_btn_shuffle",
        hover: "main_btn_shuffle_hover",
        pressed: "main_btn_shuffle_pressed",
        action: ButtonAction::Shuffle,
    },
    ButtonSpec {
        rect: [1559.0, 617.0, 337.0, 86.0],
        normal: "main_btn_repeat",
        hover: "main_btn_repeat_hover",
        pressed: "main_btn_repeat_pressed",
        action: ButtonAction::Repeat,
    },
    ButtonSpec {
        rect: [2873.0, 730.0, 93.0, 72.0],
        normal: "main_btn_eq",
        hover: "main_btn_eq",
        pressed: "main_btn_eq_pressed",
        action: ButtonAction::ToggleEqualizer,
    },
    ButtonSpec {
        rect: [2768.0, 993.0, 125.0, 204.0],
        normal: "main_btn_playlist",
        hover: "main_btn_playlist",
        pressed: "main_btn_playlist_pressed",
        action: ButtonAction::TogglePlaylist,
    },
    ButtonSpec {
        rect: [2697.0, 44.0, 74.0, 76.0],
        normal: "main_btn_minimize",
        hover: "main_btn_minimize",
        pressed: "main_btn_minimize_pressed",
        action: ButtonAction::Minimize,
    },
    ButtonSpec {
        rect: [2808.0, 44.0, 76.0, 73.0],
        normal: "main_btn_close",
        hover: "main_btn_close",
        pressed: "main_btn_close_pressed",
        action: ButtonAction::Close,
    },
    ButtonSpec {
        rect: [218.0, 16.0, 185.0, 119.0],
        normal: "setting",
        hover: "setting",
        pressed: "setting_pressed",
        action: ButtonAction::Settings,
    },
];

const EQ_BUTTONS: [ButtonSpec; 5] = [
    ButtonSpec {
        rect: [134.0, 203.0, 192.0, 82.0],
        normal: "eq_btn_on_off",
        hover: "eq_btn_on",
        pressed: "eq_btn_on_pressed",
        action: ButtonAction::EqOn,
    },
    ButtonSpec {
        rect: [432.0, 204.0, 208.0, 80.0],
        normal: "eq_btn_auto_off",
        hover: "eq_btn_auto",
        pressed: "eq_btn_auto_pressed",
        action: ButtonAction::EqAuto,
    },
    ButtonSpec {
        rect: [2518.0, 201.0, 316.0, 84.0],
        normal: "eq_btn_presets_off",
        hover: "eq_btn_presets",
        pressed: "eq_btn_presets_pressed",
        action: ButtonAction::EqPresets,
    },
    ButtonSpec {
        rect: [2675.0, 41.0, 75.0, 74.0],
        normal: "eq_btn_minimize",
        hover: "eq_btn_minimize",
        pressed: "eq_btn_minimize_pressed",
        action: ButtonAction::Minimize,
    },
    ButtonSpec {
        rect: [2783.0, 40.0, 79.0, 75.0],
        normal: "eq_btn_close",
        hover: "eq_btn_close",
        pressed: "eq_btn_close_pressed",
        action: ButtonAction::Close,
    },
];

const PLAYLIST_BUTTONS: [ButtonSpec; 13] = [
    ButtonSpec {
        rect: [153.0, 2644.0, 207.0, 143.0],
        normal: "pl_btn_add",
        hover: "pl_btn_add",
        pressed: "pl_btn_add_pressed",
        action: ButtonAction::PlAdd,
    },
    ButtonSpec {
        rect: [457.0, 2644.0, 211.0, 142.0],
        normal: "pl_btn_rem",
        hover: "pl_btn_rem",
        pressed: "pl_btn_rem_pressed",
        action: ButtonAction::PlRemove,
    },
    ButtonSpec {
        rect: [767.0, 2644.0, 208.0, 143.0],
        normal: "pl_btn_sel",
        hover: "pl_btn_sel",
        pressed: "pl_btn_sel_pressed",
        action: ButtonAction::PlSelect,
    },
    ButtonSpec {
        rect: [1074.0, 2644.0, 212.0, 144.0],
        normal: "pl_btn_misc",
        hover: "pl_btn_misc",
        pressed: "pl_btn_misc_pressed",
        action: ButtonAction::PlMisc,
    },
    ButtonSpec {
        rect: [2091.0, 60.0, 118.0, 100.0],
        normal: "pl_btn_shade",
        hover: "pl_btn_shade",
        pressed: "pl_btn_shade_pressed",
        action: ButtonAction::PlShade,
    },
    ButtonSpec {
        rect: [1910.0, 61.0, 121.0, 98.0],
        normal: "pl_btn_minimize",
        hover: "pl_btn_minimize",
        pressed: "pl_btn_minimize_pressed",
        action: ButtonAction::Minimize,
    },
    ButtonSpec {
        rect: [2276.0, 59.0, 103.0, 102.0],
        normal: "pl_btn_close",
        hover: "pl_btn_close",
        pressed: "pl_btn_close_pressed",
        action: ButtonAction::Close,
    },
    ButtonSpec {
        rect: [1457.0, 2766.0, 115.0, 104.0],
        normal: "pl_btn_mini_prev",
        hover: "pl_btn_mini_prev",
        pressed: "pl_btn_mini_prev_pressed",
        action: ButtonAction::Previous,
    },
    ButtonSpec {
        rect: [1598.0, 2766.0, 115.0, 103.0],
        normal: "pl_btn_mini_play",
        hover: "pl_btn_mini_play",
        pressed: "pl_btn_mini_play_pressed",
        action: ButtonAction::Play,
    },
    ButtonSpec {
        rect: [1741.0, 2766.0, 113.0, 104.0],
        normal: "pl_btn_mini_pause",
        hover: "pl_btn_mini_pause",
        pressed: "pl_btn_mini_pause_pressed",
        action: ButtonAction::Pause,
    },
    ButtonSpec {
        rect: [1882.0, 2766.0, 115.0, 105.0],
        normal: "pl_btn_mini_stop",
        hover: "pl_btn_mini_stop",
        pressed: "pl_btn_mini_stop_pressed",
        action: ButtonAction::Stop,
    },
    ButtonSpec {
        rect: [2023.0, 2766.0, 113.0, 105.0],
        normal: "pl_btn_mini_next",
        hover: "pl_btn_mini_next",
        pressed: "pl_btn_mini_next_pressed",
        action: ButtonAction::Next,
    },
    ButtonSpec {
        rect: [2256.0, 2626.0, 223.0, 224.0],
        normal: "pl_btn_listopts",
        hover: "pl_btn_listopts",
        pressed: "pl_btn_listopts_pressed",
        action: ButtonAction::PlListOptions,
    },
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum SliderKind {
    Seek,
    Volume,
    Balance,
}

impl SliderKind {
    fn spec(self) -> &'static SliderSpec {
        match self {
            Self::Seek => &SEEK_SLIDER,
            Self::Volume => &VOLUME_SLIDER,
            Self::Balance => &BALANCE_SLIDER,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DragTarget {
    Slider(SliderKind),
    EqPreamp,
    EqBand(usize),
    PlaylistScroll,
    PlaylistRow { from: usize },
}
const TICKER_COL_X: [f32; 100] = [
    989.0, 997.0, 1005.0, 1014.0, 1022.0, 1041.0, 1049.0, 1057.0, 1066.0, 1074.0, 1092.0, 1101.0,
    1109.0, 1118.0, 1126.0, 1145.0, 1153.0, 1161.0, 1170.0, 1178.0, 1196.0, 1204.0, 1213.0, 1221.0,
    1230.0, 1248.0, 1256.0, 1264.0, 1273.0, 1281.0, 1300.0, 1308.0, 1317.0, 1325.0, 1333.0, 1352.0,
    1360.0, 1369.0, 1377.0, 1385.0, 1403.0, 1412.0, 1420.0, 1428.0, 1437.0, 1455.0, 1464.0, 1472.0,
    1480.0, 1489.0, 1508.0, 1516.0, 1524.0, 1532.0, 1541.0, 1559.0, 1568.0, 1576.0, 1584.0, 1593.0,
    1611.0, 1619.0, 1627.0, 1636.0, 1644.0, 1663.0, 1671.0, 1679.0, 1688.0, 1696.0, 1715.0, 1723.0,
    1731.0, 1739.0, 1748.0, 1767.0, 1775.0, 1783.0, 1791.0, 1800.0, 1817.0, 1825.0, 1834.0, 1842.0,
    1850.0, 1869.0, 1877.0, 1885.0, 1894.0, 1902.0, 1921.0, 1929.0, 1937.0, 1946.0, 1954.0, 1973.0,
    1981.0, 1989.0, 1998.0, 2006.0,
];
const TICKER_ROW_Y: [f32; 7] = [235.0, 246.0, 256.0, 267.0, 278.0, 288.0, 299.0];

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
                    let x = TICKER_COL_X[cell * TICKER_CELL_COLS + col];
                    let y = TICKER_ROW_Y[row];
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
    preamp: f32,
    bands: [f32; EQ_BAND_COUNT],
    scroll: f32,
    vu: f32,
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
            preamp: 0.5,
            bands: [0.5; EQ_BAND_COUNT],
            scroll: 0.0,
            vu: 0.0,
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
}

fn button_specs(kind: WindowKind) -> &'static [ButtonSpec] {
    match kind {
        WindowKind::Main => &MAIN_BUTTONS,
        WindowKind::Equalizer => &EQ_BUTTONS,
        WindowKind::Playlist => &PLAYLIST_BUTTONS,
    }
}

fn point_in_rect(rect: [f32; 4], point: [f32; 2]) -> bool {
    point[0] >= rect[0]
        && point[0] <= rect[0] + rect[2]
        && point[1] >= rect[1]
        && point[1] <= rect[1] + rect[3]
}

fn eq_hit_rect(spec: &VerticalKnobSpec) -> [f32; 4] {
    let x = spec.track[0] + ((spec.track[2] - spec.knob_size[0]) * 0.5).floor();
    [x, spec.track[1], spec.knob_size[0], spec.track[3]]
}

fn vertical_value(spec: &VerticalKnobSpec, y: f32) -> f32 {
    let span = (spec.track[3] - spec.knob_size[1]).max(1.0);
    (1.0 - (y - spec.track[1] - spec.knob_size[1] * 0.5) / span).clamp(0.0, 1.0)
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
        // Мгновенная атака, плавный спад (multiplicative decay factor как в Референс).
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

fn push_slider(
    draws: &mut Vec<SpriteDraw>,
    vertices: &mut Vec<[f32; 4]>,
    sprites: &HashMap<String, SpriteTexture>,
    design: [f32; 2],
    spec: &SliderSpec,
    value: f32,
) {
    let value = value.clamp(0.0, 1.0);
    let track = spec.track;
    let thumb_size = spec.thumb_size;
    let span = (track[2] - thumb_size[0]).max(1.0);
    let thumb_x = track[0] + (value * span).round();
    let thumb_rect = [thumb_x, spec.thumb_y, thumb_size[0], thumb_size[1]];

    if spec.fill {
        let thumb_center = thumb_x + thumb_size[0] * 0.5;
        if spec.fill_from_center {
            let center = track[0] + track[2] * 0.5;
            let left = thumb_center
                .min(center)
                .clamp(track[0], track[0] + track[2]);
            let right = thumb_center
                .max(center)
                .clamp(track[0], track[0] + track[2]);
            if right - left >= 1.0 {
                push_sprite_uv(
                    draws,
                    vertices,
                    sprites,
                    design,
                    spec.track_name.to_owned(),
                    [left, track[1], right - left, track[3]],
                    [
                        (left - track[0]) / track[2],
                        0.0,
                        (right - track[0]) / track[2],
                        1.0,
                    ],
                );
            }
        } else {
            let limit = (thumb_center - track[0]).clamp(0.0, track[2]);
            let fraction = limit / track[2];
            if fraction > 0.0 {
                let fill = [track[0], track[1], track[2] * fraction, track[3]];
                push_sprite_uv(
                    draws,
                    vertices,
                    sprites,
                    design,
                    spec.track_name.to_owned(),
                    fill,
                    [0.0, 0.0, fraction, 1.0],
                );
            }
        }
    } else {
        push_sprite(
            draws,
            vertices,
            sprites,
            design,
            spec.track_name.to_owned(),
            track,
        );
    }

    push_sprite(
        draws,
        vertices,
        sprites,
        design,
        spec.thumb_name.to_owned(),
        thumb_rect,
    );
}

fn push_vertical_knob(
    draws: &mut Vec<SpriteDraw>,
    vertices: &mut Vec<[f32; 4]>,
    sprites: &HashMap<String, SpriteTexture>,
    design: [f32; 2],
    spec: &VerticalKnobSpec,
    value: f32,
) {
    let value = value.clamp(0.0, 1.0);
    let track = spec.track;
    let knob_size = spec.knob_size;
    let span = (track[3] - knob_size[1]).max(1.0);
    let knob_y = track[1] + ((1.0 - value) * span).round();
    let knob_x = track[0] + ((track[2] - knob_size[0]) * 0.5).floor();
    let center = track[1] + track[3] * 0.5;
    let knob_center = knob_y + knob_size[1] * 0.5;
    let fill_top = knob_center.min(center).clamp(track[1], track[1] + track[3]);
    let fill_bottom = knob_center.max(center).clamp(track[1], track[1] + track[3]);
    if fill_bottom - fill_top >= 1.0 {
        push_sprite_uv(
            draws,
            vertices,
            sprites,
            design,
            spec.track_name.to_owned(),
            [track[0], fill_top, track[2], fill_bottom - fill_top],
            [
                0.0,
                (fill_top - track[1]) / track[3],
                1.0,
                (fill_bottom - track[1]) / track[3],
            ],
        );
    }
    push_sprite(
        draws,
        vertices,
        sprites,
        design,
        spec.knob_name.to_owned(),
        [knob_x, knob_y, knob_size[0], knob_size[1]],
    );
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

fn load_ui_font() -> Option<Font> {
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".to_owned());
    let candidates = [
        "bahnschrift.ttf",
        "segoeui.ttf",
        "arial.ttf",
        "tahoma.ttf",
        "verdana.ttf",
    ];
    for name in candidates {
        let path = Path::new(&windir).join("Fonts").join(name);
        if let Ok(bytes) = std::fs::read(&path)
            && let Ok(font) = Font::from_bytes(bytes, FontSettings::default())
        {
            log::info!("text font: {}", path.display());
            return Some(font);
        }
    }
    log::warn!("no TTF font found, text overlay disabled");
    None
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
    drag: Option<DragTarget>,
    playback: PlaybackState,
    shuffle: bool,
    repeat: bool,
    eq_on: bool,
    eq_auto: bool,
    eq_presets: bool,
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
    /// Флаг: EQ/preamp значения изменились через UI, нужно синхронизировать с аудио.
    pending_sync: bool,
    /// Время последней синхронизации EQ с аудио (защита от фризов при частом тике).
    last_eq_sync: Instant,
}

impl Renderer {
    pub fn new(
        window: Arc<Window>,
        kind: WindowKind,
        background_path: &Path,
        sprite_dir: &Path,
        size: PhysicalSize<u32>,
    ) -> Result<Self> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let surface = instance
            .create_surface(window)
            .context("create wgpu surface")?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        }))
        .context("request wgpu adapter")?;

        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("WINPLAYER device"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::default(),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
        }))
        .context("request wgpu device")?;

        let capabilities = surface.get_capabilities(&adapter);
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
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode,
            alpha_mode: capabilities.alpha_modes[0],
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&device, &config);

        let image = image::open(background_path)
            .with_context(|| format!("open background {}", background_path.display()))?
            .to_rgba8();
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
        let text_layer = create_text_layer(
            &device,
            &sprite_bind_group_layout,
            &sprite_sampler,
            size.width,
            size.height,
        );
        let mut sprites = HashMap::new();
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
                "main_posbar_track",
                "main_posbar_thumb",
                "main_slider_volume_track",
                "main_slider_volume_thumb",
                "main_slider_balance_track",
                "main_slider_balance_thumb",
                "vu_dial",
                "vu_needle",
                "vu_mechanism",
                "main_ind_play",
                "main_ind_pause",
                "main_mono",
                "main_stereo",
            ],
            WindowKind::Equalizer => &[
                "eq_preamp_track",
                "eq_preamp_knob",
                "eq_slider_track",
                "eq_slider_knob",
            ],
            WindowKind::Playlist => &["pl_scroll_thumb"],
        };
        for name in sprite_names {
            let path = sprite_dir.join(format!("{name}.png"));
            let texture = load_sprite_texture(
                &device,
                &queue,
                &sprite_bind_group_layout,
                &sprite_sampler,
                &path,
            )?;
            sprites.insert((*name).to_owned(), texture);
        }
        for button in button_specs(kind) {
            for name in [button.normal, button.hover, button.pressed] {
                if sprites.contains_key(name) {
                    continue;
                }
                let path = sprite_dir.join(format!("{name}.png"));
                if !path.exists() {
                    continue;
                }
                let texture = load_sprite_texture(
                    &device,
                    &queue,
                    &sprite_bind_group_layout,
                    &sprite_sampler,
                    &path,
                )?;
                sprites.insert(name.to_owned(), texture);
            }
        }

        let ticker_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ticker vertices"),
            size: (MAX_TICKER_VERTICES * 8) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let ticker = if kind == WindowKind::Main {
            Some(Ticker::new("", 3))
        } else {
            None
        };

        log::info!(
            "renderer ready: adapter={:?}, format={:?}, surface={}x{}",
            adapter.get_info().name,
            format,
            config.width,
            config.height
        );

        let mut renderer = Self {
            kind,
            buttons: button_specs(kind),
            pressed_button: None,
            drag: None,
            playback: PlaybackState::Stopped,
            shuffle: false,
            repeat: false,
            eq_on: true,
            eq_auto: false,
            eq_presets: false,
            surface,
            device,
            queue,
            config,
            pipeline,
            bind_group,
            size,
            design_size: kind.design_size(),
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
            pending_sync: false,
            last_eq_sync: Instant::now(),
        };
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
        // Умножение design_size на scale сдвигало все спрайты (кнопки
        // плейлиста уезжали за пределы окна).
        self.design_size = self.kind.design_size();
        self.rebuild_ticker();
        self.rebuild_sprites();
        self.rebuild_text();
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
        // Не перетираем значение, пока пользователь тащит ползунок.
        if self.drag != Some(DragTarget::Slider(SliderKind::Seek)) {
            if dur_secs > 0.0 {
                self.display.seek = (pos_secs / dur_secs).clamp(0.0, 1.0) as f32;
            } else {
                self.display.seek = 0.0;
            }
        }
        self.display.time_seconds = pos_secs as u32;
        self.rebuild_sprites();
    }

    /// Синхронизирует громкость/баланс из реального аудио.
    pub fn set_mix_from_audio(&mut self, volume: f64, balance: f64) {
        if self.kind != WindowKind::Main {
            return;
        }
        if self.drag != Some(DragTarget::Slider(SliderKind::Volume)) {
            self.display.volume = volume.clamp(0.0, 1.0) as f32;
        }
        if self.drag != Some(DragTarget::Slider(SliderKind::Balance)) {
            self.display.balance = (balance * 0.5 + 0.5).clamp(0.0, 1.0) as f32;
        }
        self.rebuild_sprites();
    }

    /// Помечает, что значения EQ/preamp изменились через UI и требуют синхронизации с аудио.
    pub fn request_sync(&mut self) {
        self.pending_sync = true;
    }

    /// Забирает флаг pending_sync и возвращает true, если синхронизация нужна.
    pub fn take_pending_sync(&mut self) -> bool {
        let flag = self.pending_sync;
        self.pending_sync = false;
        flag
    }

    /// Забирает флаг pending_sync с ограничением частоты (защита от фризов аудиопотока).
    /// Возвращает true только если с последней синхронизации EQ прошло не менее `min_interval`.
    pub fn take_pending_sync_throttled(&mut self, min_interval: std::time::Duration) -> bool {
        if !self.pending_sync {
            return false;
        }
        if self.last_eq_sync.elapsed() < min_interval {
            return false;
        }
        self.pending_sync = false;
        self.last_eq_sync = std::time::Instant::now();
        true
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
            self.display.vu = 0.0;
        }
        self.rebuild_sprites();
    }

    pub fn update_audio_spectrum(&mut self, samples: &[f32], vu: f32) {
        if self.kind != WindowKind::Main {
            return;
        }
        if self.playback != PlaybackState::Playing {
            if self.display.spectrum.iter().any(|value| *value > 0.0) || self.display.vu != 0.0 {
                self.display.spectrum = [0.0; SPECTRUM_COLS];
                self.display.vu = 0.0;
                self.rebuild_sprites();
            }
            return;
        }
        if samples.is_empty() {
            self.display.spectrum = [0.0; SPECTRUM_COLS];
            self.display.vu = 0.0;
            self.rebuild_sprites();
            return;
        }
        self.display.spectrum =
            spectrum_bands(samples, self.display.sample_rate_hz, &self.display.spectrum);
        // IIR smoothing: attack (быстро вверх), release (медленно вниз).
        let vu = vu.clamp(0.0, 1.0);
        self.display.vu = if vu >= self.display.vu {
            self.display.vu * VU_ATTACK + vu * (1.0 - VU_ATTACK)
        } else {
            self.display.vu * VU_RELEASE + vu * (1.0 - VU_RELEASE)
        };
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

    /// Preamp в нормализованном виде (0..1).
    pub fn preamp_normalized(&self) -> f32 {
        self.display.preamp
    }

    /// Полоса эквалайзера в нормализованном виде (0..1).
    pub fn eq_band_normalized(&self, band: usize) -> f32 {
        self.display.bands.get(band).copied().unwrap_or(0.5)
    }

    pub fn eq_bands_normalized(&self) -> [f32; EQ_BAND_COUNT] {
        self.display.bands
    }

    pub fn eq_on(&self) -> bool {
        self.eq_on
    }

    /// Перетаскивается ли сейчас ползунок (громкость/баланс/seek/EQ).
    pub fn is_dragging_slider(&self) -> bool {
        matches!(
            self.drag,
            Some(DragTarget::Slider(_)) | Some(DragTarget::EqBand(_)) | Some(DragTarget::EqPreamp)
        )
    }

    /// Устанавливает значения полос эквалайзера в дБ (−12..+12).
    pub fn set_eq_bands_db(&mut self, gains: &[f32; EQ_BAND_COUNT]) {
        if self.kind != WindowKind::Equalizer {
            return;
        }
        for (value, gain) in self.display.bands.iter_mut().zip(gains.iter()) {
            *value = ((gain.clamp(-12.0, 12.0) / 12.0) * 0.5 + 0.5).clamp(0.0, 1.0);
        }
        self.rebuild_sprites();
    }

    /// Устанавливает preamp в дБ (−12..+12).
    pub fn set_preamp_db(&mut self, gain: f32) {
        if self.kind != WindowKind::Equalizer {
            return;
        }
        self.display.preamp = ((gain.clamp(-12.0, 12.0) / 12.0) * 0.5 + 0.5).clamp(0.0, 1.0);
        self.rebuild_sprites();
    }

    /// Устанавливает состояние кнопки EQ ON.
    pub fn set_eq_on(&mut self, on: bool) {
        if self.kind == WindowKind::Equalizer && self.eq_on != on {
            self.eq_on = on;
            self.rebuild_sprites();
        }
    }

    pub fn nudge_seek(&mut self, delta: f32) {
        self.display.seek = (self.display.seek + delta).clamp(0.0, 1.0);
        self.seek_dirty = true;
        self.rebuild_sprites();
    }

    pub fn nudge_volume(&mut self, delta: f32) {
        self.display.volume = (self.display.volume + delta).clamp(0.0, 1.0);
        self.rebuild_sprites();
    }

    pub fn nudge_balance(&mut self, delta: f32) {
        self.display.balance = (self.display.balance + delta).clamp(0.0, 1.0);
        self.rebuild_sprites();
    }

    pub fn nudge_eq_band(&mut self, band: usize, delta: f32) {
        if let Some(value) = self.display.bands.get_mut(band) {
            *value = (*value + delta).clamp(0.0, 1.0);
            self.rebuild_sprites();
        }
    }

    pub fn nudge_preamp(&mut self, delta: f32) {
        self.display.preamp = (self.display.preamp + delta).clamp(0.0, 1.0);
        self.rebuild_sprites();
    }

    /// Прокрутка плейлиста на `delta` строк.
    pub fn scroll_rows(&mut self, delta: i32) {
        if self.kind != WindowKind::Playlist {
            return;
        }
        let max_scroll = self.playlist_rows.len().saturating_sub(PL_VISIBLE_ROWS) as i32;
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
        let max_scroll = self.playlist_rows.len().saturating_sub(PL_VISIBLE_ROWS) as f32;
        if max_scroll <= 0.0 {
            return;
        }
        let rows = (delta * max_scroll).round() as i32;
        if rows != 0 {
            self.scroll_rows(rows);
        }
    }

    fn sync_scroll_value(&mut self) {
        let max_scroll = self.playlist_rows.len().saturating_sub(PL_VISIBLE_ROWS);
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
        let max_scroll = self.playlist_rows.len().saturating_sub(PL_VISIBLE_ROWS);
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
        if index < self.playlist_scroll {
            self.playlist_scroll = index;
        } else if index >= self.playlist_scroll + PL_VISIBLE_ROWS {
            self.playlist_scroll = index + 1 - PL_VISIBLE_ROWS;
        }
        self.sync_scroll_value();
    }

    pub fn is_titlebar(&self, position: PhysicalPosition<f64>) -> bool {
        let point = self.design_point(position);
        let limit = match self.kind {
            WindowKind::Main => 145.0,
            WindowKind::Equalizer => 125.0,
            WindowKind::Playlist => 170.0,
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
            ButtonAction::Play => self.playback == PlaybackState::Playing,
            ButtonAction::Pause => self.playback == PlaybackState::Paused,
            ButtonAction::Stop => self.playback == PlaybackState::Stopped,
            ButtonAction::Shuffle => self.shuffle,
            ButtonAction::Repeat => self.repeat,
            ButtonAction::EqOn => self.eq_on,
            ButtonAction::EqAuto => self.eq_auto,
            ButtonAction::EqPresets => self.eq_presets,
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

    pub fn play(&mut self) {
        self.set_playback(PlaybackState::Playing);
    }

    pub fn pause(&mut self) {
        self.set_playback(PlaybackState::Paused);
    }

    pub fn stop(&mut self) {
        self.set_playback(PlaybackState::Stopped);
    }

    pub fn toggle_shuffle(&mut self) {
        if self.kind == WindowKind::Main {
            self.shuffle = !self.shuffle;
            self.rebuild_sprites();
        }
    }

    pub fn set_shuffle(&mut self, on: bool) {
        if self.kind == WindowKind::Main && self.shuffle != on {
            self.shuffle = on;
            self.rebuild_sprites();
        }
    }

    pub fn toggle_repeat(&mut self) {
        if self.kind == WindowKind::Main {
            self.repeat = !self.repeat;
            self.rebuild_sprites();
        }
    }

    pub fn set_repeat(&mut self, on: bool) {
        if self.kind == WindowKind::Main && self.repeat != on {
            self.repeat = on;
            self.rebuild_sprites();
        }
    }

    pub fn toggle_eq_on(&mut self) {
        if self.kind == WindowKind::Equalizer {
            self.eq_on = !self.eq_on;
            self.rebuild_sprites();
        }
    }

    pub fn toggle_eq_auto(&mut self) {
        if self.kind == WindowKind::Equalizer {
            self.eq_auto = !self.eq_auto;
            self.rebuild_sprites();
        }
    }

    pub fn toggle_eq_presets(&mut self) {
        if self.kind == WindowKind::Equalizer {
            self.eq_presets = !self.eq_presets;
            self.rebuild_sprites();
        }
    }

    pub fn playback_state(&self) -> PlaybackState {
        self.playback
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
            .position(|button| point_in_rect(button.rect, point))
    }

    fn control_at(&self, point: [f32; 2]) -> Option<DragTarget> {
        match self.kind {
            WindowKind::Main => {
                for kind in [SliderKind::Seek, SliderKind::Volume, SliderKind::Balance] {
                    let spec = kind.spec();
                    let hit = [
                        spec.track[0],
                        spec.thumb_y,
                        spec.track[2],
                        spec.thumb_size[1],
                    ];
                    if point_in_rect(hit, point) {
                        return Some(DragTarget::Slider(kind));
                    }
                }
            }
            WindowKind::Equalizer => {
                for (index, spec) in EQ_BANDS.iter().enumerate() {
                    if point_in_rect(eq_hit_rect(spec), point) {
                        return Some(DragTarget::EqBand(index));
                    }
                }
                if point_in_rect(eq_hit_rect(&EQ_PREAMP), point) {
                    return Some(DragTarget::EqPreamp);
                }
            }
            WindowKind::Playlist => {
                if point_in_rect(PL_SCROLL_TRACK, point) {
                    return Some(DragTarget::PlaylistScroll);
                }
            }
        }
        None
    }

    fn update_drag(&mut self, position: PhysicalPosition<f64>) {
        let Some(target) = self.drag else {
            return;
        };
        let point = self.design_point(position);
        match target {
            DragTarget::Slider(kind) => {
                let spec = kind.spec();
                let span = (spec.track[2] - spec.thumb_size[0]).max(1.0);
                let value =
                    ((point[0] - spec.track[0] - spec.thumb_size[0] * 0.5) / span).clamp(0.0, 1.0);
                match kind {
                    SliderKind::Seek => {
                        self.display.seek = value;
                        self.seek_dirty = true;
                    }
                    SliderKind::Volume => self.display.volume = value,
                    SliderKind::Balance => self.display.balance = value,
                }
            }
            DragTarget::EqPreamp => {
                self.display.preamp = vertical_value(&EQ_PREAMP, point[1]);
                self.request_sync();
            }
            DragTarget::EqBand(index) => {
                if let Some(spec) = EQ_BANDS.get(index) {
                    self.display.bands[index] = vertical_value(spec, point[1]);
                    self.request_sync();
                }
            }
            DragTarget::PlaylistScroll => {
                let span = (PL_SCROLL_TRACK[3] - PL_SCROLL_THUMB_SIZE[1]).max(1.0);
                let value = ((point[1] - PL_SCROLL_TRACK[1] - PL_SCROLL_THUMB_SIZE[1] * 0.5)
                    / span)
                    .clamp(0.0, 1.0);
                self.display.scroll = value;
                let max_scroll = self.playlist_rows.len().saturating_sub(PL_VISIBLE_ROWS);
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
                    if let Some(index) = target {
                        if self.playlist_selected != [index] {
                            self.playlist_selected = vec![index];
                            self.rebuild_text();
                        }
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
        let area = [
            PL_ROW_RECT[0],
            PL_ROW_RECT[1],
            PL_ROW_RECT[2],
            PL_ROW_RECT[3] * PL_VISIBLE_ROWS as f32,
        ];
        if !point_in_rect(area, point) {
            return None;
        }
        let visible = ((point[1] - PL_ROW_RECT[1]) / PL_ROW_RECT[3]).floor() as usize;
        if visible >= PL_VISIBLE_ROWS {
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
        let top = PL_ROW_RECT[1];
        let bottom = top + PL_ROW_RECT[3] * PL_VISIBLE_ROWS as f32;
        let visible = if point[1] < top {
            0
        } else if point[1] >= bottom {
            PL_VISIBLE_ROWS - 1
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
            false
        }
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
            Some(_) => self.rebuild_sprites(),
            None if action.is_some() => self.rebuild_sprites(),
            None => {}
        }
        action
    }

    pub fn pointer_cancel(&mut self) {
        let pressed = self.pressed_button.take().is_some();
        let dragged = self.drag.take();
        if let Some(DragTarget::PlaylistRow { from }) = dragged {
            self.playlist_selected = vec![from];
            self.playlist_drop = None;
            self.rebuild_text();
        }
        if pressed || dragged.is_some() {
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
                push_slider(
                    &mut draws,
                    &mut vertices,
                    &self.sprites,
                    self.design_size,
                    &SEEK_SLIDER,
                    self.display.seek,
                );
                push_slider(
                    &mut draws,
                    &mut vertices,
                    &self.sprites,
                    self.design_size,
                    &VOLUME_SLIDER,
                    self.display.volume,
                );
                push_slider(
                    &mut draws,
                    &mut vertices,
                    &self.sprites,
                    self.design_size,
                    &BALANCE_SLIDER,
                    self.display.balance,
                );
                push_sprite(
                    &mut draws,
                    &mut vertices,
                    &self.sprites,
                    self.design_size,
                    "vu_dial".to_owned(),
                    VU_DIAL_RECT,
                );
                push_sprite_rotated(
                    &mut draws,
                    &mut vertices,
                    &self.sprites,
                    self.design_size,
                    "vu_needle".to_owned(),
                    VU_NEEDLE_RECT,
                    VU_PIVOT,
                    self.display.vu.clamp(0.0, 1.0) * VU_SWEEP_RADIANS,
                );
                push_sprite(
                    &mut draws,
                    &mut vertices,
                    &self.sprites,
                    self.design_size,
                    "vu_mechanism".to_owned(),
                    VU_MECHANISM_RECT,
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
            WindowKind::Equalizer => {
                push_vertical_knob(
                    &mut draws,
                    &mut vertices,
                    &self.sprites,
                    self.design_size,
                    &EQ_PREAMP,
                    self.display.preamp,
                );
                for (spec, value) in EQ_BANDS.iter().zip(self.display.bands.iter()) {
                    push_vertical_knob(
                        &mut draws,
                        &mut vertices,
                        &self.sprites,
                        self.design_size,
                        spec,
                        *value,
                    );
                }
            }
            WindowKind::Playlist => {
                // Нет подсветки строки через спрайт pl_row_selected
                // Выбор строки учитывается только при отрисовке текста
                let thumb_x = PL_SCROLL_TRACK[0]
                    + ((PL_SCROLL_TRACK[2] - PL_SCROLL_THUMB_SIZE[0]) * 0.5).floor();
                let span = (PL_SCROLL_TRACK[3] - PL_SCROLL_THUMB_SIZE[1]).max(1.0);
                let thumb_y = PL_SCROLL_TRACK[1] + (self.display.scroll * span).round();
                push_sprite(
                    &mut draws,
                    &mut vertices,
                    &self.sprites,
                    self.design_size,
                    "pl_scroll_thumb".to_owned(),
                    [
                        thumb_x,
                        thumb_y,
                        PL_SCROLL_THUMB_SIZE[0],
                        PL_SCROLL_THUMB_SIZE[1],
                    ],
                );
            }
        }
        for index in 0..self.buttons.len() {
            let button = self.buttons[index];
            if let Some(name) = self.button_texture(index) {
                push_sprite(
                    &mut draws,
                    &mut vertices,
                    &self.sprites,
                    self.design_size,
                    name.to_owned(),
                    button.rect,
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
        let Some(font) = self.font.as_ref() else {
            return;
        };
        let sy = height.max(1) as f32 / self.design_size[1];
        let pixels = &mut self.text_layer.pixels;
        let mut draw =
            |text: &str, rect: [f32; 4], font_design: f32, align: TextAlign, color: [u8; 4]| {
                let rect = [
                    rect[0] * (width.max(1) as f32 / self.design_size[0]),
                    rect[1] * sy,
                    rect[2] * (width.max(1) as f32 / self.design_size[0]),
                    rect[3] * sy,
                ];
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
                        &self.display.format,
                        FORMAT_PANEL_RECT,
                        FORMAT_FONT,
                        TextAlign::Center,
                        TEXT_COLOR,
                    );
                }
            }
            WindowKind::Playlist => {
                for visible in 0..PL_VISIBLE_ROWS {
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
                        &total,
                        PL_TIME_PANEL,
                        PL_TOTAL_FONT,
                        TextAlign::Center,
                        TEXT_COLOR,
                    );
                }
            }
            WindowKind::Equalizer => {}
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
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.bind_group, &[]);
            pass.draw(0..3, 0..1);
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
