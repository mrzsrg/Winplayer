use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use fontdue::{Font, FontSettings};
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::window::Window;
use wp_core::{DESIGN_SCALE, PL_VISIBLE_ROWS, WindowKind};

#[cfg(test)]
mod tests;

mod graphics;
mod kassette;
mod nota;
mod renderer;
mod shape;
mod text;
mod texture;
mod video;
mod vinyl;

pub use graphics::state::PlaylistRow;
pub(crate) use graphics::*;
pub(crate) use kassette::*;
pub(crate) use nota::*;
pub use nota::{NotaKey, NotaPress, NotaStatus, NotaStem, NotaTransport};
pub use renderer::{Renderer, VideoNotice};
// Скорость пластинки нужна приложению «винила»: скретч переводит поворот
// диска в руке в секунды позиции по этой же скорости (паритет с PWA).
pub(crate) use shape::*;
pub(crate) use text::*;
pub(crate) use texture::*;
pub use video::{VideoControlHit, VideoSurface};
pub(crate) use vinyl::*;
pub use vinyl::{VINYL_DISK_SPEED, VINYL_PITCH_NEUTRAL};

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

/// Шейдер оверлея полноэкранного видео.
///
/// Отличается от [`SPRITE_SHADER`] только альфой вершины: управление плавно
/// всплывает и прячется, а его спрайты и текст рисуются с общей прозрачностью.
/// Альфа задаётся на вершину, поэтому не нужен отдельный uniform-буфер и
/// пересоздание bind group'ов при каждом шаге анимации.
const VIDEO_OVERLAY_SHADER: &str = r#"
struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) alpha: f32,
};

@vertex
fn vs_overlay(
    @location(0) position: vec2<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) alpha: f32,
) -> VertexOutput {
    var output: VertexOutput;
    output.position = vec4<f32>(position, 0.0, 1.0);
    output.uv = uv;
    output.alpha = alpha;
    return output;
}

@group(0) @binding(0)
var overlay_texture: texture_2d<f32>;

@group(0) @binding(1)
var overlay_sampler: sampler;

@fragment
fn fs_overlay(input: VertexOutput) -> @location(0) vec4<f32> {
    let color = textureSample(overlay_texture, overlay_sampler, input.uv);
    return vec4<f32>(color.rgb, color.a * input.alpha);
}
"#;

/// Геометрия двух VU-приборов в новом главном окне.
///
/// Спрайты `tools/export_main_window.py` копирует из PSD вместе с полотном
/// слоя (никаких прозрачных полей), поэтому draw-rect каждого спрайта — ровно
/// bbox его слоя, и картинка рисуется 1:1. Видимая часть попадает точно на
/// своё место, а пары «включено / выключено» занимают на канве одно и то же
/// место, поэтому при включении прибора шкала не прыгает.
const VU_LEFT: VuSpec = VuSpec {
    // Спрайты VU экспортируются из PSD вместе с полотном слоя, поэтому
    // прямоугольник отрисовки равен bbox слоя `vu_dial_left_channel_on` —
    // 140, 191, 622x485. Включённая и погашенная шкалы лежат в PSD в одном и
    // том же bbox, так что при включении прибора подсветка не прыгает. Если
    // прямоугольник разойдётся с полотном PNG, спрайт растянется и уедет
    // (`cargo test -p wp-ui vu_sprites` это и ловит).
    dial: [140.0, 191.0, 622.0, 485.0],
    dial_off: [140.0, 191.0, 622.0, 485.0],
    needle: [209.0, 367.0, 264.0, 296.0],
    mechanism: [200.0, 530.0, 502.0, 149.0],
    mechanism_off: [200.0, 530.0, 502.0, 149.0],
    // Центр кольца стрелки в её спрайте — точка вращения.
    pivot: [453.0, 643.0],
    dial_name: "vu_dial_left_channel",
    dial_off_name: "vu_dial_left_channel_off",
    needle_name: "vu_needle_left_channel",
    mechanism_name: "vu_mechanism_left_channel",
    mechanism_off_name: "vu_mechanism_left_channel_off",
};
const VU_RIGHT: VuSpec = VuSpec {
    dial: [906.0, 190.0, 622.0, 485.0],
    dial_off: [906.0, 190.0, 622.0, 485.0],
    needle: [963.0, 375.0, 264.0, 296.0],
    mechanism: [962.0, 530.0, 502.0, 149.0],
    mechanism_off: [962.0, 530.0, 502.0, 149.0],
    pivot: [1207.0, 651.0],
    dial_name: "vu_dial_right_channel",
    dial_off_name: "vu_dial_right_channel_off",
    needle_name: "vu_needle_right_channel",
    mechanism_name: "vu_mechanism_right_channel",
    mechanism_off_name: "vu_mechanism_right_channel_off",
};
/// Полный ход стрелки VU (от левого упора до правого).
const VU_SWEEP_RADIANS: f32 = 82.0 * std::f32::consts::PI / 180.0;
const PLAY_INDICATOR_RECT: [f32; 4] = [2228.0, 413.0, 52.0, 61.0];
const PAUSE_INDICATOR_RECT: [f32; 4] = [2304.0, 413.0, 65.0, 62.0];
/// Индикаторы каналов на ЖК-дисплее: координаты и размеры совпадают с bbox
/// слоёв `main_mono`/`main_stereo` в PSD (2465,415 / 2464,442), поэтому
/// спрайты ложатся ровно на погашенные надписи фона.
const MONO_INDICATOR_RECT: [f32; 4] = [2465.0, 415.0, 97.0, 23.0];
const STEREO_INDICATOR_RECT: [f32; 4] = [2464.0, 442.0, 112.0, 28.0];
/// Панель формата в главном окне (bbox слоя `audio_format_title` в PSD).
const FORMAT_PANEL_RECT: [f32; 4] = [2611.0, 424.0, 224.0, 91.0];
/// Видеополе главного окна: bbox слоя `video` в `main_window.psd`.
///
/// В этот прямоугольник выводится кадр видео. Спрайт `video_window.png`
/// (1212×564 design-пикселя, ровно размер этого прямоугольника) — чёрная
/// подложка видеополя: он же служит полями letterbox вокруг кадра. Спрайт
/// рисуется всегда, первым слоем: он закрывает запечённые в фоне «призраки»
/// сегментов ЖК-дисплея, чтобы экран был чистым.
const VIDEO_RECT: [f32; 4] = [1668.0, 180.0, 1212.0, 564.0];
/// Полоса пояснения в верхней части [`VIDEO_RECT`].
///
/// Снизу сразу начинаются цифры времени (`TIME_CELLS` с y = 285), поэтому
/// баннер занимает только строку бегущей строки и не закрывает показания
/// прибора. Пока он виден, бегущая строка не рисуется.
const VIDEO_NOTICE_RECT: [f32; 4] = [1668.0, 180.0, 1212.0, 104.0];
const VIDEO_NOTICE_TITLE_FONT: f32 = 36.0;
const VIDEO_NOTICE_HINT_FONT: f32 = 27.0;
/// Полупрозрачная подложка баннера: сквозь неё видно, что поле — часть
/// табло, а текст остаётся читаемым на тёмном ЖК-фоне.
const VIDEO_NOTICE_BG: [u8; 4] = [8, 10, 12, 235];
/// Надписи ЖК-дисплея: в новом фоне они запечены тусклыми призраками, а в
/// PSD это отдельные текстовые слои. Спрайт экспортируется вместе с полотном
/// слоя, поэтому прямоугольник = bbox слоя (`VOL.` → 1680,373, KBPS → 1944,373
/// и т.д.): буквы зажигаются ровно поверх призрачных надписей фона.
const VOL_LABEL_RECT: [f32; 4] = [1680.0, 373.0, 94.0, 26.0];
const KBPS_LABEL_RECT: [f32; 4] = [1944.0, 373.0, 108.0, 26.0];
const KHZ_LABEL_RECT: [f32; 4] = [2638.0, 373.0, 82.0, 26.0];
const LEFT_LABEL_RECT: [f32; 4] = [1683.0, 446.0, 20.0, 26.0];
const RIGHT_LABEL_RECT: [f32; 4] = [2101.0, 446.0, 23.0, 26.0];
const BALANCE_LABEL_RECT: [f32; 4] = [1806.0, 491.0, 194.0, 26.0];
/// Пары «имя спрайта — прямоугольник» для надписей ЖК-дисплея.
const LCD_LABELS: [(&str, [f32; 4]); 6] = [
    ("VOL", VOL_LABEL_RECT),
    ("KBPS", KBPS_LABEL_RECT),
    ("KHZ", KHZ_LABEL_RECT),
    ("L", LEFT_LABEL_RECT),
    ("R", RIGHT_LABEL_RECT),
    ("BALANCE", BALANCE_LABEL_RECT),
];
const TICKER_CELLS: usize = 26;
const TICKER_CELL_COLS: usize = 5;
const TICKER_ORIGIN_X: f32 = 1670.0;
const TICKER_CHAR_PITCH: f32 = 47.0;
const TICKER_COL_PITCH: f32 = 8.0;
const TICKER_ORIGIN_Y: f32 = 187.0;
const TICKER_ROW_PITCH: f32 = 9.0;
const TICKER_DOT_W: f32 = 5.0;
const TICKER_DOT_H: f32 = 7.0;
const MAX_TICKER_VERTICES: usize = TICKER_CELLS * TICKER_CELL_COLS * 7 * 6;
const MAX_SPRITE_VERTICES: usize = 640 * 6;

/// Дизайн-канва оверлея полноэкранного видео (`video_control.psd`).
///
/// Управление нарисовано в координатах 2539×1573. В отличие от окон скина,
/// это не фиксированный размер окна: полноэкранное видео бывает любым.
/// Поэтому X-координаты и ширина шкалы масштабируются по ширине окна, а
/// Y-координаты и размеры элементов (ползунок, иконка, шрифты) — по высоте:
/// на 16:9 шкала растягивается почти на всю ширину, а элементы не плывут.
const VIDEO_CONTROLS_DESIGN: [f32; 2] = [2539.0, 1573.0];
/// Верхняя граница текстового слоя оверлея: ниже неё лежат таймеры, шкала,
/// название и кнопка play/pause. Текстура размером во всё окно здесь не нужна.
const VIDEO_CONTROLS_STRIP_TOP: f32 = 1360.0;
/// Шкала (жёлоб), заливка и ползунок — bbox слоёв PSD.
const VIDEO_CONTROLS_TRACK: [f32; 4] = [137.0, 1389.0, 2267.0, 8.0];
const VIDEO_CONTROLS_FILL: [f32; 4] = [138.0, 1389.0, 2263.0, 7.0];
const VIDEO_CONTROLS_HANDLE: [f32; 4] = [128.0, 1378.0, 77.0, 32.0];
const VIDEO_CONTROLS_HANDLE_CORE: [f32; 4] = [145.0, 1386.0, 44.0, 16.0];
const VIDEO_CONTROLS_HANDLE_HOVER: [f32; 4] = [133.0, 1383.0, 67.0, 22.0];
/// Кнопки переключения треков слева и справа от play/pause.
const VIDEO_CONTROLS_PREV: [f32; 4] = [1136.0, 1468.0, 21.0, 24.0];
const VIDEO_CONTROLS_NEXT: [f32; 4] = [1392.0, 1468.0, 21.0, 24.0];
/// Иконка play/pause: оба слоя лежат в одном bbox.
const VIDEO_CONTROLS_PLAY: [f32; 4] = [1260.0, 1465.0, 29.0, 31.0];
/// Громкость в правом нижнем углу: иконка, шкала и такой же ползунок, как
/// у прогресса. Шкала тянется по X, а размеры элементов — по высоте.
const VIDEO_CONTROLS_VOLUME_ICON: [f32; 4] = [1880.0, 1468.0, 29.0, 25.0];
const VIDEO_CONTROLS_VOLUME_TRACK: [f32; 4] = [1972.0, 1477.0, 229.0, 8.0];
const VIDEO_CONTROLS_VOLUME_FILL: [f32; 4] = [1969.0, 1477.0, 231.0, 7.0];
const VIDEO_CONTROLS_VOLUME_HANDLE: [f32; 4] = [2126.0, 1465.0, 77.0, 32.0];
const VIDEO_CONTROLS_VOLUME_HANDLE_CORE: [f32; 4] = [2143.0, 1473.0, 44.0, 16.0];
const VIDEO_CONTROLS_VOLUME_HANDLE_HOVER: [f32; 4] = [2131.0, 1470.0, 67.0, 22.0];
/// Процент громкости справа от шкалы (`100 %` в PSD). Текст рисуется
/// динамически, слой PSD задаёт только прямоугольник и выравнивание.
const VIDEO_CONTROLS_VOLUME_LEVEL: [f32; 4] = [2229.0, 1468.0, 94.0, 26.0];
/// Таймеры: слева — прошедшее время, справа — обратный отсчёт.
const VIDEO_CONTROLS_TIME_LEFT: [f32; 4] = [24.0, 1383.0, 91.0, 23.0];
const VIDEO_CONTROLS_TIME_RIGHT: [f32; 4] = [2421.0, 1383.0, 91.0, 23.0];
/// Название трека в левом нижнем углу.
const VIDEO_CONTROLS_TITLE: [f32; 4] = [86.0, 1463.0, 0.0, 37.0];
/// Размеры шрифтов PSD (в дизайн-единицах): Bahnschrift 29 для таймеров и
/// процента громкости, 52 — для названия. При них ширина строк совпадает с
/// текстовыми слоями PSD.
const VIDEO_CONTROLS_TIME_FONT: f32 = 29.0;
const VIDEO_CONTROLS_TITLE_FONT: f32 = 52.0;
/// Цвет текста PSD: тёплый белый.
const VIDEO_CONTROLS_TEXT_COLOR: [u8; 4] = [250, 246, 246, 255];
/// Длительность плавного всплывания/скрытия управления, секунды.
const VIDEO_CONTROLS_FADE_SECS: f32 = 0.18;
/// Сколько вершин нужно оверлею: 12 спрайтов (шкалы, ползунки, кнопки,
/// громкость) + текстовый квад.
const MAX_VIDEO_CONTROLS_VERTICES: usize = 14 * 6;

/// Строка плейлиста: x, y, ширина и шаг строки.
///
/// Четвёртое значение — и высота области для одной надписи, и вертикальный
/// ритм списка. Прежние 155 design-единиц (≈39 px окна при шрифте ≈15.5 px)
/// оставляли слишком много воздуха между строками; шаг 120 (≈30 px) делает
/// список плотнее, и в окно помещается больше треков.
const PL_ROW_RECT: [f32; 4] = [109.0, 333.0, 2291.0, 120.0];
/// Левая граница названия трека в строке.
const PL_TITLE_LEFT: f32 = 170.0;
const PL_TITLE_RIGHT: f32 = 2210.0;
const PL_TIME_RIGHT: f32 = 2360.0;
/// Панель времени в нижнем блоке плейлиста (bbox слоя `pl_time_panel` в PSD).
/// Панель широкая и центрирована по окну: слева показывается время текущего
/// трека, справа — количество треков и суммарная длительность плейлиста.
const PL_TIME_PANEL: [f32; 4] = [614.0, 2588.0, 1362.0, 150.0];
/// Левая половина панели времени — позиция и длительность текущего трека.
const PL_TIME_CURRENT: [f32; 4] = [654.0, 2588.0, 641.0, 150.0];
/// Правая половина панели времени — количество треков и общая длительность.
const PL_TIME_TOTAL: [f32; 4] = [1295.0, 2588.0, 641.0, 150.0];
const PL_ROW_FONT: f32 = 62.0;
const PL_TIME_FONT: f32 = 58.0;
const PL_TOTAL_FONT: f32 = 64.0;
/// Правая граница пути в библиотеке: путь обрезается с многоточием, чтобы
/// не наезжать на правую колонку с количеством треков (она начинается
/// с `PL_TIME_RIGHT - 420`).
const LIB_PATH_RIGHT: f32 = 1900.0;
/// Подписи под кнопками библиотеки: две строки, как «ADD TRACK» в скине.
const LIB_LABEL_FONT: f32 = 34.0;
const LIB_LABEL_TOP: f32 = 2852.0;
const LIB_LABEL_LINE: f32 = 38.0;
const LIB_LABEL_COLOR: [u8; 4] = [226, 227, 226, 255];
/// Строка статуса поиска в нижней панели (та же панель, что у плейлиста).
const LIB_STATUS_RECT: [f32; 4] = [654.0, 2588.0, 1282.0, 150.0];
const LIB_STATUS_FONT: f32 = 46.0;
/// Полный путь выбранной папки показывается на всю ширину нижней панели:
/// так даже длинный путь помещается целиком (при необходимости шрифт
/// уменьшается).
const LIB_DETAIL_RECT: [f32; 4] = [109.0, 2588.0, 2291.0, 150.0];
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
    [2160.0, 286.0, 40.0, 70.0],
    [2235.0, 286.0, 40.0, 70.0],
    [2283.0, 286.0, 40.0, 70.0],
    [2355.0, 285.0, 40.0, 71.0],
    [2403.0, 286.0, 40.0, 69.0],
];
/// Двоеточия между часами, минутами и секундами: bbox слоёв
/// `разделитель_1 on` / `разделитель_2 on` в PSD. Они вспыхивают вместе и
/// гаснут вместе, как двоеточие электронных часов: полный цикл — одна секунда,
/// половину которой спрайты видны.
const TIME_SEPARATORS: [(&str, [f32; 4]); 2] = [
    ("main_time_sep_1", [2212.0, 301.0, 9.0, 42.0]),
    ("main_time_sep_2", [2333.0, 301.0, 9.0, 42.0]),
];
const LCD_BLINK_CYCLE: f32 = 1.0;
const LCD_BLINK_HALF: f32 = LCD_BLINK_CYCLE * 0.5;
/// Ячейки индикатора «KBPS» на ЖК-дисплее: четыре разряда. В новом фоне
/// погашенные сегменты стоят в 1877/1923/1968/2013 (bbox слоёв
/// `kbps_digit_*` в PSD — 1923/1967/2011), поэтому первый разряд отводится
/// под значения 1000 и выше (1411 кбит/с), а младшие три заняты всегда.
const BITRATE_CELLS: [[f32; 4]; 4] = [
    [1876.0, 287.0, 40.0, 69.0],
    [1923.0, 287.0, 40.0, 69.0],
    [1967.0, 287.0, 40.0, 69.0],
    [2011.0, 288.0, 40.0, 70.0],
];
/// Ячейки индикатора «KHZ»: три разряда, старший зажигается со 100 кГц.
const SAMPLE_RATE_CELLS: [[f32; 4]; 3] = [
    [2594.0, 286.0, 40.0, 70.0],
    [2639.0, 286.0, 40.0, 70.0],
    [2683.0, 286.0, 40.0, 70.0],
];
/// Ячейки индикатора «VOL LVL» на ЖК-дисплее: десятки и единицы уровня 0..10.
/// Координаты взяты из PSD (слои `vol_digit_1`/`vol_digit_0`), поэтому цифры
/// попадают точно в погашенные сегменты, нарисованные на фоне.
const VOL_LEVEL_CELLS: [[f32; 4]; 2] = [[1679.0, 285.0, 40.0, 70.0], [1723.0, 286.0, 40.0, 70.0]];
/// X-координаты девяти тёмно-бордовых прямоугольников шкалы баланса на
/// ЖК-дисплее. Спрайт `balance_lvl` (36x9, bbox в PSD — 1884,462) на 2 design-
/// единицы шире погашенной риски фона (34 px), поэтому он рисуется на 1 px
/// левее каждой риски: центр шкалы — пятый прямоугольник, по 4 шага в стороны.
const BALANCE_LEVEL_X: [f32; 9] = [
    1712.0, 1755.0, 1798.0, 1841.0, 1884.0, 1927.0, 1970.0, 2013.0, 2056.0,
];
/// Верхняя граница шкалы баланса в design-единицах (bbox слоя `balance_lvl`).
const BALANCE_LEVEL_Y: f32 = 462.0;
const BALANCE_LEVEL_SIZE: [f32; 2] = [36.0, 9.0];
/// Размер «лампочки» подсветки активной кнопки (спрайт `backlighting_on`).
const BACKLIGHT_SIZE: f32 = 30.0;
const SPECTRUM_COLS: usize = 16;
/// Восемь рядов: в фоне сетка 16×8, верхний ряд (548) долго оставался
/// незадействованным — теперь он работает как самый громкий.
const SPECTRUM_ROWS: usize = 8;
/// Левый верхний угол верхней ячейки спектра. Сетка 16×8 замерена по
/// погашенным сегментам нового `main_background.png`: колонки начинаются в
/// 1677, 1753, 1829… (шаг 1141/15), ряды — в 548, 573, 598, 623, 650, 675,
/// 701, 726 (шаг ~25.43, последний ряд заканчивается на 742).
const SPECTRUM_ORIGIN: [f32; 2] = [1677.0, 548.0];
const SPECTRUM_CELL: [f32; 2] = [57.0, 16.0];
const SPECTRUM_PITCH: [f32; 2] = [76.0667, 25.43];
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

/// Длительность анимации включения прибора (секунды).
const POWER_ON_SECS: f32 = 1.6;
/// Длительность анимации выключения прибора (секунды). Ровно такая же, как у
/// включения: прибор гаснет с той же скоростью, с какой загорается, поэтому
/// бросок и спад стрелок на выключении длятся столько же, сколько на включении.
const POWER_OFF_SECS: f32 = 1.6;
/// Уровень питания (0..1), с которого загорается ЖК-дисплей.
const POWER_LCD_LEVEL: f32 = 0.22;
/// Уровень, с которого подсвечиваются шкалы VU при выключении (ниже — спрайты
/// `... off`). При включении шкалы горят с первого кадра: стрелки и спектр
/// вскидываются одновременно, и «срабатывание» должно быть видно.
const POWER_DIAL_LEVEL: f32 = 0.40;
/// Уровень, с которого загорается лампочка кнопки питания.
const POWER_LAMP_LEVEL: f32 = 0.60;
/// Фаза (доля времени 0..1), к которой стрелки VU и столбцы эквалайзера
/// «срабатывают» на максимум. Общая для включения и выключения, поэтому
/// прибор вскидывается и затухает синхронно: при обеих анимациях это 0.26 с
/// (спокойный, читаемый бросок, не «моргание»).
const POWER_SLAM_PHASE: f32 = 0.16;
/// Фаза, к которой стрелки и спектр одновременно затухают: при выключении —
/// в покой (спектр гаснет полностью), при включении — до нижнего ряда.
/// Паузы на максимуме нет: спад начинается ровно там, где закончился бросок,
/// и длится столько же, поэтому удар и падение одинаково плавные.
const POWER_FALL_END: f32 = 0.32;
// В новом `main_background.png` ЖК-дисплей запечён целиком «погашенным»:
// горящих янтарных сегментов в фоне нет (проверено попиксельно), поэтому
// маска нижнего ряда больше не нужна — при выключенном приборе на экране
// остаются только тусклые призраки сегментов.

/// Видны ли сейчас мигающие двоеточия ЖК-дисплея.
///
/// `elapsed_secs` — накопленное время мигания. Первая половина каждой секунды
/// двоеточия горят, вторая — погашены. `rem_euclid` не даёт отрицательному
/// времени (например, после сброса таймера) погасить их навсегда.
fn lcd_blink_lit(elapsed_secs: f32) -> bool {
    elapsed_secs.rem_euclid(LCD_BLINK_CYCLE) < LCD_BLINK_HALF
}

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

/// Плавное замедление в конце (ease-out) для анимаций стрелок.
fn ease_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t) * (1.0 - t)
}

/// Стрелка VU во время анимации питания.
///
/// Профиль общий для включения и выключения: прибор «вскидывается» — стрелка
/// резко бьёт в правый упор, и сразу, без паузы на максимуме, так же резко
/// падает в покой. Столбцы эквалайзера ходят по тем же фазам
/// (`boot_spectrum_rows`/`shutdown_spectrum_rows`), поэтому стрелки и полосы
/// срабатывают и затухают одновременно.
///
/// * `phase` — доля времени анимации 0..1;
/// * `start` — положение стрелки в начале анимации (0..1).
fn power_slam_needle(phase: f32, start: f32) -> f32 {
    let phase = phase.clamp(0.0, 1.0);
    let start = start.clamp(0.0, 1.0);
    if phase < POWER_SLAM_PHASE {
        start + (1.0 - start) * ease_out(phase / POWER_SLAM_PHASE)
    } else if phase < POWER_FALL_END {
        let fall = (phase - POWER_SLAM_PHASE) / (POWER_FALL_END - POWER_SLAM_PHASE);
        1.0 - ease_out(fall)
    } else {
        VU_REST
    }
}

/// Сколько рядов спектра видно при выключении прибора.
///
/// Пока идёт бросок, все ряды горят на полную; затем полосы дружно опускаются
/// (без паузы на максимуме) и к концу анимации исчезают.
fn shutdown_spectrum_rows(phase: f32) -> usize {
    let phase = phase.clamp(0.0, 1.0);
    if phase < POWER_SLAM_PHASE {
        return SPECTRUM_ROWS;
    }
    if phase >= POWER_FALL_END {
        return 0;
    }
    let fall = (phase - POWER_SLAM_PHASE) / (POWER_FALL_END - POWER_SLAM_PHASE);
    let rows = ((1.0 - ease_out(fall)) * SPECTRUM_ROWS as f32).ceil() as usize;
    rows.clamp(1, SPECTRUM_ROWS)
}

/// Сколько рядов спектра видно при включении прибора.
///
/// Столбцы вскидываются вместе со стрелками VU: резкий подъём снизу вверх до
/// последнего (восьмого) ряда и сразу, без удержания на максимуме, одновременное
/// со стрелками затухание — но не в ноль, а до нижнего горящего ряда, который
/// остаётся светиться на включённом приборе.
fn boot_spectrum_rows(phase: f32) -> usize {
    let phase = phase.clamp(0.0, 1.0);
    if phase < POWER_SLAM_PHASE {
        let slam = ease_out(phase / POWER_SLAM_PHASE);
        let rows = (slam * SPECTRUM_ROWS as f32).ceil() as usize;
        rows.clamp(1, SPECTRUM_ROWS)
    } else if phase < POWER_FALL_END {
        let fall = (phase - POWER_SLAM_PHASE) / (POWER_FALL_END - POWER_SLAM_PHASE);
        // Спад идёт до нижнего ряда включённого прибора, а не до нуля.
        let rows = ((1.0 - ease_out(fall)) * (SPECTRUM_ROWS - 1) as f32).ceil() as usize + 1;
        rows.clamp(1, SPECTRUM_ROWS)
    } else {
        1
    }
}

#[derive(Clone, Copy)]
struct VuSpec {
    dial: [f32; 4],
    dial_off: [f32; 4],
    needle: [f32; 4],
    mechanism: [f32; 4],
    mechanism_off: [f32; 4],
    pivot: [f32; 2],
    dial_name: &'static str,
    /// Спрайт неподсвеченной шкалы (`vu_dial_*_channel_off`).
    dial_off_name: &'static str,
    needle_name: &'static str,
    mechanism_name: &'static str,
    /// Спрайт неподсвеченного механизма (`vu_mechanism_*_channel_off`).
    mechanism_off_name: &'static str,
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
/// Запас по высоте текстового слоя окон со списком (пиксели): при
/// растягивании нижней грани слой пересоздаётся не на каждом шаге мыши, а
/// когда окно перерастает этот запас.
const LIST_TEXT_HEADROOM: u32 = 512;

/// Сколько проходов edge bleed делать перед построением мипов.
///
/// PNG из PSD хранят под прозрачностью чистый белый (255,255,255,0). GPU
/// фильтрует straight-alpha RGBA, поэтому на диагональных срезах и
/// скруглениях белый подмешивается в кромку и появляется светлая полоса
/// (замер на фоне окна: яркость кромки 104 вместо 23). 16 проходов заливают
/// цветом ~16 px под прозрачностью — этого хватает и мип-цепочке (Lanczos3),
/// и билинейной выборке при уменьшении фона в ~2.7 раза.
const EDGE_BLEED_PASSES: u32 = 16;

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
    /// Кнопка питания прибора: включает/выключает главное окно.
    Power,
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
    /// Питание мини-окна «Нота-202»: зажигает/гасит шкалы и лампу.
    NotaPower,
    /// Кнопка записи «Ноты»: фиксируется в нажатом состоянии (запись
    /// звука пока не поддерживается, но клавиша ведёт себя как у оригинала).
    NotaRecord,
    /// Скорость протяжки 9,53 см/с: лента идёт вдвое медленнее записи
    /// (звук воспроизводится в 0.5x).
    NotaSpeed9,
    /// Скорость протяжки 19,05 см/с — обычная скорость воспроизведения (1.0x).
    NotaSpeed19,
    /// Маленькие клавиши-переключатели дорожек и каналов. Они только щёлкают
    /// (`on_powered_btn.mp3`) и не меняют ни защёлки, ни звук.
    NotaKey(NotaKey),
    /// Кнопка сброса ленточного счётчика: ставит его в «000».
    NotaCounterReset,
    /// Новая кнопка Stop: снимает защёлки Record/Prev/Play/Next.
    NotaStop,
    /// Перемотка назад с защёлкой транспорта.
    NotaPrev,
    /// Воспроизведение с защёлкой транспорта. Нажатие также снимает паузу.
    NotaPlay,
    /// Перемотка вперёд с защёлкой транспорта.
    NotaNext,
    /// Пауза-защёлка: не отжимает Play.
    NotaPause,
    /// Клавиша СШП (система шумопонижения): защёлкивается при включении и
    /// отжимается при выключении. Включённая СШП режет высокие частоты по
    /// кривой декодера Dolby B, глубина — регулятор «СШП».
    NotaNoise,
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
    /// Добавить треки из папок ПК (рекурсивный поиск аудиофайлов).
    PlAddTracks,
    /// Сохранить текущий плейлист в файл (M3U).
    PlSaveAs,
    /// Очистить плейлист от всех треков.
    PlClear,
    /// Добавить выбранные папки библиотеки в плейлист.
    LibAddSelected,
    /// Открыть системный проводник для выбора папок вне библиотеки.
    LibBrowse,
    /// Перезапустить поиск папок с аудиофайлами.
    LibRefresh,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaybackState {
    Playing,
    Paused,
    Stopped,
}

/// Состояние питания главного окна.
///
/// Прибор «включается» как настоящий: сначала самотест стрелок VU, затем
/// разгорается ЖК-дисплей и снизу вверх поднимается спектр. При выключении
/// всё гаснет в обратном порядке.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerState {
    /// Питание выключено: ЖК-дисплей тёмный, стрелки в покое.
    Off,
    /// Идёт анимация включения.
    Booting,
    /// Прибор включён.
    On,
    /// Идёт анимация выключения.
    ShuttingDown,
}

#[derive(Clone, Copy)]
struct ButtonSpec {
    rect: [f32; 4],
    normal: &'static str,
    hover: &'static str,
    pressed: &'static str,
    action: ButtonAction,
}

const MAIN_BUTTONS: [ButtonSpec; 17] = [
    // Кнопка питания: единственная, которая работает при выключенном
    // приборе — она и включает его.
    ButtonSpec {
        rect: [49.0, 50.0, 130.0, 48.0],
        normal: "on_off",
        hover: "on_off",
        pressed: "on_off_pressed",
        action: ButtonAction::Power,
    },
    // Верхняя панель: кассетный режим, плейлист, случайный порядок и закрытие.
    ButtonSpec {
        rect: [103.0, 1033.0, 50.0, 50.0],
        normal: "kassette_button",
        hover: "kassette_button",
        pressed: "kassette_button_pressed",
        action: ButtonAction::ToggleKassette,
    },
    ButtonSpec {
        rect: [103.0, 908.0, 50.0, 50.0],
        normal: "playlist_button",
        hover: "playlist_button",
        pressed: "playlist_button_pressed",
        action: ButtonAction::TogglePlaylist,
    },
    ButtonSpec {
        rect: [229.0, 1033.0, 50.0, 50.0],
        normal: "random_button",
        hover: "random_button",
        pressed: "random_button_pressed",
        action: ButtonAction::ToggleShuffle,
    },
    ButtonSpec {
        rect: [2919.0, 41.0, 41.0, 40.0],
        normal: "main_btn_close",
        hover: "main_btn_close",
        pressed: "main_btn_close_pressed",
        action: ButtonAction::Close,
    },
    // Транспорт: четыре круглые кнопки 131×131 по нижнему краю.
    ButtonSpec {
        rect: [2036.0, 909.0, 131.0, 131.0],
        normal: "main_btn_prev",
        hover: "main_btn_prev",
        pressed: "main_btn_prev_pressed",
        action: ButtonAction::Previous,
    },
    ButtonSpec {
        rect: [2270.0, 909.0, 131.0, 131.0],
        normal: "main_btn_play_pause",
        hover: "main_btn_play_pause",
        pressed: "main_btn_play_pause_pressed",
        action: ButtonAction::TogglePlayPause,
    },
    ButtonSpec {
        rect: [2505.0, 909.0, 131.0, 131.0],
        normal: "main_btn_next",
        hover: "main_btn_next",
        pressed: "main_btn_next_pressed",
        action: ButtonAction::Next,
    },
    ButtonSpec {
        rect: [2739.0, 909.0, 131.0, 131.0],
        normal: "main_btn_stop_eject",
        hover: "main_btn_stop_eject",
        pressed: "main_btn_stop_eject_pressed",
        action: ButtonAction::StopEject,
    },
    // Баланс.
    ButtonSpec {
        rect: [461.0, 929.0, 90.0, 90.0],
        normal: "main_btn_balance_left",
        hover: "main_btn_balance_left",
        pressed: "main_btn_balance_left_pressed",
        action: ButtonAction::BalanceLeft,
    },
    ButtonSpec {
        rect: [651.0, 929.0, 90.0, 90.0],
        normal: "main_btn_balance_right",
        hover: "main_btn_balance_right",
        pressed: "main_btn_balance_right_pressed",
        action: ButtonAction::BalanceRight,
    },
    // Громкость.
    ButtonSpec {
        rect: [917.0, 931.0, 89.0, 90.0],
        normal: "main_btn_volume_down",
        hover: "main_btn_volume_down",
        pressed: "main_btn_volume_down_pressed",
        action: ButtonAction::VolumeDown,
    },
    ButtonSpec {
        rect: [1106.0, 933.0, 90.0, 91.0],
        normal: "main_btn_volume_up",
        hover: "main_btn_volume_up",
        pressed: "main_btn_volume_up_pressed",
        action: ButtonAction::VolumeUp,
    },
    // Тембр: бас.
    ButtonSpec {
        rect: [1458.0, 846.0, 79.0, 80.0],
        normal: "main_btn_bass_up",
        hover: "main_btn_bass_up",
        pressed: "main_btn_bass_up_pressed",
        action: ButtonAction::BassUp,
    },
    ButtonSpec {
        rect: [1458.0, 1022.0, 78.0, 79.0],
        normal: "main_btn_bass_down",
        hover: "main_btn_bass_down",
        pressed: "main_btn_bass_down_pressed",
        action: ButtonAction::BassDown,
    },
    // Тембр: высокие.
    ButtonSpec {
        rect: [1712.0, 846.0, 79.0, 80.0],
        normal: "main_btn_treble_up",
        hover: "main_btn_treble_up",
        pressed: "main_btn_treble_up_pressed",
        action: ButtonAction::TrebleUp,
    },
    ButtonSpec {
        rect: [1712.0, 1022.0, 79.0, 80.0],
        normal: "main_btn_treble_down",
        hover: "main_btn_treble_down",
        pressed: "main_btn_treble_down_pressed",
        action: ButtonAction::TrebleDown,
    },
];

const PLAYLIST_BUTTONS: [ButtonSpec; 9] = [
    // Добавление треков из папок: открывает окно библиотеки, где показаны
    // только каталоги с аудиофайлами.
    ButtonSpec {
        rect: [134.0, 2696.0, 131.0, 131.0],
        normal: "pl_btn_tracks_add",
        hover: "pl_btn_tracks_add",
        pressed: "pl_btn_tracks_add_pressed",
        action: ButtonAction::PlAddTracks,
    },
    // Загрузка сохранённого плейлиста (M3U/M3U8).
    ButtonSpec {
        rect: [372.0, 2696.0, 131.0, 131.0],
        normal: "pl_btn_add",
        hover: "pl_btn_add",
        pressed: "pl_btn_add_pressed",
        action: ButtonAction::PlAdd,
    },
    // Сохранение текущего плейлиста в M3U8 («Save as»).
    ButtonSpec {
        rect: [2333.0, 2696.0, 131.0, 131.0],
        normal: "pl_btn_save_ass",
        hover: "pl_btn_save_ass",
        pressed: "pl_btn_save_ass_pressed",
        action: ButtonAction::PlSaveAs,
    },
    // Очистка плейлиста от всех треков (слой `pl_btn_clear` в PSD).
    ButtonSpec {
        rect: [2093.0, 2698.0, 131.0, 131.0],
        normal: "pl_btn_clear",
        hover: "pl_btn_clear",
        pressed: "pl_btn_clear_pressed",
        action: ButtonAction::PlClear,
    },
    ButtonSpec {
        rect: [2504.0, 37.0, 50.0, 47.0],
        normal: "pl_btn_close",
        hover: "pl_btn_close",
        pressed: "pl_btn_close_pressed",
        action: ButtonAction::Close,
    },
    ButtonSpec {
        rect: [903.0, 2768.0, 90.0, 90.0],
        normal: "pl_btn_mini_prev",
        hover: "pl_btn_mini_prev",
        pressed: "pl_btn_mini_prev_pressed",
        action: ButtonAction::Previous,
    },
    ButtonSpec {
        rect: [1134.0, 2771.0, 90.0, 90.0],
        normal: "pl_btn_mini_play_pause",
        hover: "pl_btn_mini_play_pause",
        pressed: "pl_btn_mini_play_pause_pressed",
        action: ButtonAction::TogglePlayPause,
    },
    ButtonSpec {
        rect: [1365.0, 2771.0, 90.0, 90.0],
        normal: "pl_btn_mini_next",
        hover: "pl_btn_mini_next",
        pressed: "pl_btn_mini_next_pressed",
        action: ButtonAction::Next,
    },
    ButtonSpec {
        rect: [1598.0, 2771.0, 90.0, 90.0],
        normal: "pl_btn_mini_stop",
        hover: "pl_btn_mini_stop",
        pressed: "pl_btn_mini_stop_pressed",
        action: ButtonAction::Stop,
    },
];

/// Кнопки окна «Библиотека». Используют те же кружки и иконки, что и
/// плейлист; подписи под ними рисуются текстовым слоем.
const LIBRARY_BUTTONS: [ButtonSpec; 4] = [
    // Добавить выбранные папки в плейлист (иконка папки с плюсом).
    ButtonSpec {
        rect: [134.0, 2696.0, 131.0, 131.0],
        normal: "pl_btn_tracks_add",
        hover: "pl_btn_tracks_add",
        pressed: "pl_btn_tracks_add_pressed",
        action: ButtonAction::LibAddSelected,
    },
    // Выбрать папку через системный проводник (иконка плюса).
    ButtonSpec {
        rect: [372.0, 2696.0, 131.0, 131.0],
        normal: "pl_btn_add",
        hover: "pl_btn_add",
        pressed: "pl_btn_add_pressed",
        action: ButtonAction::LibBrowse,
    },
    // Повторить поиск папок с аудио (иконка сохранения).
    ButtonSpec {
        rect: [2333.0, 2696.0, 131.0, 131.0],
        normal: "pl_btn_save_ass",
        hover: "pl_btn_save_ass",
        pressed: "pl_btn_save_ass_pressed",
        action: ButtonAction::LibRefresh,
    },
    ButtonSpec {
        rect: [2504.0, 37.0, 50.0, 47.0],
        normal: "pl_btn_close",
        hover: "pl_btn_close",
        pressed: "pl_btn_close_pressed",
        action: ButtonAction::Close,
    },
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum DragTarget {
    PlaylistScroll,
    PlaylistRow { from: usize },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderError {
    Lost,
    Outdated,
    Validation,
}

/// Кадр слоистого окна: текстура, из которой он копируется в память.
///
/// Нужен там, где поверхность окна умеет только `Opaque` (DX12, GL, WARP,
/// часть Vulkan-драйверов): её прозрачные пиксели выводятся чёрными, а «Ноте»
/// нужны прозрачные окна катушек ВНУТРИ силуэта. Слоистое окно
/// (`UpdateLayeredWindow`) получает кадр из памяти и компонует его с рабочим
/// столом по альфа-каналу, то есть ведёт себя как поверхность с premultiplied
/// alpha.
struct LayeredTarget {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    /// Буфер для копирования кадра с GPU.
    buffer: wgpu::Buffer,
    /// Шаг строки в буфере: `copy_texture_to_buffer` требует кратность 256.
    padded_row: u32,
    size: PhysicalSize<u32>,
    /// Кадр без выравнивания строк: BGRA, premultiplied alpha.
    pixels: Vec<u8>,
}

impl LayeredTarget {
    fn new(device: &wgpu::Device, format: wgpu::TextureFormat, size: PhysicalSize<u32>) -> Self {
        let width = size.width.max(1);
        let height = size.height.max(1);
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("layered frame"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let row_bytes = width * 4;
        let padded_row = row_bytes.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
            * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("layered readback"),
            size: padded_row as u64 * height as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        Self {
            texture,
            view,
            buffer,
            padded_row,
            size: PhysicalSize::new(width, height),
            pixels: vec![0; row_bytes as usize * height as usize],
        }
    }
}
