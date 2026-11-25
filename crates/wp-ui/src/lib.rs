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
    /// (`pressed_on.mp3`) и не меняют ни защёлки, ни звук.
    NotaKey(NotaKey),
    /// Кнопка сброса ленточного счётчика: ставит его в «000».
    NotaCounterReset,
    /// Новая кнопка Stop: снимает защёлки Record/Prev/Play/Next.
    NotaStop,
    /// Перемотка назад с защёлкой транспорта.
    NotaPrev,
    /// Воспроизведение с защёлкой транспорта.
    NotaPlay,
    /// Перемотка вперёд с защёлкой транспорта.
    NotaNext,
    /// Пауза-защёлка: не отжимает Play.
    NotaPause,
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

/// Механическая защёлка транспорта «Ноты».
///
/// Record стоит отдельно: он не входит в эту группу и снимается только
/// кнопкой Stop. Prev/Play/Next взаимно исключают друг друга.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NotaTransport {
    #[default]
    None,
    Prev,
    Play,
    Next,
}

/// Маленькая клавиша «Ноты»: переключатели дорожек и каналов.
///
/// У клавиш нет защёлки и собственной функции — они только щёлкают, как
/// механика оригинала (`pressed_on.mp3`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotaKey {
    /// «1-4» — дорожки 1–4.
    OneFour,
    /// «3-2» — дорожки 3–2.
    ThreeTwo,
    /// «00» (слой `oo`).
    ZeroZero,
    /// Канал 1.
    One,
    /// Канал 2.
    Two,
    /// Канал 3.
    Three,
    /// Канал 4.
    Four,
}

/// Снимок механических защёлок «Ноты» для приложения.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotaStatus {
    pub power_on: bool,
    pub record: bool,
    pub transport: NotaTransport,
    pub paused: bool,
    pub speed_19: bool,
}

impl Default for NotaStatus {
    fn default() -> Self {
        Self {
            power_on: false,
            record: false,
            transport: NotaTransport::None,
            paused: false,
            speed_19: true,
        }
    }
}

/// Что произошло после нажатия клавиши «Ноты».
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NotaPress {
    /// Щёлкнуть `pressed.mp3` (большая кнопка, кроме Stop).
    pub pressed: bool,
    /// Щёлкнуть `stop.mp3` (Stop или переключение транспорта).
    pub stop: bool,
    /// Щёлкнуть `pressed_on.mp3` (кнопка «СЕТЬ» и маленькие клавиши).
    pub power: bool,
    /// Состояние защёлок после нажатия.
    pub status: NotaStatus,
    /// Изменилось ли состояние (нужен пересинхрон аудио).
    pub changed: bool,
}

/// Состояние мини-окна «Нота-202».
struct NotaState {
    angle_left: f32,
    angle_right: f32,
    /// Угловые скорости катушек на последнем кадре вращения. По ним мотор
    /// «отпускают»: катушка получает инерционный кивок в свою сторону.
    spin_left: f32,
    spin_right: f32,
    /// Подписанная амплитуда инерционного кивка каждой катушки.
    ///
    /// Знак задаёт первый выброс (против хода ленты), поэтому амплитуды
    /// хранятся отдельно от углов: [`nota_advance_reels`] прибавляет к углу
    /// только приращение кивка и не путает его с накопленным оборотом.
    wobble_left: f32,
    wobble_right: f32,
    /// Время с момента остановки. `>= NOTA_WOBBLE_PERIOD` — кивок доигран.
    wobble_time: f32,
    /// Положение регуляторов «СПРОИЗВЕДЕНИЕ» каналов I и II (0..1).
    ///
    /// Это уровни каналов поверх общей громкости плеера, поэтому по умолчанию
    /// они полные: аудиодвижок один на все окна, и нулевой уровень в мини-режиме
    /// заглушил бы и главное окно.
    play_levels: [f32; 2],
    /// Положение регуляторов «ЗАПИСЬ» каналов I и II (0..1).
    ///
    /// Записи в плеере нет, поэтому пока двигаются только ручки — звук эти
    /// уровни не трогают.
    record_levels: [f32; 2],
    /// Лента заправлена: в плейлисте есть хотя бы один трек.
    ///
    /// Пустой магнитофон — это прибор без катушек и без плёнки: их спрайты не
    /// рисуются, мотору нечего крутить, а счётчик стоит. Состояние ведёт
    /// приложение по плейлисту (см. `Renderer::set_nota_tracks`).
    has_tracks: bool,
    /// Локальное питание окна: лампа, шкалы и катушки.
    power_on: bool,
    /// Выбрана скорость 19,05 см/с (иначе 9,53).
    speed_19: bool,
    /// Кнопка «запись» зафиксирована.
    recording: bool,
    /// Защёлка транспорта Prev/Play/Next.
    transport: NotaTransport,
    /// Пауза-защёлка: Play при этом остаётся нажатым.
    paused: bool,
    /// Показание ленточного счётчика в цифрах (0..1000).
    ///
    /// Дробная часть — это текущий угол поворота лент: целая часть задаёт
    /// цифру, дробная — насколько она сдвинута к следующей. Счётчик идёт от
    /// правой (принимающей) катушки: вперёд — вверх, при Rewind — назад.
    counter: f32,
}

impl NotaState {
    fn new() -> Self {
        Self {
            angle_left: 0.0,
            angle_right: 0.0,
            spin_left: 0.0,
            spin_right: 0.0,
            wobble_left: 0.0,
            wobble_right: 0.0,
            wobble_time: NOTA_WOBBLE_PERIOD,
            play_levels: [1.0, 1.0],
            record_levels: [1.0, 1.0],
            // Лента по умолчанию заправлена: приложение сразу выставляет
            // состояние по плейлисту (см. `Renderer::set_nota_tracks`), а до
            // этого прибор выглядит собранным, а не разобранным.
            has_tracks: true,
            // Питание у магнитофона общее с главным окном: приложение
            // выставляет его при открытии окна (см. `Renderer::set_nota_power`).
            // Сам по себе магнитофон обесточен, как и положено выключенному
            // прибору.
            power_on: false,
            speed_19: true,
            recording: false,
            transport: NotaTransport::None,
            paused: false,
            counter: 0.0,
        }
    }

    fn status(&self) -> NotaStatus {
        NotaStatus {
            power_on: self.power_on,
            record: self.recording,
            transport: self.transport,
            paused: self.paused,
            speed_19: self.speed_19,
        }
    }

    /// Положение регулятора `index` из [`NOTA_KNOBS`] (0..1).
    fn knob_level(&self, index: usize) -> f32 {
        let Some(spec) = NOTA_KNOBS.get(index) else {
            return 0.0;
        };
        if spec.record {
            self.record_levels[spec.channel]
        } else {
            self.play_levels[spec.channel]
        }
    }

    /// Ставит регулятор `index` из [`NOTA_KNOBS`] в положение 0..1.
    fn set_knob_level(&mut self, index: usize, level: f32) {
        let Some(spec) = NOTA_KNOBS.get(index) else {
            return;
        };
        let level = level.clamp(0.0, 1.0);
        if spec.record {
            self.record_levels[spec.channel] = level;
        } else {
            self.play_levels[spec.channel] = level;
        }
    }
}

/// Механическая логика клавиш «Ноты».
///
/// Вынесена из `Renderer`, чтобы её можно было проверять без GPU. Клавиши —
/// механика: они щёлкают и защёлкиваются независимо от питания. Обесточены
/// только звук и мотор, поэтому вращение катушек проверяет
/// [`nota_advance_reels`], а не эта функция.
fn nota_apply(nota: &mut NotaState, action: ButtonAction) -> NotaPress {
    let before = nota.status();
    let mut press = NotaPress {
        status: before,
        ..NotaPress::default()
    };

    if action == ButtonAction::NotaPower {
        nota.power_on = !nota.power_on;
        press.power = true;
    } else {
        match action {
            ButtonAction::NotaRecord => {
                // Повторное нажатие уже защёлкнутой клавиши ничего не делает.
                if !nota.recording {
                    nota.recording = true;
                    press.pressed = true;
                }
            }
            ButtonAction::NotaPrev | ButtonAction::NotaPlay | ButtonAction::NotaNext => {
                let next = match action {
                    ButtonAction::NotaPrev => NotaTransport::Prev,
                    ButtonAction::NotaPlay => NotaTransport::Play,
                    _ => NotaTransport::Next,
                };
                if nota.transport != next {
                    // Перещёлкивание с одной активной клавиши на другую —
                    // только stop.mp3; нажатие свободной клавиши — pressed.mp3.
                    if nota.transport == NotaTransport::None {
                        press.pressed = true;
                    } else {
                        press.stop = true;
                    }
                    nota.transport = next;
                }
            }
            ButtonAction::NotaStop => {
                // Stop — единственная клавиша, которая всегда щёлкает
                // собственным звуком, даже если снимать нечего.
                press.stop = true;
                nota.recording = false;
                nota.transport = NotaTransport::None;
                // Пауза и скорости под Stop не попадают: он их не трогает.
            }
            ButtonAction::NotaPause => {
                nota.paused = !nota.paused;
                // Правая группа щёлкает pressed.mp3 и при нажатии, и при отжатии.
                press.pressed = true;
            }
            ButtonAction::NotaSpeed9 | ButtonAction::NotaSpeed19 => {
                let nineteen = action == ButtonAction::NotaSpeed19;
                if nota.speed_19 != nineteen {
                    nota.speed_19 = nineteen;
                    // Переключение скорости — stop.mp3 плюс щелчок новой клавиши.
                    press.stop = true;
                    press.pressed = true;
                }
            }
            ButtonAction::NotaKey(_) => {
                // Маленькие клавиши — чистая механика: щёлкают, но ничего не
                // переключают, поэтому защёлки остаются прежними.
                press.power = true;
            }
            ButtonAction::NotaCounterReset => {
                // Сброс — механическая кнопка: счётчик возвращается в «000»,
                // а щелчок звучит независимо от того, было ли что сбрасывать.
                nota.counter = 0.0;
                press.pressed = true;
            }
            _ => {}
        }
    }

    press.status = nota.status();
    press.changed = press.status != before;
    press
}

/// Поднят ли механизм верхней панели.
///
/// Слой `on_mechanism_without_power_supply` приводится в движение защёлкой
/// Play, а не питанием: прижимной ролик и головки поднимаются механикой, и
/// в оригинале их видно даже с выключенной сетью. Prev/Next механизм не
/// поднимают — при перемотке лента отведена от головок, а пауза клавишу Play
/// не отпускает, поэтому механизм на паузе остаётся поднятым.
fn nota_mechanism_lifted(nota: &NotaState) -> bool {
    nota.transport == NotaTransport::Play
}

/// Вращение катушек по текущей защёлке транспорта.
///
/// Положительный угол — по часовой стрелке (ось Y направлена вниз), значит
/// прямой ход — отрицательные углы, против часовой стрелки. Лента идёт от
/// подающей катушки к принимающей, поэтому обе катушки всегда крутятся в одну
/// сторону, а быстрее идёт принимающая: при Play/FF это правая (её рулон
/// тоньше — в четыре раза быстрее левой), при Rewind — левая. Перемотка крутит
/// катушки в двадцать один раз быстрее воспроизведения. Остановка не обрывает
/// вращение мгновенно: [`nota_settle_reels`] доигрывает инерционный кивок.
///
/// Катушек может и не быть: на пустом плейлисте их спрайты не рисуются, но
/// прижимные шайбы с винтами остаются на приборе, и мотор гонит те же углы
/// вхолостую — иначе защёлкнутый Play выглядит как сломанный механизм.
/// Счётчик при этом стоит: он считает метраж протянутой ленты, а не обороты
/// вала, и без заправленной ленты считать нечего.
fn nota_advance_reels(nota: &mut NotaState, dt_secs: f32) -> bool {
    if !nota.power_on {
        // Обесточенный мотор не тянет ленту — кивок тоже замирает.
        nota.spin_left = 0.0;
        nota.spin_right = 0.0;
        nota.wobble_time = NOTA_WOBBLE_PERIOD;
        return false;
    }
    let base = if nota.speed_19 {
        NOTA_REEL_SPEED_19
    } else {
        NOTA_REEL_SPEED_9
    };
    // Знак общий для обеих катушек: лента не может наматываться на одну и
    // сматываться с другой при вращении в разные стороны.
    let spin = match nota.transport {
        // Пауза останавливает только Play; перемотку она не трогает.
        NotaTransport::Play if nota.paused => None,
        NotaTransport::Play | NotaTransport::Next => Some((-base * 0.5, -base * 2.0)),
        NotaTransport::Prev => Some((base, base * 0.5)),
        NotaTransport::None => None,
    };
    let Some((left, right)) = spin else {
        return nota_settle_reels(nota, dt_secs);
    };
    let wind = if nota.transport == NotaTransport::Play {
        1.0
    } else {
        NOTA_WIND_FACTOR
    };
    let (left, right) = (left * wind, right * wind);

    // Мотор снова держит ленту: недокрученный кивок обрывается.
    nota.wobble_left = 0.0;
    nota.wobble_right = 0.0;
    nota.wobble_time = NOTA_WOBBLE_PERIOD;
    nota.spin_left = left;
    nota.spin_right = right;
    nota.angle_left = (nota.angle_left + dt_secs * left) % TAU;
    nota.angle_right = (nota.angle_right + dt_secs * right) % TAU;
    // Счётчик механически связан с принимающей катушкой: один её оборот —
    // одна цифра. Знак берём от направления ленты, а не от знака угла: при
    // прямом ходе правая катушка крутится против часовой стрелки, при
    // Rewind — по часовой, поэтому `-right` даёт рост вперёд и спад назад.
    // Инерционный кивок после остановки в счётчик не попадает — он живёт в
    // `nota_settle_reels`. Без ленты счётчик не идёт: оси крутятся вхолостую.
    if nota.has_tracks {
        let delta = -(dt_secs * right) / TAU;
        nota.counter = (nota.counter + delta).rem_euclid(NOTA_COUNTER_MODULUS);
    }
    true
}

/// Доигрывает инерционный кивок катушек после остановки.
///
/// Катушка не встаёт как вкопанная: её чуть отбрасывает против хода ленты,
/// потом отпускает в сторону ленты, и на этом она успокаивается. Амплитуда
/// берётся от угловой скорости на последнем кадре вращения, поэтому быстрая
/// перемотка кивает заметнее медленного воспроизведения. Период и затухание
/// сжаты в [`NOTA_WOBBLE_SPEEDUP`] раз, поэтому после перемотки кивок гаснет
/// за 0,1 с. Кивок начинается прямо на кадре остановки: пустого тика между
/// Stop и доигрышем нет. Возвращает `true`, пока кивок двигает катушки и окно
/// нужно перерисовать.
fn nota_settle_reels(nota: &mut NotaState, dt_secs: f32) -> bool {
    if nota.wobble_time >= NOTA_WOBBLE_PERIOD {
        if nota.spin_left == 0.0 && nota.spin_right == 0.0 {
            return false;
        }
        // Кивок заводится в том же кадре, что и остановка: пустого тика
        // между Stop и инерцией нет, иначе катушки замирают на кадр и
        // доигрыш приходит с запозданием. Смещение считается от нуля, так
        // что скачка на кадре остановки всё равно не видно.
        nota.wobble_left = -nota.spin_left.signum() * nota_wobble_amplitude(nota.spin_left);
        nota.wobble_right = -nota.spin_right.signum() * nota_wobble_amplitude(nota.spin_right);
        nota.spin_left = 0.0;
        nota.spin_right = 0.0;
        nota.wobble_time = 0.0;
    }

    let from = nota.wobble_time;
    let to = from + dt_secs;
    let d_left = nota_wobble_offset(nota.wobble_left, from, to);
    let d_right = nota_wobble_offset(nota.wobble_right, from, to);
    nota.angle_left = (nota.angle_left + d_left) % TAU;
    nota.angle_right = (nota.angle_right + d_right) % TAU;
    nota.wobble_time = to;
    true
}

/// Амплитуда кивка по угловой скорости катушки в момент остановки.
fn nota_wobble_amplitude(velocity: f32) -> f32 {
    (velocity.abs() * NOTA_WOBBLE_GAIN).clamp(NOTA_WOBBLE_MIN, NOTA_WOBBLE_MAX)
}

/// Приращение кивка за отрезок `from..to` (затухающая синусоида).
///
/// В начале периода синус уводит катушку против хода ленты, во второй
/// половине — по ходу; в конце периода синус возвращается в ноль, и катушка
/// окончательно встаёт.
fn nota_wobble_offset(amplitude: f32, from: f32, to: f32) -> f32 {
    if amplitude == 0.0 {
        return 0.0;
    }
    let at = |t: f32| {
        let t = t.clamp(0.0, NOTA_WOBBLE_PERIOD);
        amplitude * (TAU * t / NOTA_WOBBLE_PERIOD).sin() * (-t / NOTA_WOBBLE_DECAY).exp()
    };
    at(to) - at(from)
}

/// Подтягивает защёлки «Ноты» к реальному состоянию проигрывателя.
///
/// Мини-режим открывается поверх уже работающего плеера: музыка может играть,
/// хотя клавиши магнитофона ещё не нажаты. Без этой синхронизации катушки
/// стоят под музыку, а клавиша Play не подсвечена. Перемотка (Prev/Next) не
/// трогается — её ведёт приложение. Питание тоже остаётся за приложением:
/// оно общее с главным окном (см. `Renderer::set_nota_power`), поэтому здесь
/// защёлка сети не включается. Вызывается при открытии окна, поэтому с
/// логикой клавиш не спорит.
///
/// Возвращает `true`, если защёлки изменились и спрайты нужно пересобрать.
fn nota_sync_latches(nota: &mut NotaState, playback: PlaybackState) -> bool {
    let before = nota.status();
    match (playback, nota.transport) {
        // Плеер играет или стоит на паузе, а защёлки свободны — фиксируем Play.
        (PlaybackState::Playing | PlaybackState::Paused, NotaTransport::None) => {
            nota.transport = NotaTransport::Play;
            nota.paused = playback == PlaybackState::Paused;
        }
        // Play уже защёлкнут: пауза магнитофона повторяет паузу плеера.
        (PlaybackState::Playing, NotaTransport::Play) => nota.paused = false,
        (PlaybackState::Paused, NotaTransport::Play) => nota.paused = true,
        // Плеер остановлен, а Play остался защёлкнутым с прошлого раза.
        (PlaybackState::Stopped, NotaTransport::Play) => {
            nota.transport = NotaTransport::None;
            nota.paused = false;
        }
        _ => {}
    }
    nota.status() != before
}

/// Двигается ли механика «Ноты» прямо сейчас.
///
/// Катушки крутятся по защёлке транспорта (Play с паузой не в счёт) или
/// доигрывают инерционный кивок после остановки. Пока это так, окно нужно
/// перерисовывать на каждом тике индикаторов — даже если звука нет вовсе
/// (пустой плейлист, мотор крутит оси вхолостую).
fn nota_mechanism_moving(nota: &NotaState) -> bool {
    if !nota.power_on {
        // Обесточенный мотор не тянет ленту, кивок тоже замирает.
        return false;
    }
    let spinning = match nota.transport {
        NotaTransport::Play => !nota.paused,
        NotaTransport::Prev | NotaTransport::Next => true,
        NotaTransport::None => false,
    };
    spinning || nota.wobble_time < NOTA_WOBBLE_PERIOD
}

/// Кнопки катушечного магнитофона «Нота-202 стерео».
///
/// Прямоугольники — общие полотна нормального и нажатого слоёв PSD
/// (см. `python tools/export_nota_window.py --table-only`). Спрайты рисуются
/// по альфа-каналу, поэтому сдвиг нажатой копии внутри полотна не двигает
/// кнопку на экране.
const NOTA_BUTTONS: [ButtonSpec; 17] = [
    ButtonSpec {
        rect: [237.0, 1596.0, 135.0, 265.0],
        normal: "nota_recording",
        hover: "nota_recording_pressed",
        pressed: "nota_recording_pressed",
        action: ButtonAction::NotaRecord,
    },
    ButtonSpec {
        rect: [375.0, 1594.0, 150.0, 255.0],
        normal: "nota_prev",
        hover: "nota_prev_pressed",
        pressed: "nota_prev_pressed",
        action: ButtonAction::NotaPrev,
    },
    ButtonSpec {
        rect: [518.0, 1594.0, 130.0, 248.0],
        normal: "nota_play",
        hover: "nota_play_pressed",
        pressed: "nota_play_pressed",
        action: ButtonAction::NotaPlay,
    },
    ButtonSpec {
        rect: [663.0, 1594.0, 125.0, 262.0],
        normal: "nota_next",
        hover: "nota_next_pressed",
        pressed: "nota_next_pressed",
        action: ButtonAction::NotaNext,
    },
    ButtonSpec {
        rect: [1792.0, 1585.0, 119.0, 271.0],
        normal: "nota_pause",
        hover: "nota_pause_pressed",
        pressed: "nota_pause_pressed",
        action: ButtonAction::NotaPause,
    },
    ButtonSpec {
        rect: [1931.0, 1586.0, 129.0, 278.0],
        normal: "nota_speed_9",
        hover: "nota_speed_9_pressed",
        pressed: "nota_speed_9_pressed",
        action: ButtonAction::NotaSpeed9,
    },
    ButtonSpec {
        rect: [2081.0, 1586.0, 126.0, 256.0],
        normal: "nota_speed_19",
        hover: "nota_speed_19_pressed",
        pressed: "nota_speed_19_pressed",
        action: ButtonAction::NotaSpeed19,
    },
    // Маленькие клавиши-переключатели: layout тот же, что у остальных кнопок
    // (общее полотно нормального и нажатого слоёв), но без защёлки.
    ButtonSpec {
        rect: [259.0, 2124.0, 91.0, 89.0],
        normal: "nota_key_1_4",
        hover: "nota_key_1_4_pressed",
        pressed: "nota_key_1_4_pressed",
        action: ButtonAction::NotaKey(NotaKey::OneFour),
    },
    ButtonSpec {
        rect: [259.0, 2262.0, 91.0, 89.0],
        normal: "nota_key_3_2",
        hover: "nota_key_3_2_pressed",
        pressed: "nota_key_3_2_pressed",
        action: ButtonAction::NotaKey(NotaKey::ThreeTwo),
    },
    ButtonSpec {
        rect: [259.0, 2399.0, 91.0, 89.0],
        normal: "nota_key_00",
        hover: "nota_key_00_pressed",
        pressed: "nota_key_00_pressed",
        action: ButtonAction::NotaKey(NotaKey::ZeroZero),
    },
    ButtonSpec {
        rect: [1045.0, 2512.0, 73.0, 80.0],
        normal: "nota_key_1",
        hover: "nota_key_1_pressed",
        pressed: "nota_key_1_pressed",
        action: ButtonAction::NotaKey(NotaKey::One),
    },
    ButtonSpec {
        rect: [1185.0, 2510.0, 72.0, 81.0],
        normal: "nota_key_2",
        hover: "nota_key_2_pressed",
        pressed: "nota_key_2_pressed",
        action: ButtonAction::NotaKey(NotaKey::Two),
    },
    ButtonSpec {
        rect: [1324.0, 2511.0, 73.0, 83.0],
        normal: "nota_key_3",
        hover: "nota_key_3_pressed",
        pressed: "nota_key_3_pressed",
        action: ButtonAction::NotaKey(NotaKey::Three),
    },
    ButtonSpec {
        rect: [1464.0, 2513.0, 73.0, 83.0],
        normal: "nota_key_4",
        hover: "nota_key_4_pressed",
        pressed: "nota_key_4_pressed",
        action: ButtonAction::NotaKey(NotaKey::Four),
    },
    // Новая клавиша Stop над транспортом: снимает Record/Prev/Play/Next.
    ButtonSpec {
        rect: [382.0, 1413.0, 286.0, 101.0],
        normal: "nota_stop",
        hover: "nota_stop_pressed",
        pressed: "nota_stop_pressed",
        action: ButtonAction::NotaStop,
    },
    // «СЕТЬ» — питание мини-окна: зажигает шкалы, лампу и катушки.
    ButtonSpec {
        rect: [2228.0, 1774.0, 86.0, 82.0],
        normal: "nota_power",
        hover: "nota_power_pressed",
        pressed: "nota_power_pressed",
        action: ButtonAction::NotaPower,
    },
    // Сброс ленточного счётчика в «000». Кнопка стоит справа от окна
    // счётчика; нажатый слой лежит внутри того же полотна, поэтому клик её
    // не сдвигает.
    ButtonSpec {
        rect: [1365.0, 1143.0, 46.0, 46.0],
        normal: "nota_counter_reset",
        hover: "nota_counter_reset_pressed",
        pressed: "nota_counter_reset_pressed",
        action: ButtonAction::NotaCounterReset,
    },
];

// ── «Нота-202»: геометрия динамических узлов ───────────────────────────────

/// Катушки: полотно слоя и ось вращения (центр видимого диска).
const NOTA_REEL_LEFT: [f32; 4] = [0.0, 49.0, 1266.0, 1266.0];
const NOTA_REEL_RIGHT: [f32; 4] = [1325.0, 73.0, 1239.0, 1239.0];
const NOTA_REEL_LEFT_PIVOT: [f32; 2] = [633.0, 682.0];
const NOTA_REEL_RIGHT_PIVOT: [f32; 2] = [1942.0, 692.5];
/// Катушки и их оси — для силуэта окна: катушки свисают за корпус, поэтому
/// оконный регион должен включать диски, которые они заметают.
const NOTA_REEL_SHAPE_SPRITES: [(&str, [f32; 4], [f32; 2]); 2] = [
    ("nota_reel_left.png", NOTA_REEL_LEFT, NOTA_REEL_LEFT_PIVOT),
    (
        "nota_reel_right.png",
        NOTA_REEL_RIGHT,
        NOTA_REEL_RIGHT_PIVOT,
    ),
];
/// Запас к силуэту катушки, design-единицы: перекрывает сглаживание кромки
/// спрайта и смещение оси вращения от центра видимого диска.
const NOTA_REEL_SHAPE_MARGIN: f32 = 3.0;
/// Плёнка: две ветви от катушек к головкам — нижняя (от левой катушки) и
/// правая (подъём к правой). В PSD она лежит над корпусом и под катушками,
/// поэтому рисуется после фона и до катушек. Плёнка намотана на катушки:
/// без треков в плейлисте нет ни того, ни другого (см. `NotaState::has_tracks`).
const NOTA_TAPE_LEFT: [f32; 4] = [372.0, 1242.0, 485.0, 137.0];
const NOTA_TAPE_RIGHT: [f32; 4] = [1718.0, 707.0, 452.0, 663.0];
// Фиксаторы катушек (прижимные шайбы) — лежат поверх катушек.
const NOTA_SPOOL_LEFT: [f32; 4] = [490.0, 545.0, 280.0, 280.0];
const NOTA_SPOOL_RIGHT: [f32; 4] = [1803.0, 544.0, 281.0, 281.0];
// Центральные оси (винты) фиксаторов: крутятся вместе с катушками. Ось
// вращения — центр самого винта: в PSD он смещён относительно геометрического
// центра катушки из-за перспективы снимка, и вращение вокруг центра катушки
// заставило бы винт «ездить» по кругу.
const NOTA_SPOOL_AXIS_LEFT: [f32; 4] = [582.0, 644.0, 56.0, 56.0];
const NOTA_SPOOL_AXIS_RIGHT: [f32; 4] = [1932.0, 643.0, 55.0, 55.0];
const NOTA_SPOOL_AXIS_LEFT_PIVOT: [f32; 2] = [610.0, 672.0];
const NOTA_SPOOL_AXIS_RIGHT_PIVOT: [f32; 2] = [1959.5, 670.5];
// VU: шкала, стрелка, нижний механизм.
const NOTA_VU_LEFT: [f32; 4] = [847.0, 1917.0, 516.0, 384.0];
const NOTA_VU_RIGHT: [f32; 4] = [1242.0, 1936.0, 476.0, 342.0];
const NOTA_NEEDLE_LEFT: [f32; 4] = [1010.0, 2107.0, 100.0, 158.0];
const NOTA_NEEDLE_RIGHT: [f32; 4] = [1378.0, 2104.0, 109.0, 153.0];
const NOTA_NEEDLE_LEFT_PIVOT: [f32; 2] = [1099.4, 2253.0];
const NOTA_NEEDLE_RIGHT_PIVOT: [f32; 2] = [1476.8, 2244.8];
const NOTA_MECHANISM_LEFT: [f32; 4] = [937.0, 2163.0, 330.0, 136.0];
const NOTA_MECHANISM_RIGHT: [f32; 4] = [1318.0, 2159.0, 330.0, 140.0];
/// Подсветка кромки панели (слой `on_effect`): горит только при включённом
/// питании, поэтому лежит отдельно от фона.
const NOTA_ON_EFFECT: [f32; 4] = [888.0, 1504.0, 787.0, 10.0];
/// Механизм под подсветкой (слой `on_mechanism_without_power_supply`). Виден
/// и при выключенном питании — подсветка лишь ложится поверх него.
const NOTA_ON_MECHANISM: [f32; 4] = [881.0, 1506.0, 836.0, 35.0];
/// Красная подсветка лампы «СЕТЬ».
const NOTA_LIGHT_ON: [f32; 4] = [2069.0, 1394.0, 451.0, 439.0];
/// Зона правого клика по логотипу «НОТА» (с запасом вокруг таблички).
const NOTA_LOGO_RECT: [f32; 4] = [990.0, 1585.0, 590.0, 205.0];

// ── «Нота-202»: ленточный счётчик ──────────────────────────────────────────

/// Неподвижный кадр счётчика — тёмная подложка окна (слой `фон_счетчиков`).
///
/// Кадр и ленты рисуются ДО фона: в `main_fon` прорезано окно ровно под них,
/// поэтому фон сам обрезает ленты по кромке окна. Рисовать их после фона
/// нельзя — кадр шире прорези и закрыл бы её металлический борт.
const NOTA_COUNTER_FRAME: [f32; 4] = [1156.0, 1134.0, 191.0, 58.0];
/// Три ленты с цифрами. `place` — степень десяти: 2 — сотни, 1 — десятки,
/// 0 — единицы. Ленты лежат в PSD на своих местах и двигаются только по Y.
const NOTA_COUNTER_STRIPS: [(&str, [f32; 4], u32); 3] = [
    ("nota_counter_3", [1184.0, 1137.0, 32.0, 482.0], 2),
    ("nota_counter_2", [1239.0, 1137.0, 32.0, 482.0], 1),
    ("nota_counter_1", [1296.0, 1137.0, 32.0, 482.0], 0),
];
/// Винты нижней кромки окна: в PSD они лежат выше `main_fon`, то есть
/// рисуются поверх фона.
const NOTA_COUNTER_PINS: [(&str, [f32; 4]); 3] = [
    ("nota_counter_pin_1", [1193.0, 1183.0, 10.0, 7.0]),
    ("nota_counter_pin_2", [1249.0, 1184.0, 10.0, 7.0]),
    ("nota_counter_pin_3", [1305.0, 1184.0, 10.0, 7.0]),
];
/// Длина ленты: на ней ровно один цикл цифр 0..9.
const NOTA_COUNTER_LOOP: f32 = 482.0;
/// Показание счётчика зациклено на 000..999, как у механического счётчика.
const NOTA_COUNTER_MODULUS: f32 = 1000.0;
/// Центры цифр на ленте (Y внутри полотна 32×482). Шаг неровный: рисунок
/// сканировали с реальной ленты, поэтому цифры стоят не строго через 48,2 px.
/// Интерполяция по этим точкам держит цифру точно в окне без рывков.
const NOTA_COUNTER_DIGIT_Y: [f32; 10] = [
    25.5, 75.0, 123.0, 172.0, 219.5, 267.5, 314.5, 361.5, 407.5, 454.5,
];

/// Смещение ленты по Y для непрерывного положения `position` (в цифрах).
///
/// `position = 0` — в окне цифра «0», ровно как в PSD. Рост положения
/// сдвигает ленту вверх: следующая цифра приходит снизу. За концом цикла
/// цифра «9» переходит в «0» через [`NOTA_COUNTER_LOOP`], поэтому смещение
/// зациклено и не даёт скачка на 9→0.
fn nota_counter_offset(position: f32) -> f32 {
    let position = position.rem_euclid(10.0);
    let digit = position.floor() as usize;
    let fraction = position - digit as f32;
    let from = NOTA_COUNTER_DIGIT_Y[digit];
    let to = if digit + 1 < NOTA_COUNTER_DIGIT_Y.len() {
        NOTA_COUNTER_DIGIT_Y[digit + 1]
    } else {
        NOTA_COUNTER_DIGIT_Y[0] + NOTA_COUNTER_LOOP
    };
    let anchor = from + (to - from) * fraction;
    -(anchor - NOTA_COUNTER_DIGIT_Y[0])
}

/// Цифры счётчика для текущего показания: `[сотни, десятки, единицы]`.
///
/// В отрисовке ленты двигаются непрерывно, поэтому целые цифры нужны только
/// тестам и будущим потребителям состояния.
#[cfg(test)]
fn nota_counter_digits(counter: f32) -> [u8; 3] {
    let value = counter.rem_euclid(NOTA_COUNTER_MODULUS).floor() as u16;
    [
        (value / 100) as u8,
        ((value / 10) % 10) as u8,
        (value % 10) as u8,
    ]
}

/// Скорость вращения катушек в радианах в секунду (19,05 см/с быстрее).
const NOTA_REEL_SPEED_19: f32 = 2.2;
const NOTA_REEL_SPEED_9: f32 = 1.15;
/// Во сколько раз быстрее крутятся катушки при перемотке: в двадцать один раз
/// быстрее воспроизведения (на 30% спокойнее прежних тридцати), у каждой
/// катушки своя кратность к её же скорости Play.
const NOTA_WIND_FACTOR: f32 = 21.0;
/// Во сколько раз ускорен инерционный кивок катушек после остановки.
///
/// Период и затухание делятся на эту величину, поэтому форма кивка (первый
/// выброс против хода ленты, второй — по ходу, примерно вдвое слабее) не
/// меняется, а сам доигрыш после перемотки гаснет в пять раз быстрее:
/// 0,1 с вместо прежних 0,5 с.
const NOTA_WOBBLE_SPEEDUP: f32 = 5.0;
/// Инерционный кивок катушек после остановки: одно полное колебание —
/// сначала чуть против хода ленты, затем чуть по ходу и покой.
const NOTA_WOBBLE_PERIOD: f32 = 0.5 / NOTA_WOBBLE_SPEEDUP;
/// Постоянная затухания кивка: второй выброс примерно вдвое слабее первого,
/// и к концу периода катушка окончательно встаёт.
const NOTA_WOBBLE_DECAY: f32 = 0.28 / NOTA_WOBBLE_SPEEDUP;
/// Амплитуда кивка на единицу угловой скорости и её пределы (радианы).
/// Мельче — не видно на 1266-пиксельной катушке, крупнее — уже не «микро».
const NOTA_WOBBLE_GAIN: f32 = 0.006;
const NOTA_WOBBLE_MAX: f32 = 0.05;
const NOTA_WOBBLE_MIN: f32 = 0.008;
/// Стрелки VU ходят в тех же пределах, что и в главном окне.
const NOTA_VU_SWEEP: f32 = VU_SWEEP_RADIANS;

// ── «Нота-202»: регуляторы уровня каналов ──────────────────────────────────
//
// На панели четыре ручки: «ЗАПИСЬ» (I и II канал, слева) и «СПРОИЗВЕДЕНИЕ»
// (I и II канал, справа). В PSD все они стоят в положении «0»: белая метка
// смотрит вниз-влево. Поэтому поворот спрайта вокруг центра диска и есть
// отклонение от нуля — при `level = 0` спрайт рисуется ровно как в PSD, а
// полный ход — [`NOTA_KNOB_SWEEP`] по часовой стрелке до края шкалы «7».

/// Один регулятор панели: полотно слоя и то, что он регулирует.
#[derive(Clone, Copy)]
struct NotaKnobSpec {
    /// Полотно спрайта (bbox слоя PSD после обрезки полей).
    rect: [f32; 4],
    /// Регулятор записи (иначе — воспроизведения).
    record: bool,
    /// Канал: 0 — I, 1 — II.
    channel: usize,
    /// Имя спрайта без `.png`.
    sprite: &'static str,
}

const NOTA_KNOBS: [NotaKnobSpec; 4] = [
    NotaKnobSpec {
        rect: [579.0, 2126.0, 139.0, 139.0],
        record: true,
        channel: 0,
        sprite: "nota_record_one_chanal",
    },
    NotaKnobSpec {
        rect: [577.0, 2411.0, 139.0, 139.0],
        record: true,
        channel: 1,
        sprite: "nota_record_two_chanal",
    },
    NotaKnobSpec {
        rect: [1875.0, 2126.0, 139.0, 139.0],
        record: false,
        channel: 0,
        sprite: "nota_play_one_chanal",
    },
    NotaKnobSpec {
        rect: [1875.0, 2411.0, 139.0, 139.0],
        record: false,
        channel: 1,
        sprite: "nota_play_two_chanal",
    },
];

/// Полный ход регулятора: от метки «0» (положение в PSD) до края шкалы «7».
/// 220° — это путь метки по напечатанной дуге: вниз-влево → влево → вверх →
/// вправо, где и стоит последнее деление.
const NOTA_KNOB_SWEEP: f32 = 220.0 * std::f32::consts::PI / 180.0;

/// Сколько design-единиц мыши перекрывают весь ход регулятора.
///
/// Окно «Ноты» показывается в `base_size` = 512×541 px при design-полотне
/// 2561×2705, то есть 400 design-единиц — это около 80 px экрана: полный ход
/// укладывается в одно уверенное движение мыши вверх или вниз.
const NOTA_KNOB_DRAG_SPAN: f32 = 400.0;

/// Угол поворота спрайта регулятора для уровня `level` (0..1).
fn nota_knob_angle(level: f32) -> f32 {
    level.clamp(0.0, 1.0) * NOTA_KNOB_SWEEP
}

/// Уровень после перетаскивания: `dy` — смещение мыши вверх в design-единицах
/// (ось Y в design-пространстве направлена вниз, поэтому вверх — это `+`).
///
/// Считается от уровня в момент захвата, а не шагами: иначе округление
/// накапливалось бы и ручка «уезжала» от курсора.
fn nota_knob_drag_level(start_level: f32, dy: f32) -> f32 {
    (start_level + dy / NOTA_KNOB_DRAG_SPAN).clamp(0.0, 1.0)
}

/// Захваченный левой клавишей регулятор «Ноты».
#[derive(Clone, Copy)]
struct NotaKnobGrab {
    /// Индекс в [`NOTA_KNOBS`].
    index: usize,
    /// Design-Y курсора в момент захвата.
    start_y: f32,
    /// Уровень в момент захвата: от него и считается смещение.
    start_level: f32,
}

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
    /// Видимая (непрозрачная) часть спрайта внутри его полотна:
    /// `[x, y, w, h]` в пикселях текстуры.
    ///
    /// Прозрачные поля PNG — это рамка слоя из PSD, к рисунку они отношения не
    /// имеют. Поэтому рисуем не полотно, а именно эту область: спрайт попадает
    /// 1:1 в `draw_rect + [x, y]`, и любое поле вокруг него (нажатая кнопка,
    /// подрезанный слой) ничего не растягивает и не сдвигает.
    content: [f32; 4],
}

struct SpriteDraw {
    name: String,
    start: u32,
    count: u32,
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

struct TextLayer {
    _texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
    width: u32,
    height: u32,
    pixels: Vec<u8>,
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
struct ListTextLayout {
    /// Ширина окна, под которую растеризован слой.
    window_width: u32,
    /// Высота окна, под которую растеризован слой.
    window_height: u32,
    /// Верх нижнего блока в пикселях текстуры.
    footer_top: f32,
    /// Сколько строк списка было нарисовано.
    visible_rows: usize,
    /// Прокрутка, при которой рисовались строки.
    scroll: usize,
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
        WindowKind::Library => &LIBRARY_BUTTONS,
        WindowKind::Kassette => &[],
        WindowKind::Nota => &NOTA_BUTTONS,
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

/// Четыре цифры значения 0..9999, старшая — первой. Нужна для индикатора
/// «KBPS»: на четырёх разрядах помещается и 320 кбит/с, и 1411 кбит/с.
fn four_digits(value: u16) -> [u8; 4] {
    let value = value.min(9999);
    [
        (value / 1000) as u8,
        ((value / 100) % 10) as u8,
        ((value / 10) % 10) as u8,
        (value % 10) as u8,
    ]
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

/// Обрезает строку по ширине и добавляет многоточие.
///
/// Нужно для путей в библиотеке: строка рисуется с клипом, но обрыв на
/// середине буквы выглядит как дефект, а многоточие явно показывает, что путь
/// длиннее колонки.
fn truncate_text(font: &Font, text: &str, font_px: f32, max_width: f32) -> String {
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
fn list_rows(design_height: f32) -> usize {
    let footer_top = PL_LIST_BOTTOM + (design_height - PL_BASE_HEIGHT);
    let area = (footer_top - PL_ROW_RECT[1]).max(PL_ROW_RECT[3]);
    ((area / PL_ROW_RECT[3]).floor() as usize).max(1)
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

/// Рисует текст в design-координатах, переводя их в пиксели текстуры.
///
/// `sx`/`sy` — сколько пикселей окна приходится на одну design-единицу.
/// У окон со списком они совпадают, поэтому надписи не «плющит» при
/// изменении высоты окна.
#[allow(clippy::too_many_arguments)]
fn draw_scaled(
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
    lit: bool,
) {
    // Погашенные шкала и механизм лежат в отдельных спрайтах: пока
    // подсветка не разгорелась, прибор выглядит тёмным.
    let (dial, dial_rect) = if lit {
        (spec.dial_name, spec.dial)
    } else {
        (spec.dial_off_name, spec.dial_off)
    };
    let (mechanism, mechanism_rect) = if lit {
        (spec.mechanism_name, spec.mechanism)
    } else {
        (spec.mechanism_off_name, spec.mechanism_off)
    };
    push_sprite_alpha(draws, vertices, sprites, design, dial.to_owned(), dial_rect);
    push_sprite_alpha_rotated(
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
    push_sprite_alpha(
        draws,
        vertices,
        sprites,
        design,
        mechanism.to_owned(),
        mechanism_rect,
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

/// Рисует спрайт «по альфа-каналу»: видимая часть встаёт 1:1 со сдвигом на
/// прозрачное поле полотна (см. [`content_quad`]).
///
/// Так рисуются все спрайты главного окна: они живут в design-пикселях и
/// обязаны попадать в макет без растяжения. Прозрачные поля PNG при этом
/// свободны — «нажатая» копия кнопки обведена полем, слой из PSD может быть
/// подрезан по-разному, а на экране ничего не поедет.
fn push_sprite_alpha(
    draws: &mut Vec<SpriteDraw>,
    vertices: &mut Vec<[f32; 4]>,
    sprites: &HashMap<String, SpriteTexture>,
    design: [f32; 2],
    name: String,
    rect: [f32; 4],
) {
    let Some(texture) = sprites.get(&name) else {
        return;
    };
    let Some((quad, uv)) = content_quad(rect, texture.size, texture.content) else {
        return;
    };
    let start = vertices.len() as u32;
    push_sprite_quad_uv(vertices, quad, uv, design);
    draws.push(SpriteDraw {
        name,
        start,
        count: 6,
    });
}

/// То же, что [`push_sprite_alpha`], но с поворотом вокруг `pivot`:
/// стрелки VU качаются вокруг оси прибора, а не вокруг полотна PNG.
#[allow(clippy::too_many_arguments)]
fn push_sprite_alpha_rotated(
    draws: &mut Vec<SpriteDraw>,
    vertices: &mut Vec<[f32; 4]>,
    sprites: &HashMap<String, SpriteTexture>,
    design: [f32; 2],
    name: String,
    rect: [f32; 4],
    pivot: [f32; 2],
    angle: f32,
) {
    let Some(texture) = sprites.get(&name) else {
        return;
    };
    let Some((quad, uv)) = content_quad(rect, texture.size, texture.content) else {
        return;
    };
    let start = vertices.len() as u32;
    push_sprite_quad_rotated_uv(vertices, quad, uv, design, pivot, angle);
    draws.push(SpriteDraw {
        name,
        start,
        count: 6,
    });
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

/// Границы непрозрачных пикселей: `[x, y, w, h]` внутри полотна спрайта.
///
/// Используется и для этикетки кассеты (область текста), и для отрисовки
/// спрайтов «по альфа-каналу»: прозрачные поля PNG не должны участвовать
/// ни в масштабировании, ни в позиционировании.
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
fn content_quad(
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
    let mut image = image::open(path)
        .with_context(|| format!("open sprite {}", path.display()))?
        .to_rgba8();
    // Границы непрозрачных пикселей считаем до edge bleed: он перекрашивает
    // только RGB под прозрачностью и альфу не трогает.
    let (canvas_width, canvas_height) = image.dimensions();
    let content =
        alpha_bounding_box(&image).unwrap_or([0.0, 0.0, canvas_width as f32, canvas_height as f32]);
    bleed_edge_rgb(&mut image, EDGE_BLEED_PASSES);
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
        content,
    })
}

/// Заполняет RGB под полностью прозрачными пикселями цветом соседей (edge bleed).
///
/// PNG, сохранённые из PSD, держат в прозрачных пикселях белый цвет
/// (255,255,255,0). При построении мип-уровней (Lanczos3) и при билинейной
/// фильтрации этот белый «втекает» в кромку спрайта, и по границе
/// диагональных срезов/скруглений появляется светлая полоса. Предзаполнение
/// цвета под прозрачностью цветом соседних пикселей убирает ореол: усреднение
/// идёт между цветами содержимого, а не между «корпусом» и белым.
///
/// Альфа не меняется — прозрачность остаётся прозрачностью.
fn bleed_edge_rgb(image: &mut image::RgbaImage, iterations: u32) {
    let (width, height) = image.dimensions();
    if width < 3 || height < 3 {
        return;
    }
    let mut filled: Vec<bool> = image.pixels().map(|p| p.0[3] > 0).collect();
    if filled.iter().all(|f| *f) {
        return;
    }
    let stride = width as usize;
    for pass in 0..iterations {
        // Чётные проходы идут слева-направо/сверху-вниз, нечётные — наоборот,
        // чтобы цвет распространялся равномерно во все стороны.
        let forward = pass % 2 == 0;
        let mut changed = false;
        for row in 0..height {
            let y = if forward { row } else { height - 1 - row };
            for col in 0..width {
                let x = if forward { col } else { width - 1 - col };
                let index = y as usize * stride + x as usize;
                if filled[index] {
                    continue;
                }
                let mut sum = [0u32; 3];
                let mut count = 0u32;
                for (dx, dy) in [(-1i32, 0i32), (1, 0), (0, -1), (0, 1)] {
                    let nx = x as i32 + dx;
                    let ny = y as i32 + dy;
                    if nx < 0 || ny < 0 || nx >= width as i32 || ny >= height as i32 {
                        continue;
                    }
                    let neighbour = ny as usize * stride + nx as usize;
                    if !filled[neighbour] {
                        continue;
                    }
                    let pixel = image.get_pixel(nx as u32, ny as u32).0;
                    sum[0] += pixel[0] as u32;
                    sum[1] += pixel[1] as u32;
                    sum[2] += pixel[2] as u32;
                    count += 1;
                }
                if count == 0 {
                    continue;
                }
                let pixel = image.get_pixel_mut(x, y);
                pixel.0[0] = (sum[0] / count) as u8;
                pixel.0[1] = (sum[1] / count) as u8;
                pixel.0[2] = (sum[2] / count) as u8;
                pixel.0[3] = 0;
                filled[index] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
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

/// Порог альфы, с которого пиксель считается частью силуэта окна.
///
/// Порог намеренно низкий: там, где поверхность не умеет premultiplied alpha,
/// пиксели с малой альфой всё равно выводятся (потемневшими из-за
/// предумножения цвета). Если их отрезать регионом, по кромке появится
/// «дырка» вместо плавного края.
const SHAPE_ALPHA_MIN: u8 = 8;

/// Как альфа-маска «обложки» соотносится с design-пространством окна.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShapeLayout {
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
struct ShapeMask {
    layout: ShapeLayout,
    /// Отрезки силуэта по строкам маски: `(x0, x1)` в пикселях маски.
    rows: Vec<Vec<(u32, u32)>>,
    /// Ширина полотна маски в пикселях: по ней нормируются отрезки `rows`.
    design_width: u32,
    /// Во сколько строк маски превращается одна design-единица по вертикали.
    ///
    /// У главного окна полотно фона крупнее design-пространства в
    /// `DESIGN_SCALE` раз, поэтому строку маски нельзя брать прямо по
    /// `design_y`. У списка и кассеты строки маски уже в design-единицах —
    /// множитель 1.
    row_scale: f32,
}

impl ShapeMask {
    fn from_image(image: &image::RgbaImage, layout: ShapeLayout, design_height: f32) -> Self {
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
    fn row(&self, row: isize) -> &[(u32, u32)] {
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
    fn add_rect(&mut self, rect: [f32; 4]) {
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
    fn add_swept_disc(&mut self, center: [f32; 2], radius: f32) {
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
    fn source_row(&self, design_y: f32, footer_top: f32) -> Option<isize> {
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
fn alpha_span_rows(image: &image::RgbaImage) -> Vec<Vec<(u32, u32)>> {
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
fn merge_spans(mut spans: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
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
fn shape_to_window(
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
fn kassette_shape_mask(spec: &KassetteSpec) -> Option<ShapeMask> {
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
fn sprite_sweep_radius(image: &image::RgbaImage, pivot: [f32; 2]) -> Option<f32> {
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
struct NotaShapeMasks {
    /// Корпус вместе с катушками: обычное состояние, когда лента заправлена.
    with_reels: ShapeMask,
    /// Только корпус: без треков катушек и плёнки нет, и оконный регион не
    /// должен оставлять под них невидимые «уши» за кромкой корпуса.
    plain: ShapeMask,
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
fn nota_shape_masks(image: &image::RgbaImage, sprite_dir: &Path) -> NotaShapeMasks {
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
fn add_nota_reels(mask: &mut ShapeMask, sprite_dir: &Path) {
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

/// Вершины квада текстового слоя (x, y в NDC; u, v — координаты текстуры).
///
/// `fit` — размер квада в долях окна по осям X и Y. `[1.0, 1.0]` — текстура
/// натянута на всё окно пиксель в пиксель: это штатный режим, в котором
/// текстовая текстура совпадает с окном. Любые другие значения выводят
/// текстуру в натуральном масштабе (1 пиксель текстуры = 1 пиксель экрана)
/// с привязкой к левому **верхнему** углу — так надписи не «плющит» по одной
/// оси, пока пересборка текста ещё не выполнена, и они не уезжают вниз вместе
/// с нижней гранью окна.
fn text_quad_vertices(fit: [f32; 2]) -> [[f32; 4]; 6] {
    let right = -1.0 + 2.0 * fit[0];
    let bottom = 1.0 - 2.0 * fit[1];
    [
        [-1.0, 1.0, 0.0, 0.0],
        [right, 1.0, 1.0, 0.0],
        [-1.0, bottom, 0.0, 1.0],
        [right, 1.0, 1.0, 0.0],
        [right, bottom, 1.0, 1.0],
        [-1.0, bottom, 0.0, 1.0],
    ]
}

/// Упакованные в байты вершины квада текстового слоя для `write_buffer`.
fn text_quad_bytes(fit: [f32; 2]) -> Vec<u8> {
    let mut data = Vec::with_capacity(6 * 16);
    for vertex in text_quad_vertices(fit) {
        for value in vertex {
            data.extend_from_slice(&value.to_le_bytes());
        }
    }
    data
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
    surface: Option<wgpu::Surface<'static>>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    /// Вывод кадра через слоистое окно (`UpdateLayeredWindow`): swapchain нет,
    /// кадр рисуется в текстуру и копируется в память. Так «Нота» получает
    /// попиксельную прозрачность на системах без premultiplied alpha.
    layered: Option<LayeredTarget>,
    pipeline: wgpu::RenderPipeline,
    bind_group: wgpu::BindGroup,
    size: PhysicalSize<u32>,
    design_size: [f32; 2],
    /// Поверхность композитится с premultiplied alpha: форму окна задаёт
    /// альфа-канал фона, оконный регион не нужен.
    alpha_premultiplied: bool,
    /// Силуэт окна для систем без premultiplied alpha (см. [`ShapeMask`]).
    shape_mask: Option<ShapeMask>,
    /// Силуэт «Ноты» без катушек: на пустом магнитофоне их нет, и оконный
    /// регион не должен оставлять под ними невидимые «уши» (см.
    /// [`Renderer::set_nota_tracks`]). У остальных окон `None`.
    shape_mask_plain: Option<ShapeMask>,
    sprite_pipeline: wgpu::RenderPipeline,
    sprite_buffer: wgpu::Buffer,
    sprite_sampler: wgpu::Sampler,
    sprites: HashMap<String, SpriteTexture>,
    sprite_draws: Vec<SpriteDraw>,
    sprite_vertices: u32,
    /// Сколько первых `sprite_draws` рисовать ДО полноэкранного фона.
    ///
    /// Это ленты и кадр счётчика «Ноты»: в фоне прорезано окно, и фон должен
    /// лечь поверх них, обрезав по кромке. У остальных окон здесь 0.
    sprite_underlay_draws: usize,
    display: DisplayState,
    /// В видеополе главного окна сейчас выводится видео: чёрная подложка
    /// `video_window` перекрывает «призраки» ЖК-дисплея, а сегменты, надписи,
    /// индикаторы и бегущая строка, попадающие в [`VIDEO_RECT`], не рисуются.
    video_active: bool,
    /// Кадр видео временно скрыт (пользователь крутит громкость/баланс):
    /// текстура и квад остаются, но не рисуются, а показания ЖК-дисплея
    /// возвращаются на экран.
    video_suppressed: bool,
    /// Текстура текущего кадра видео и её bind group. Пересоздаются только при
    /// смене разрешения; сами пиксели обновляются `write_texture`.
    video_texture: Option<wgpu::Texture>,
    video_bind_group: Option<wgpu::BindGroup>,
    /// Квад кадра (6 вершин, letterbox внутри [`VIDEO_RECT`]).
    video_buffer: wgpu::Buffer,
    video_vertices: u32,
    /// Номер последнего загруженного кадра: одинаковые кадры не переливаются.
    video_seq: u64,
    /// Размер текстуры, под который создан `video_bind_group`.
    video_dims: (u32, u32),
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
    /// Текстовый квад выведен в натуральном масштабе ([`Renderer::resize_live`])
    /// и ждёт пересборки текста под новый размер окна.
    text_quad_natural: bool,
    /// Геометрия, под которую растеризован текст окна со списком. Нужна,
    /// чтобы при перетаскивании нижней грани дорисовывать только изменившуюся
    /// часть списка, а не перерисовывать все надписи (`None` — слой ещё не
    /// растеризован или окно без списка).
    text_list_layout: Option<ListTextLayout>,

    // Плейлист.
    playlist_rows: Vec<PlaylistRow>,
    playlist_scroll: usize,
    playlist_selected: Vec<usize>,
    playlist_current: Option<usize>,
    playlist_total_secs: f64,
    /// Длительность текущего трека (для панели времени плейлиста).
    playlist_current_secs: f64,
    /// Статус фонового поиска папок в окне библиотеки.
    library_status: String,
    library_scanning: bool,
    /// Полный путь папки, выбранной кликом в библиотеке. Пока он задан,
    /// нижняя панель показывает его вместо общей подсказки.
    library_detail: Option<String>,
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
    /// Состояние окна «Нота-202» (катушки, питание, скорость).
    nota: Option<NotaState>,
    /// Регулятор «Ноты», который сейчас тянут левой клавишей.
    nota_grab: Option<NotaKnobGrab>,
    /// Состояние питания главного окна и таймер текущего перехода.
    power: PowerState,
    power_t: f32,
    /// Показание стрелок в момент выключения: прибор «замирает» плавно,
    /// а не обрывает движение мгновенно.
    power_vu: f32,
    /// Кэш видимости ЖК-дисплея: по его смене пересобирается текстовый слой.
    power_lcd_on: bool,
    /// Накопленное время мигания двоеточий ЖК-дисплея, секунды. Сбрасывается
    /// при включении прибора, чтобы двоеточия вспыхнули сразу.
    lcd_blink_t: f32,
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
        let surface_format = capabilities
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
        let alpha_mode = if capabilities
            .alpha_modes
            .contains(&wgpu::CompositeAlphaMode::PreMultiplied)
        {
            wgpu::CompositeAlphaMode::PreMultiplied
        } else if capabilities
            .alpha_modes
            .contains(&wgpu::CompositeAlphaMode::Opaque)
        {
            // DX12/GL/WARP рекламируют только Opaque: альфа-канал поверхности
            // игнорируется, и прозрачные уголки фона стали бы чёрными.
            // Форму окна в этом случае задаёт оконный регион (см.
            // [`Renderer::window_shape`]).
            wgpu::CompositeAlphaMode::Opaque
        } else {
            capabilities.alpha_modes[0]
        };
        let mut alpha_premultiplied = alpha_mode == wgpu::CompositeAlphaMode::PreMultiplied;
        log::info!(
            "window {} surface alpha_mode: {:?} (available: {:?})",
            kind.title(),
            alpha_mode,
            capabilities.alpha_modes
        );
        if !alpha_premultiplied {
            log::warn!(
                "window {}: поверхность не поддерживает premultiplied alpha — \
                 форма окна будет задана оконным регионом, иначе прозрачные \
                 уголки фона выводятся чёрным прямоугольником",
                kind.title()
            );
        }
        // «Ноте» оконного региона недостаточно: у катушек прозрачные окна
        // ВНУТРИ внешнего контура, а регион умеет обрезать только контур.
        // Поэтому без premultiplied alpha её кадр выводится слоистым окном:
        // рисуется в текстуру, копируется в память и отдаётся системе через
        // `UpdateLayeredWindow` — она компонует его с рабочим столом
        // попиксельно, как если бы поверхность умела альфу.
        let layered_output = kind == WindowKind::Nota && !alpha_premultiplied;
        // DIB-секция для `UpdateLayeredWindow` — это BGRA, поэтому и цель
        // рендера берём BGRA (sRGB, как у поверхности окна на других ПК).
        let format = if layered_output {
            wgpu::TextureFormat::Bgra8UnormSrgb
        } else {
            surface_format
        };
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
        let layered = if layered_output {
            // Альфу кадра компонует система, значит регион окна не нужен:
            // `window_shape` вернёт `None`, и силуэт не будет обрезать окна
            // катушек чёрным.
            alpha_premultiplied = true;
            log::info!(
                "window {}: premultiplied alpha недоступен — кадр выводится \
                 слоистым окном (UpdateLayeredWindow)",
                kind.title()
            );
            Some(LayeredTarget::new(&device, format, size))
        } else {
            None
        };
        let surface = if layered.is_some() {
            // Swapchain не создаём: содержимое окна задаёт слоистый кадр.
            None
        } else {
            surface.configure(&device, &config);
            Some(surface)
        };
        log::info!(
            "Renderer::new({}) surface configured, loading background",
            kind.title()
        );

        // У кассеты нет общего фона: оболочка рисуется спрайтом поверх
        // катушек, поэтому фон делаем прозрачным.
        let mut image = if kind == WindowKind::Kassette {
            image::RgbaImage::from_pixel(1, 1, image::Rgba([0, 0, 0, 0]))
        } else {
            image::open(background_path)
                .with_context(|| format!("open background {}", background_path.display()))?
                .to_rgba8()
        };
        bleed_edge_rgb(&mut image, EDGE_BLEED_PASSES);
        // Силуэт окна нужен только фолбэку без premultiplied alpha. У «Ноты»
        // их два: с катушками и без них — катушки и плёнка рисуются только
        // при непустом плейлисте (см. `Renderer::set_nota_tracks`).
        let mut background_shape = None;
        let mut plain_shape = None;
        if kind != WindowKind::Kassette && !alpha_premultiplied {
            if kind == WindowKind::Nota {
                let masks = nota_shape_masks(&image, sprite_dir);
                background_shape = Some(masks.with_reels);
                plain_shape = Some(masks.plain);
            } else {
                background_shape = Some(ShapeMask::from_image(
                    &image,
                    if kind.is_list() {
                        ShapeLayout::List
                    } else {
                        ShapeLayout::Direct
                    },
                    kind.design_size()[1],
                ));
            }
        }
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
                    // Фон рисуется поверх подложки счётчика «Ноты»: в его
                    // альфа-канале прорезано окно. Premultiplied-блендинг
                    // оставляет подложку там, где альфа фона = 0, а на
                    // непрозрачном корпусе полностью заменяет её (как и
                    // прежний `blend: None` на пустом кадре).
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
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
        let video_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("video quad"),
            size: 6 * 16,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&text_buffer, 0, &text_quad_bytes([1.0, 1.0]));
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
        if kind.is_list() {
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
                    // Фон плейлиста непрозрачный и растягивается срезами —
                    // его видимая часть совпадает с полотном.
                    content: [0.0, 0.0, bg_size[0] as f32, bg_size[1] as f32],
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
                "main_time_sep_1",
                "main_time_sep_2",
                "main_mono",
                "main_stereo",
                "backlighting_on",
                "balance_lvl",
                "video_window",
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
                "vu_dial_left_channel_off",
                "vu_dial_right_channel_off",
                "vu_mechanism_left_channel_off",
                "vu_mechanism_right_channel_off",
                "VOL",
                "KBPS",
                "KHZ",
                "L",
                "R",
                "BALANCE",
            ],
            WindowKind::Playlist | WindowKind::Library => &[
                "pl_scroll_thumb",
                "pl_scroll_handle",
                "pl_time_panel",
                "backlighting_on",
            ],
            WindowKind::Kassette => &[],
            WindowKind::Nota => &[
                "nota_counter_frame",
                "nota_counter_1",
                "nota_counter_2",
                "nota_counter_3",
                "nota_counter_pin_1",
                "nota_counter_pin_2",
                "nota_counter_pin_3",
                "nota_reel_left",
                "nota_reel_right",
                "nota_tape_left",
                "nota_tape_right",
                "nota_spool_left",
                "nota_spool_right",
                "nota_spool_axis_left",
                "nota_spool_axis_right",
                "nota_vu_dial_left",
                "nota_vu_dial_right",
                "nota_needle_left",
                "nota_needle_right",
                "nota_mechanism_left",
                "nota_mechanism_right",
                "nota_on_effect",
                "nota_on_mechanism",
                "nota_light_on",
                "nota_play_one_chanal",
                "nota_play_two_chanal",
                "nota_record_one_chanal",
                "nota_record_two_chanal",
            ],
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
        // У кассеты силуэт задаёт PNG оболочки, у остальных окон — фон.
        let shape_mask = if kind == WindowKind::Kassette {
            kassette
                .as_ref()
                .and_then(|state| state.current_spec())
                .and_then(kassette_shape_mask)
        } else {
            background_shape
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
            layered,
            pipeline,
            bind_group,
            size,
            design_size: kassette
                .as_ref()
                .and_then(|state| state.current_spec().map(|spec| spec.canvas))
                .unwrap_or_else(|| kind.design_size()),
            alpha_premultiplied,
            shape_mask,
            shape_mask_plain: plain_shape,
            sprite_pipeline,
            sprite_buffer,
            sprite_sampler,
            sprites,
            sprite_draws: Vec::new(),
            sprite_vertices: 0,
            sprite_underlay_draws: 0,
            display: DisplayState::new(),
            video_active: false,
            video_suppressed: false,
            video_texture: None,
            video_bind_group: None,
            video_buffer,
            video_vertices: 0,
            video_seq: 0,
            video_dims: (0, 0),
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
            text_quad_natural: false,
            text_list_layout: None,
            playlist_rows: Vec::new(),
            playlist_scroll: 0,
            playlist_selected: Vec::new(),
            playlist_current: None,
            playlist_total_secs: 0.0,
            playlist_current_secs: 0.0,
            library_status: String::new(),
            library_scanning: false,
            library_detail: None,
            row_activation: None,
            playlist_drop: None,
            row_move: None,
            seek_dirty: false,
            kassette,
            nota: (kind == WindowKind::Nota).then(NotaState::new),
            nota_grab: None,
            shuffle: false,
            playlist_visible: false,
            kassette_mode: false,
            // Прибор стартует выключенным: сначала нужно нажать кнопку питания.
            power: PowerState::Off,
            power_t: 0.0,
            power_vu: 0.0,
            power_lcd_on: false,
            lcd_blink_t: 0.0,
        };
        renderer.refresh_design_size();
        renderer.clamp_playlist_scroll();
        renderer.rebuild_ticker();
        renderer.rebuild_sprites();
        renderer.rebuild_text();
        Ok(renderer)
    }

    /// Пересоздаёт цель кадра под новый размер окна: поверхность swapchain
    /// переконфигурируется, а слоистому окну нужна новая текстура с буфером.
    fn resize_target(&mut self, size: PhysicalSize<u32>) {
        self.config.width = size.width;
        self.config.height = size.height;
        if let Some(surface) = self.surface.as_ref() {
            surface.configure(&self.device, &self.config);
        } else if self.layered.is_some() {
            let format = self.config.format;
            self.layered = Some(LayeredTarget::new(&self.device, format, size));
        }
    }

    /// Догоняет цель кадра до текущего размера окна.
    ///
    /// Во время перетаскивания [`Renderer::resize_live`] меняет только
    /// геометрию: пересоздание swapchain'а (или буфера слоистого окна) на
    /// каждый шаг мыши стоит дороже самого шага и задерживает очередь событий.
    /// Цель обновляется перед кадром, поэтому содержимое всегда рисуется в
    /// актуальном размере окна, а промежуточные шаги система показывает,
    /// растягивая последний кадр.
    fn sync_target(&mut self) {
        let width = self.size.width.max(1);
        let height = self.size.height.max(1);
        if self.config.width == width && self.config.height == height {
            return;
        }
        self.resize_target(PhysicalSize::new(width, height));
    }

    pub fn resize(&mut self, size: PhysicalSize<u32>) {
        if size.width == 0 || size.height == 0 || size == self.size {
            return;
        }
        self.size = size;
        self.refresh_design_size();
        self.clamp_playlist_scroll();
        self.resize_target(size);
        self.text_layer = create_text_layer(
            &self.device,
            &self.text_layout,
            &self.sprite_sampler,
            size.width,
            size.height,
        );
        self.reset_text_quad();
        self.rebuild_ticker();
        self.rebuild_sprites();
        self.rebuild_text();
    }

    /// Контур окна в физических пикселях: `(y, x0, x1)` на каждую строку.
    ///
    /// `None` — поверхность умеет premultiplied alpha: форму задаёт сам
    /// альфа-канал фона, и оконный регион не нужен. Иначе приложение обязано
    /// применить контур к окну (`SetWindowRgn` на Windows), иначе прозрачные
    /// уголки фона дорисуются чёрным прямоугольником (так ведёт себя DX12:
    /// у него единственный режим поверхности — `Opaque`).
    pub fn window_shape(&self) -> Option<Vec<(u32, u32, u32)>> {
        if self.alpha_premultiplied {
            return None;
        }
        // Без ленты катушки не рисуются, значит и в регион не входят: иначе у
        // окна остались бы невидимые «уши» за кромкой корпуса.
        let mask = match self.shape_mask_plain.as_ref() {
            Some(plain) if !self.nota_has_tracks() => plain,
            _ => self.shape_mask.as_ref()?,
        };
        Some(shape_to_window(
            mask,
            self.design_size,
            self.playlist_footer_top(),
            self.size,
        ))
    }

    /// Заправлена ли лента: в плейлисте есть треки.
    ///
    /// У остальных окон (и если окно ещё не создано) — `true`: катушки есть
    /// только у «Ноты», и отсутствие ленты их не касается.
    fn nota_has_tracks(&self) -> bool {
        self.nota.as_ref().is_none_or(|nota| nota.has_tracks)
    }

    /// Включает/выключает вывод видео в видеополе главного окна.
    ///
    /// Пока видео активно, [`VIDEO_RECT`] закрывается чёрной подложкой
    /// `video_window`, а сегменты и надписи ЖК-дисплея, индикаторы и бегущая
    /// строка внутри поля не рисуются: кадр не должен просвечивать сквозь них.
    /// Подложка живёт вместе с кадром, поэтому при подавлении (см.
    /// [`Self::set_video_suppressed`]) поле выглядит как обычный ЖК-дисплей.
    pub fn set_video_active(&mut self, active: bool) {
        if self.video_active == active {
            return;
        }
        self.video_active = active;
        if !active {
            self.video_suppressed = false;
            self.clear_video();
        }
        self.rebuild_sprites();
        self.rebuild_text();
        self.rebuild_ticker();
    }

    /// Видео занимает поле прямо сейчас (кадр виден и показания скрыты).
    fn video_covers(&self) -> bool {
        self.video_active && !self.video_suppressed
    }

    /// Временно прячет кадр видео, не выбрасывая его текстуру.
    ///
    /// Пока кадр скрыт, вместе с ним исчезает и чёрная подложка `video_window`,
    /// поэтому сегменты, цифры, спектр и бегущая строка рисуются поверх
    /// обычного ЖК-дисплея — по нему видно, как меняются громкость и баланс.
    /// Через секунду приложение снимает флаг, и последний кадр (он всё это
    /// время обновлялся в текстуре) возвращается на место.
    pub fn set_video_suppressed(&mut self, suppressed: bool) {
        if self.video_suppressed == suppressed {
            return;
        }
        self.video_suppressed = suppressed;
        self.rebuild_sprites();
        self.rebuild_text();
        self.rebuild_ticker();
    }

    /// Загружает очередной кадр видео и вписывает его в [`VIDEO_RECT`]
    /// с сохранением пропорций (поля letterbox закрывает подложка
    /// `video_window`).
    ///
    /// `pixels` — BGRA сверху вниз, `width * height * 4` байт. Одинаковый
    /// `seq` повторно не загружается: UI может звать метод каждый тик.
    pub fn set_video_frame(&mut self, width: u32, height: u32, seq: u64, pixels: &[u8]) {
        let row = width as usize * 4;
        if width == 0 || height == 0 || pixels.len() < row * height as usize {
            return;
        }
        if seq == self.video_seq {
            return;
        }

        if self.video_dims != (width, height) || self.video_bind_group.is_none() {
            let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("video frame"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Bgra8UnormSrgb,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("video bind group"),
                layout: &self.text_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.sprite_sampler),
                    },
                ],
            });
            self.video_texture = Some(texture);
            self.video_bind_group = Some(bind_group);
            self.video_dims = (width, height);
        }
        let Some(texture) = self.video_texture.as_ref() else {
            return;
        };
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: Some(height),
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );

        // Вписываем кадр в поле по меньшей стороне: 16:9 в поле 2.15:1
        // получит поля слева и справа, вертикальное — сверху и снизу.
        let field_aspect = VIDEO_RECT[2] / VIDEO_RECT[3];
        let video_aspect = width as f32 / height as f32;
        let (x, y, w, h) = if video_aspect > field_aspect {
            let height = VIDEO_RECT[2] / video_aspect;
            (
                VIDEO_RECT[0],
                VIDEO_RECT[1] + (VIDEO_RECT[3] - height) * 0.5,
                VIDEO_RECT[2],
                height,
            )
        } else {
            let width = VIDEO_RECT[3] * video_aspect;
            (
                VIDEO_RECT[0] + (VIDEO_RECT[2] - width) * 0.5,
                VIDEO_RECT[1],
                width,
                VIDEO_RECT[3],
            )
        };
        let mut vertices: Vec<[f32; 4]> = Vec::with_capacity(6);
        push_sprite_quad_uv(
            &mut vertices,
            [x, y, w, h],
            [0.0, 0.0, 1.0, 1.0],
            self.design_size,
        );
        let mut bytes = Vec::with_capacity(6 * 16);
        for vertex in &vertices {
            for value in vertex {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
        }
        self.queue.write_buffer(&self.video_buffer, 0, &bytes);
        self.video_vertices = 6;
        self.video_seq = seq;
    }

    /// Убирает кадр видео с экрана (файл без видеопотока, остановка).
    pub fn clear_video(&mut self) {
        self.video_vertices = 0;
        self.video_seq = 0;
        self.video_texture = None;
        self.video_bind_group = None;
        self.video_dims = (0, 0);
    }

    /// Лежит ли точка (в физических пикселях окна) в видеополе главного окна.
    ///
    /// Хит-тест двойного клика: по нему приложение отличает клик по кадру
    /// (вход в полноэкранный режим) от клика по остальному интерфейсу.
    pub fn video_at(&self, position: PhysicalPosition<f64>) -> bool {
        if self.kind != WindowKind::Main {
            return false;
        }
        let point = self.design_point(position);
        point[0] >= VIDEO_RECT[0]
            && point[0] < VIDEO_RECT[0] + VIDEO_RECT[2]
            && point[1] >= VIDEO_RECT[1]
            && point[1] < VIDEO_RECT[1] + VIDEO_RECT[3]
    }

    /// Возвращает текстовый квад в штатный режим: текстура натянута на всё окно.
    ///
    /// Так выглядит кадр после полной пересборки текста — текстура и окно
    /// совпадают пиксель в пиксель.
    fn reset_text_quad(&mut self) {
        self.queue
            .write_buffer(&self.text_buffer, 0, &text_quad_bytes([1.0, 1.0]));
        self.text_quad_natural = false;
    }

    /// Текстовая текстура ещё не пересобрана под текущий размер окна?
    ///
    /// `true` после серии [`Renderer::resize_live`], пока не вызван
    /// [`Renderer::finalize_resize`]. Приложение проверяет флаг в простое: если
    /// отпускание мыши потерялось (потеря фокуса, Alt+Tab посреди ресайза),
    /// пересборка всё равно доделается и надписи не останутся вчерне.
    pub fn needs_text_rebake(&self) -> bool {
        self.text_quad_natural
    }

    /// Лёгкое изменение размера во время перетаскивания угла или нижней грани.
    ///
    /// Обновляются размер поверхности и геометрия спрайтов. У окон со списком
    /// (плейлист, библиотека) текст не «плющится»: ширина при перетаскивании
    /// нижней грани не меняется, поэтому строки остаются на местах, а
    /// перерисовывается только полоса снизу — открывшиеся строки и нижний блок
    /// (см. [`Renderer::relayout_list_text_live`]). Список открывается трек за
    /// треком прямо во время растягивания.
    ///
    /// Если ширина всё-таки изменилась (тянут угол), текстура старого размера
    /// выводится в натуральном масштабе (одинаковом по обеим осям) с привязкой
    /// к левому верхнему углу — пропорции надписей сохраняются, а полная
    /// пересборка выполняется в [`Renderer::finalize_resize`].
    pub fn resize_live(&mut self, size: PhysicalSize<u32>) {
        if size.width == 0 || size.height == 0 || size == self.size {
            return;
        }
        self.size = size;
        self.refresh_design_size();
        self.clamp_playlist_scroll();
        // Цель кадра (swapchain / буфер слоистого окна) здесь не трогаем: её
        // догоняет [`Renderer::sync_target`] перед кадром. Пересоздание
        // поверхности на каждый шаг мыши дороже самого шага, а между кадрами
        // система всё равно растягивает последний кадр под новый размер.
        self.rebuild_ticker();
        self.rebuild_sprites();

        if self.kind.is_list() && size.width == self.text_layer.width {
            // Тянем только нижнюю грань: ширина и масштаб по X прежние.
            if size.height > self.text_layer.height {
                // Окно выросло выше слоя. Добавляем запас по высоте, чтобы не
                // пересоздавать текстуру на каждом шаге мыши.
                let max_height = (PL_MAX_HEIGHT * size.width as f32 / self.design_size[0].max(1.0))
                    .ceil() as u32;
                let height = size
                    .height
                    .saturating_add(LIST_TEXT_HEADROOM)
                    .min(max_height.max(size.height));
                self.text_layer = create_text_layer(
                    &self.device,
                    &self.text_layout,
                    &self.sprite_sampler,
                    size.width,
                    height,
                );
                self.text_list_layout = None;
            }
            if !self.relayout_list_text_live() {
                self.rebuild_text();
            }
            // Текстура может быть выше окна (запас под растягивание). Рисуем
            // её пиксель в пиксель, начиная с верхнего левого угла: квад
            // продолжается ниже окна и обрезается его краем, поэтому шрифт и
            // расстояния между строками не меняются.
            let fit = [
                self.text_layer.width.max(1) as f32 / size.width as f32,
                self.text_layer.height.max(1) as f32 / size.height as f32,
            ];
            self.queue
                .write_buffer(&self.text_buffer, 0, &text_quad_bytes(fit));
            self.text_quad_natural = false;
            return;
        }

        let texture = [self.text_layer.width.max(1), self.text_layer.height.max(1)];
        let scale =
            (size.width as f32 / texture[0] as f32).min(size.height as f32 / texture[1] as f32);
        let fit = [
            texture[0] as f32 * scale / size.width as f32,
            texture[1] as f32 * scale / size.height as f32,
        ];
        self.queue
            .write_buffer(&self.text_buffer, 0, &text_quad_bytes(fit));
        self.text_quad_natural = true;
    }

    /// Завершает серию [`Renderer::resize_live`]: пересоздаёт текстовую
    /// текстуру под итоговый размер окна и заново растеризует надписи.
    pub fn finalize_resize(&mut self) {
        let size = self.size;
        if self.text_layer.width == size.width.max(1)
            && self.text_layer.height == size.height.max(1)
        {
            // Размер текстуры совпадает с окном, но квад мог остаться в режиме
            // натурального масштаба после предыдущего перетаскивания.
            self.reset_text_quad();
            return;
        }
        self.text_layer = create_text_layer(
            &self.device,
            &self.text_layout,
            &self.sprite_sampler,
            size.width,
            size.height,
        );
        self.reset_text_quad();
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
        if changed_skin {
            // Скин сменился — у него другая оболочка, значит и другой силуэт.
            self.shape_mask = self
                .kassette
                .as_ref()
                .and_then(|state| state.current_spec())
                .and_then(kassette_shape_mask);
        }
        self.text_dirty = true;
        self.rebuild_sprites();
        self.rebuild_text();
        changed_skin
    }

    /// Прокручивает катушки (только во время воспроизведения).
    ///
    /// Возвращает `true`, если катушки действительно повернулись и окно нужно
    /// перерисовать.
    pub fn advance_kassette(&mut self, dt_secs: f32, spinning: bool) -> bool {
        let Some(state) = self.kassette.as_mut() else {
            return false;
        };
        if !spinning || state.specs.is_empty() {
            return false;
        }
        state.angle_1 = (state.angle_1 + dt_secs * KASSETTE_LEFT_WHEEL_SPEED) % TAU;
        state.angle_2 = (state.angle_2 + dt_secs * KASSETTE_RIGHT_WHEEL_SPEED) % TAU;
        self.rebuild_sprites();
        true
    }

    /// Продвигает катушки «Ноты» и сглаживает стрелки VU.
    ///
    /// Катушки крутятся по защёлке транспорта: Play/FF — вперёд, Rewind —
    /// назад; на паузе Play стоит, а перемотка продолжает идти. Стрелки VU
    /// показывают сигнал только при Play без паузы; с выключенным питанием они
    /// не исчезают, а опускаются в покой (`VU_REST`).
    ///
    /// Возвращает `true`, если что-то изменилось и окно нужно перерисовать.
    pub fn tick_nota(&mut self, dt_secs: f32, vu_left: f32, vu_right: f32) -> bool {
        if self.kind != WindowKind::Nota {
            return false;
        }
        let playback = self.playback;
        let mut dirty = false;
        {
            let Some(nota) = self.nota.as_mut() else {
                return false;
            };
            if nota_advance_reels(nota, dt_secs) {
                dirty = true;
            }
            let signal = nota.power_on
                && nota.transport == NotaTransport::Play
                && !nota.paused
                && playback == PlaybackState::Playing;
            let (target_left, target_right) = if signal {
                (
                    smooth_vu(self.display.vu_left, vu_left),
                    smooth_vu(self.display.vu_right, vu_right),
                )
            } else if nota.power_on {
                (
                    self.display.vu_left * VU_RELEASE,
                    self.display.vu_right * VU_RELEASE,
                )
            } else {
                (0.0, 0.0)
            };
            if (self.display.vu_left - target_left).abs() > 1e-4
                || (self.display.vu_right - target_right).abs() > 1e-4
            {
                self.display.vu_left = target_left;
                self.display.vu_right = target_right;
                dirty = true;
            }
        }
        if dirty {
            self.rebuild_sprites();
        }
        dirty
    }

    /// Нажатие/отжатие механической клавиши «Ноты».
    ///
    /// Возвращает, какие звуки нужно проиграть и в каком состоянии остались
    /// защёлки. Приложение по этому результату управляет аудио и перемоткой.
    pub fn nota_press(&mut self, action: ButtonAction) -> NotaPress {
        if self.kind != WindowKind::Nota {
            return NotaPress::default();
        }
        let reset = action == ButtonAction::NotaCounterReset;
        let press = {
            let Some(nota) = self.nota.as_mut() else {
                return NotaPress::default();
            };
            nota_apply(nota, action)
        };
        // Сброс счётчика не меняет защёлок, поэтому `press.changed` у него
        // остаётся ложным, но перерисовать окно всё равно нужно.
        if press.changed || reset {
            self.rebuild_sprites();
        }
        press
    }

    /// Текущее состояние защёлок «Ноты».
    pub fn nota_status(&self) -> Option<NotaStatus> {
        self.nota.as_ref().map(NotaState::status)
    }

    /// Включает/выключает питание окна «Ноты».
    ///
    /// Сеть у магнитофона та же, что у главного окна, поэтому защёлку ведёт
    /// приложение: при открытии окна и после каждой анимации питания главного
    /// прибора (см. [`Renderer::power_state`]). Возвращает `true`, если
    /// состояние изменилось и спрайты пересобраны.
    pub fn set_nota_power(&mut self, on: bool) -> bool {
        if self.kind != WindowKind::Nota {
            return false;
        }
        let changed = match self.nota.as_mut() {
            Some(nota) if nota.power_on != on => {
                nota.power_on = on;
                true
            }
            _ => false,
        };
        if changed {
            self.rebuild_sprites();
        }
        changed
    }

    /// Сообщает окну «Ноты», заправлена ли лента: в плейлисте есть треки.
    ///
    /// Пустой плейлист — это магнитофон без катушек и плёнки: их спрайты не
    /// рисуются, мотору нечего крутить, а счётчик стоит. Прижимные шайбы и их
    /// винты остаются на своих штатных местах, поэтому окно не разваливается.
    /// Возвращает `true`, если состояние изменилось и спрайты пересобраны.
    pub fn set_nota_tracks(&mut self, tracks: bool) -> bool {
        if self.kind != WindowKind::Nota {
            return false;
        }
        let changed = match self.nota.as_mut() {
            Some(nota) if nota.has_tracks != tracks => {
                nota.has_tracks = tracks;
                // Ленты на катушках нет — кивок доигрывать нечему.
                if !tracks {
                    nota.spin_left = 0.0;
                    nota.spin_right = 0.0;
                    nota.wobble_time = NOTA_WOBBLE_PERIOD;
                }
                true
            }
            _ => false,
        };
        if changed {
            self.rebuild_sprites();
        }
        changed
    }

    /// Подтягивает защёлки «Ноты» к уже идущему воспроизведению.
    ///
    /// Приложение зовёт этот метод, когда показывает окно мини-режима: музыка
    /// могла играть задолго до входа в него, и без синхронизации катушки
    /// стояли бы под музыку (см. [`nota_sync_latches`]).
    pub fn sync_nota_playback(&mut self) {
        if self.kind != WindowKind::Nota {
            return;
        }
        let playback = self.playback;
        let changed = match self.nota.as_mut() {
            Some(nota) => nota_sync_latches(nota, playback),
            None => false,
        };
        if changed {
            self.rebuild_sprites();
        }
    }

    /// Попадает ли правый клик в табличку «НОТА» (возврат к основному окну).
    pub fn nota_logo_at(&self, position: PhysicalPosition<f64>) -> bool {
        self.kind == WindowKind::Nota && point_in_rect(NOTA_LOGO_RECT, self.design_point(position))
    }

    /// Уровни каналов I и II по регуляторам «СПРОИЗВЕДЕНИЕ» (0..1).
    ///
    /// Приложение отправляет их в аудиодвижок: это громкость каждого канала
    /// поверх общей громкости, выставленной в главном окне.
    pub fn nota_play_levels(&self) -> [f32; 2] {
        self.nota
            .as_ref()
            .map(|nota| nota.play_levels)
            .unwrap_or([1.0, 1.0])
    }

    /// Тянется ли сейчас регулятор «Ноты».
    ///
    /// Пока регулятор в руке, приложение подтягивает уровни в аудио на каждом
    /// движении мыши, а не только на отпускании.
    pub fn nota_knob_dragging(&self) -> bool {
        self.nota_grab.is_some()
    }

    /// Регулятор «Ноты» под design-точкой (индекс в [`NOTA_KNOBS`]).
    fn nota_knob_at(&self, point: [f32; 2]) -> Option<usize> {
        if self.kind != WindowKind::Nota {
            return None;
        }
        NOTA_KNOBS
            .iter()
            .position(|knob| point_in_rect(knob.rect, point))
    }

    /// Сдвигает бегущую строку на одну колонку.
    ///
    /// Возвращает `true`, только если строка действительно сдвинулась: короткий
    /// заголовок помещается в поле целиком, и перерисовывать его незачем.
    pub fn advance_ticker(&mut self) -> bool {
        if self.kind != WindowKind::Main || self.power != PowerState::On {
            return false;
        }
        let Some(ticker) = self.ticker.as_mut() else {
            return false;
        };
        if ticker.text.len() + ticker.gap_cells <= TICKER_CELLS {
            return false;
        }
        ticker.advance();
        self.rebuild_ticker();
        true
    }

    /// Продвигает мигание двоеточий на ЖК-дисплее главного окна.
    ///
    /// Приложение зовёт метод с шагом часов, поэтому отдельный таймер не нужен.
    /// Пересборка спрайтов происходит только в момент смены фазы и только когда
    /// дисплей действительно виден: при выключенном приборе или видео двоеточия
    /// не рисуются, и лишний кадр не нужен.
    pub fn advance_lcd_blink(&mut self, dt_secs: f32) -> bool {
        if self.kind != WindowKind::Main {
            return false;
        }
        let was_lit = lcd_blink_lit(self.lcd_blink_t);
        self.lcd_blink_t = (self.lcd_blink_t + dt_secs.max(0.0)).rem_euclid(LCD_BLINK_CYCLE);
        let lit = lcd_blink_lit(self.lcd_blink_t);
        if lit == was_lit || !self.lcd_lit() || self.video_covers() {
            return false;
        }
        self.rebuild_sprites();
        true
    }

    /// Текущее состояние питания главного окна.
    pub fn power_state(&self) -> PowerState {
        self.power
    }

    /// Идёт ли сейчас переход питания: приложению нужно продолжать слать
    /// кадры, пока метод возвращает true.
    pub fn power_animating(&self) -> bool {
        matches!(self.power, PowerState::Booting | PowerState::ShuttingDown)
    }

    /// Все индикаторы окна в покое: спектр погашен, стрелки стоят на месте.
    ///
    /// Пока метод возвращает `false`, приложению нужно продолжать тикать
    /// анимацию — иначе спектр/стрелки замрут на полпути. В покое будить окно
    /// 33 раза в секунду незачем.
    pub fn indicators_idle(&self) -> bool {
        let rest = match self.kind {
            WindowKind::Main => VU_REST,
            _ => 0.0,
        };
        let still = |value: f32| (value - rest).abs() < 1e-3;
        // Механика «Ноты» — такой же источник кадров, как спектр: пока
        // катушки крутятся (в том числе когда плейлист пуст, звука нет и
        // стрелки лежат на нуле), окно нужно будить 33 раза в секунду.
        // Иначе вращение обновляется раз в тик часов (4 кадра в секунду) и
        // выглядит дёрганым и замедленным.
        let mechanism_still = self
            .nota
            .as_ref()
            .is_none_or(|nota| !nota_mechanism_moving(nota));
        self.display.spectrum.iter().all(|value| *value == 0.0)
            && still(self.display.vu_left)
            && still(self.display.vu_right)
            && mechanism_still
    }

    /// Нажатие кнопки питания: выключенный прибор включается, включённый —
    /// начинает гаснуть. Возвращает true, если состояние изменилось.
    pub fn toggle_power(&mut self) -> bool {
        if self.kind != WindowKind::Main {
            return false;
        }
        match self.power {
            PowerState::Off | PowerState::ShuttingDown => {
                self.power = PowerState::Booting;
                self.power_t = 0.0;
                // Двоеточия времени вспыхивают с первого кадра включения, а не
                // продолжают фазу, накопленную за время выключенного прибора.
                self.lcd_blink_t = 0.0;
            }
            PowerState::On | PowerState::Booting => {
                // Стрелки замирают там, где были: с этой позиции они плавно
                // опускаются к покою, как у настоящего прибора. Если выключение
                // прервало самотест — замираем на текущем положении стрелки.
                self.power_vu = self.vu_override().unwrap_or_else(|| self.vu_level());
                self.power = PowerState::ShuttingDown;
                self.power_t = 0.0;
            }
        }
        self.refresh_power();
        true
    }

    /// Продвигает анимацию питания на `dt_secs`. Возвращает true, пока идёт
    /// переход: приложение просит у окна следующий кадр, пока не вернётся
    /// false.
    pub fn advance_power(&mut self, dt_secs: f32) -> bool {
        if self.kind != WindowKind::Main {
            return false;
        }
        let duration = match self.power {
            PowerState::Booting => POWER_ON_SECS,
            PowerState::ShuttingDown => POWER_OFF_SECS,
            _ => return false,
        };
        self.power_t = (self.power_t + dt_secs.max(0.0)).min(duration);
        if self.power_t >= duration {
            self.power = match self.power {
                PowerState::Booting => PowerState::On,
                _ => PowerState::Off,
            };
            self.power_t = 0.0;
        }
        self.refresh_power();
        // Кадр нужен и после последнего шага — чтобы зафиксировать конечное
        // состояние прибора.
        true
    }

    /// Перерисовывает слои после смены уровня питания. Тяжёлый текстовый слой
    /// пересобирается только когда меняется видимость ЖК-дисплея.
    fn refresh_power(&mut self) {
        let lcd_on = self.lcd_lit();
        let text_changed = lcd_on != self.power_lcd_on;
        self.power_lcd_on = lcd_on;
        self.rebuild_sprites();
        if text_changed {
            self.text_dirty = true;
            self.rebuild_text();
        }
        // Бегущая строка живёт только на включённом приборе: при погасании
        // ЖК-дисплея она исчезает, при включении возвращается.
        self.rebuild_ticker();
    }

    /// Уровень питания 0..1: 0 — прибор тёмный, 1 — полная яркость. По нему
    /// зажигаются ЖК-дисплей, спектр, шкалы VU и лампочка кнопки питания.
    fn power_level(&self) -> f32 {
        if self.kind != WindowKind::Main {
            return 1.0;
        }
        match self.power {
            PowerState::Off => 0.0,
            PowerState::On => 1.0,
            PowerState::Booting => (self.power_t / POWER_ON_SECS).clamp(0.0, 1.0),
            PowerState::ShuttingDown => 1.0 - (self.power_t / POWER_OFF_SECS).clamp(0.0, 1.0),
        }
    }

    /// Включён ли прибор (по уровню питания): гореть лампочке кнопки питания.
    /// При включении лампа зажигается сразу, вместе с остальным табло.
    fn power_is_on(&self) -> bool {
        self.kind != WindowKind::Main
            || self.power_level() >= POWER_LAMP_LEVEL
            || self.power == PowerState::Booting
    }

    /// Показывать ли ЖК-надписи и цифры. При выключении дисплей гаснет по уровню
    /// питания, при включении загорается с первого кадра — табло не должно
    /// «проявляться» постепенно.
    fn lcd_lit(&self) -> bool {
        self.kind != WindowKind::Main
            || self.power_level() >= POWER_LCD_LEVEL
            || self.power == PowerState::Booting
    }

    /// Текущее показание стрелок: полусумма левого и правого каналов.
    fn vu_level(&self) -> f32 {
        (self.display.vu_left + self.display.vu_right) * 0.5
    }

    /// Доля времени текущей анимации питания (0..1). Вне переходов — 0.
    fn power_phase(&self) -> f32 {
        let duration = match self.power {
            PowerState::Booting => POWER_ON_SECS,
            PowerState::ShuttingDown => POWER_OFF_SECS,
            _ => return 0.0,
        };
        (self.power_t / duration).clamp(0.0, 1.0)
    }

    /// Стрелка VU во время анимации питания: прибор «вскидывается» — стрелки
    /// бьют в правый упор, короткая задержка, и только затем плавный спуск в
    /// покой. Столбцы эквалайзера идут по тем же фазам, поэтому работают
    /// синхронно.
    fn power_slam_needle(&self) -> f32 {
        power_slam_needle(self.power_phase(), self.power_vu)
    }

    /// Положение стрелок, навязанное анимацией питания: при включении — бросок
    /// в максимум из покоя, при выключении — бросок в максимум из текущего
    /// положения; в обоих случаях затем общий спад к покою. `None` — стрелки
    /// показывают реальный сигнал.
    fn vu_override(&self) -> Option<f32> {
        if self.kind != WindowKind::Main {
            return None;
        }
        match self.power {
            PowerState::On => None,
            PowerState::Off => Some(VU_REST),
            // На включении стрелка стартует из покоя и бросается в максимум
            // ровно на тех же фазах, что и столбцы эквалайзера.
            PowerState::Booting => Some(power_slam_needle(self.power_phase(), VU_REST)),
            PowerState::ShuttingDown => Some(self.power_slam_needle()),
        }
    }

    /// Базовая высота колонок спектра во время анимации питания. Пока прибор
    /// разгорается или гаснет, реального сигнала ещё нет, поэтому полосы
    /// заполняются синтетически на полную высоту, а число видимых рядов
    /// ограничивает `spectrum_rows_visible`. `None` — живой спектр.
    fn power_spectrum_base(&self) -> Option<f32> {
        if self.kind != WindowKind::Main {
            return None;
        }
        match self.power {
            PowerState::Booting | PowerState::ShuttingDown => Some(SPECTRUM_ROWS as f32),
            _ => None,
        }
    }

    /// Сколько рядов спектра видно при текущем уровне питания: при включении
    /// столбцы вскидываются на максимум вместе со стрелками и затухают до
    /// нижнего ряда; при выключении полосы держатся на максимуме, а затем
    /// дружно опускаются в ноль.
    fn spectrum_rows_visible(&self) -> usize {
        if self.kind != WindowKind::Main {
            return SPECTRUM_ROWS;
        }
        match self.power {
            PowerState::On => SPECTRUM_ROWS,
            PowerState::Off => 0,
            PowerState::Booting => boot_spectrum_rows(self.power_phase()),
            PowerState::ShuttingDown => shutdown_spectrum_rows(self.power_phase()),
        }
    }

    /// Позиция текущего трека для панели времени плейлиста.
    ///
    /// Текст перерисовывается только при смене секунды: часы обновляются
    /// каждые 250 мс, а полная растеризация текстового слоя — операция
    /// заметно более дорогая, чем сравнение целого числа.
    pub fn set_playlist_position(&mut self, position_secs: f64) -> bool {
        if self.kind != WindowKind::Playlist {
            return false;
        }
        let seconds = position_secs.max(0.0) as u32;
        if self.display.time_seconds == seconds {
            return false;
        }
        self.display.time_seconds = seconds;
        self.rebuild_text();
        true
    }

    /// Синхронизирует позицию seek и время из реального аудио.
    ///
    /// Пересборка спрайтов — самая дорогая часть синхронизации, поэтому при
    /// неизменных значениях (пауза, стоп) она пропускается: часы обновляются
    /// 4 раза в секунду, и лишние проходы по списку спрайтов никому не нужны.
    ///
    /// Возвращает `true`, если показания действительно изменились.
    pub fn set_seek_from_audio(&mut self, pos_secs: f64, dur_secs: f64) -> bool {
        if self.kind != WindowKind::Main {
            return false;
        }
        let seek = if dur_secs > 0.0 {
            (pos_secs / dur_secs).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        let seconds = pos_secs as u32;
        if self.display.seek == seek && self.display.time_seconds == seconds {
            return false;
        }
        self.display.seek = seek;
        self.display.time_seconds = seconds;
        self.rebuild_sprites();
        true
    }

    /// Синхронизирует громкость/баланс из реального аудио.
    ///
    /// Возвращает `true`, если показания действительно изменились.
    pub fn set_mix_from_audio(&mut self, volume: f64, balance: f64) -> bool {
        if self.kind != WindowKind::Main {
            return false;
        }
        let volume = volume.clamp(0.0, 1.0) as f32;
        let balance = (balance * 0.5 + 0.5).clamp(0.0, 1.0) as f32;
        if self.display.volume == volume && self.display.balance == balance {
            return false;
        }
        self.display.volume = volume;
        self.display.balance = balance;
        self.rebuild_sprites();
        true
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
        self.display.sample_rate_khz = ((sample_rate_hz as f32 / 1000.0).round() as u16).min(999);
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
    ///
    /// Возвращает `true`, если состояние изменилось и спрайты пересобраны.
    pub fn set_playback(&mut self, state: PlaybackState) -> bool {
        if self.playback == state {
            return false;
        }
        self.playback = state;
        if state == PlaybackState::Stopped {
            self.display.spectrum = [0.0; SPECTRUM_COLS];
            self.display.vu_left = 0.0;
            self.display.vu_right = 0.0;
        }
        self.rebuild_sprites();
        true
    }

    /// Обновляет спектр и стрелки индикатора из аудиосэмплов.
    ///
    /// Возвращает `true`, если картинка изменилась и окно нужно перерисовать.
    /// При воспроизведении значения меняются каждый кадр, а после паузы или
    /// остановки стрелки плавно доезжают до позиции покоя — дальше обновления
    /// прекращаются, и окно перестаёт просыпаться на каждом кадре.
    pub fn update_audio_spectrum(&mut self, samples: &[f32], vu_left: f32, vu_right: f32) -> bool {
        if self.kind != WindowKind::Main {
            return false;
        }
        if self.power != PowerState::On {
            // Пока прибор не включён (или уже гаснет), сигнал не показываем:
            // спектр гаснет, а стрелками управляет анимация питания.
            let changed = self.display.vu_left != VU_REST || self.display.vu_right != VU_REST;
            self.display.spectrum = [0.0; SPECTRUM_COLS];
            self.display.vu_left = VU_REST;
            self.display.vu_right = VU_REST;
            if changed {
                self.rebuild_sprites();
            }
            return changed;
        }
        if self.playback != PlaybackState::Playing || samples.is_empty() {
            // В режиме STOP/PAUSE (и без сэмплов) стрелки плавно падают к покою.
            let left = (self.display.vu_left * VU_RELEASE).max(VU_REST);
            let right = (self.display.vu_right * VU_RELEASE).max(VU_REST);
            let spectrum_lit = self.display.spectrum.iter().any(|value| *value > 0.0);
            let changed =
                spectrum_lit || left != self.display.vu_left || right != self.display.vu_right;
            self.display.spectrum = [0.0; SPECTRUM_COLS];
            self.display.vu_left = left;
            self.display.vu_right = right;
            if changed {
                self.rebuild_sprites();
            }
            return changed;
        }
        let spectrum = spectrum_bands(samples, self.display.sample_rate_hz, &self.display.spectrum);
        // IIR smoothing: attack (быстро вверх — на каждый удар/пик громкости),
        // release (быстрый спад влево при затихающем сигнале).
        let left = smooth_vu(self.display.vu_left, vu_left);
        let right = smooth_vu(self.display.vu_right, vu_right);
        let changed = spectrum != self.display.spectrum
            || left != self.display.vu_left
            || right != self.display.vu_right;
        self.display.spectrum = spectrum;
        self.display.vu_left = left;
        self.display.vu_right = right;
        if changed {
            self.rebuild_sprites();
        }
        changed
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

    /// Сколько строк списка видно в окне прямо сейчас.
    ///
    /// Приложению нужно это для PageUp/PageDown: шаг прокрутки должен совпадать
    /// с реально показанным числом строк (у растянутого окна их больше, чем
    /// константа [`PL_VISIBLE_ROWS`]).
    pub fn page_rows(&self) -> usize {
        self.visible_rows()
    }

    pub fn scroll_rows(&mut self, delta: i32) {
        if !self.kind.is_list() {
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

    fn sync_scroll_value(&mut self) {
        let max_scroll = self.playlist_rows.len().saturating_sub(self.visible_rows());
        self.display.scroll = if max_scroll == 0 {
            0.0
        } else {
            (self.playlist_scroll as f32 / max_scroll as f32).clamp(0.0, 1.0)
        };
    }

    /// Устанавливает список строк для плейлиста или библиотеки.
    pub fn set_playlist(
        &mut self,
        rows: Vec<PlaylistRow>,
        current: Option<usize>,
        total_secs: f64,
    ) {
        if !self.kind.is_list() {
            return;
        }
        self.playlist_rows = rows;
        self.playlist_current = current;
        self.playlist_total_secs = total_secs;
        // Список пересобран — старый полный путь из нижней панели уже
        // может не существовать.
        self.library_detail = None;
        self.playlist_current_secs = current
            .and_then(|index| self.playlist_rows.get(index))
            .map(|row| row.duration_secs)
            .unwrap_or(0.0);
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

    pub fn playlist_selection(&self) -> &[usize] {
        &self.playlist_selected
    }

    /// Сколько строк сейчас в списке (плейлист или библиотека).
    pub fn playlist_row_count(&self) -> usize {
        self.playlist_rows.len()
    }

    pub fn set_playlist_selection(&mut self, selection: Vec<usize>) {
        if !self.kind.is_list() {
            return;
        }
        let mut selection: Vec<usize> = selection
            .into_iter()
            .filter(|index| *index < self.playlist_rows.len())
            .collect();
        selection.sort_unstable();
        selection.dedup();
        // Пустое выделение (например, после кнопки ADD) возвращает нижнюю
        // панель к обычной подсказке.
        let clear_detail = self.kind == WindowKind::Library && selection.is_empty();
        if self.playlist_selected == selection {
            if clear_detail && self.library_detail.take().is_some() {
                self.rebuild_text();
            }
            return;
        }
        if clear_detail {
            self.library_detail = None;
        }
        self.playlist_selected = selection;
        self.rebuild_sprites();
        self.rebuild_text();
    }

    /// Статус окна библиотеки: подсказка/прогресс поиска в нижней панели.
    ///
    /// `scanning` включает более яркий цвет строки, пока фоновый обход дисков
    /// не завершён. Для остальных окон вызов игнорируется.
    pub fn set_library_status(&mut self, status: &str, scanning: bool) {
        if self.kind != WindowKind::Library {
            return;
        }
        if self.library_status == status && self.library_scanning == scanning {
            return;
        }
        self.library_status = status.to_owned();
        self.library_scanning = scanning;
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

    /// Выбирает строку списка программно (например, стрелками).
    pub fn select_row(&mut self, index: usize) {
        if !self.kind.is_list() || index >= self.playlist_rows.len() {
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

    /// Точка попадает в зону перетаскивания окна?
    ///
    /// В главном окне перехватывают клики только кнопки (`pointer_down`
    /// обрабатывает их раньше), поэтому тянуть можно за любую свободную
    /// область прибора — узкая полоска в 145 design-единиц (≈36 px) у верхней
    /// кромки была слишком мелкой целью. В списках зона ограничена шапкой:
    /// ниже начинаются строки треков и прокрутка, которые забирают клики себе.
    pub fn is_titlebar(&self, position: PhysicalPosition<f64>) -> bool {
        let point = self.design_point(position);
        let limit = match self.kind {
            WindowKind::Main => f32::INFINITY,
            // Строки списка начинаются с `PL_ROW_RECT[1]` — выше только шапка.
            WindowKind::Playlist | WindowKind::Library => PL_ROW_RECT[1],
            // Всё окно кассеты можно тянуть (кроме зоны ресайза).
            WindowKind::Kassette => f32::INFINITY,
            // «Ноту» тоже тянем за любое свободное место: кнопки
            // обрабатываются раньше, поэтому клик по ним не начинает drag.
            WindowKind::Nota => f32::INFINITY,
        };
        point[1] < limit
    }

    fn button_active(&self, button: &ButtonSpec) -> bool {
        match button.action {
            // Мини-транспорт плейлиста подсвечивается по текущему состоянию.
            ButtonAction::Play => self.playback == PlaybackState::Playing,
            ButtonAction::Pause => self.playback == PlaybackState::Paused,
            ButtonAction::TogglePlayPause => self.playback == PlaybackState::Playing,
            ButtonAction::Stop => self.playback == PlaybackState::Stopped,
            // У «Ноты» фиксируются запись, транспорт, пауза, скорость и питание.
            ButtonAction::NotaPower => self.nota.as_ref().is_some_and(|nota| nota.power_on),
            ButtonAction::NotaRecord => self.nota.as_ref().is_some_and(|nota| nota.recording),
            ButtonAction::NotaPrev => self
                .nota
                .as_ref()
                .is_some_and(|nota| nota.transport == NotaTransport::Prev),
            ButtonAction::NotaPlay => self
                .nota
                .as_ref()
                .is_some_and(|nota| nota.transport == NotaTransport::Play),
            ButtonAction::NotaNext => self
                .nota
                .as_ref()
                .is_some_and(|nota| nota.transport == NotaTransport::Next),
            ButtonAction::NotaPause => self.nota.as_ref().is_some_and(|nota| nota.paused),
            ButtonAction::NotaSpeed9 => self.nota.as_ref().is_some_and(|nota| !nota.speed_19),
            ButtonAction::NotaSpeed19 => self.nota.as_ref().is_some_and(|nota| nota.speed_19),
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
        // У «Ноты» нет спрайта подсветки под кнопками: нажатие видно по
        // самому слою кнопки (нормальный/нажатый PNG).
        if self.kind == WindowKind::Nota {
            return false;
        }
        // На выключенном приборе горит только лампочка самой кнопки питания:
        // остальная индикация обесточена.
        if !self.power_is_on() && !matches!(button.action, ButtonAction::Power) {
            return false;
        }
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
            // Кнопка питания горит, пока прибор включён.
            ButtonAction::Power => self.power_is_on(),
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

    /// Design-размер окна.
    ///
    /// Для главного окна и кассеты — фиксированное полотно PSD. У окон со
    /// списком (плейлист и библиотека) высота макета следует за пропорциями
    /// окна: ширина окна неизменна, а высоту пользователь меняет нижней гранью.
    /// Благодаря этому масштаб по X и по Y совпадает, и кнопки/шрифты не
    /// расплющиваются в овалы при растягивании, а растущая высота уходит в
    /// список строк (см. `playlist_dy`).
    fn refresh_design_size(&mut self) {
        let base = self
            .kassette
            .as_ref()
            .and_then(|state| state.current_spec().map(|spec| spec.canvas))
            .unwrap_or_else(|| self.kind.design_size());
        self.design_size = base;
        if !self.kind.is_list() {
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
    ///
    /// Считается по фактической высоте окна, а не по константе: иначе у
    /// библиотеки (высота окна совпадает с макетом) в поле папок оставалась
    /// незанятой нижняя четверть — 14 строк по 120 design-единиц в области
    /// 333…2538, где помещается 18 строк. `PL_VISIBLE_ROWS` остаётся запасным
    /// значением для окон без списка.
    fn visible_rows(&self) -> usize {
        if !self.kind.is_list() {
            return PL_VISIBLE_ROWS;
        }
        list_rows(self.design_size[1])
    }

    /// Сдвигает элемент нижнего блока вместе с ним; шапка и список остаются на месте.
    fn layout_rect(&self, rect: [f32; 4]) -> [f32; 4] {
        if self.kind.is_list() && rect[1] >= PL_LIST_BOTTOM {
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
    /// т.е. на всю область списка (в библиотеке — на всю высоту поля папок).
    fn scroll_track_rect(&self) -> [f32; 4] {
        if !self.kind.is_list() {
            return PL_SCROLL_TRACK;
        }
        let top = PL_SCROLL_TRACK[1];
        let bottom = (self.playlist_footer_top() - PL_SCROLL_TRACK_GAP).max(top + PL_ROW_RECT[3]);
        [PL_SCROLL_TRACK[0], top, PL_SCROLL_TRACK[2], bottom - top]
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
        if !self.kind.is_list() {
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
        if !self.kind.is_list() {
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
                let value = ((point[1] - self.scroll_grab - track[1]) / span).clamp(0.0, 1.0);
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
        if !self.kind.is_list() || self.playlist_rows.is_empty() {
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
        // Регуляторы «Ноты» — не кнопки: захват начинается сразу, а положение
        // считается от Y в момент нажатия (см. `nota_knob_drag_level`).
        if let Some(index) = self.nota_knob_at(point) {
            let start_level = self
                .nota
                .as_ref()
                .map(|nota| nota.knob_level(index))
                .unwrap_or(0.0);
            self.nota_grab = Some(NotaKnobGrab {
                index,
                start_y: point[1],
                start_level,
            });
            return true;
        }
        if let Some(index) = self.button_at(point) {
            self.pressed_button = Some(index);
            self.hovered_button = Some(index);
            self.rebuild_sprites();
            return true;
        }
        if let Some(index) = self.row_at(point) {
            if self.kind == WindowKind::Library {
                // В библиотеке щелчок по строке переключает её в выделении:
                // так можно отметить несколько папок и добавить их разом.
                // Полный путь кликнутой папки показывается в нижней панели:
                // в строке он обрезан, чтобы не наезжать на счётчик треков.
                self.library_detail = self.playlist_rows.get(index).map(|row| row.title.clone());
                if let Some(position) = self
                    .playlist_selected
                    .iter()
                    .position(|selected| *selected == index)
                {
                    self.playlist_selected.remove(position);
                } else {
                    self.playlist_selected.push(index);
                    self.playlist_selected.sort_unstable();
                }
            } else {
                self.playlist_selected = vec![index];
                self.drag = Some(DragTarget::PlaylistRow { from: index });
                self.playlist_drop = Some(index);
            }
            self.rebuild_sprites();
            self.rebuild_text();
            return true;
        }
        // Клик по пустому месту списка снимает выделение,
        // но не сбрасывает подсветку играющего трека.
        if self.kind.is_list() && !self.playlist_selected.is_empty() {
            self.playlist_selected.clear();
            self.library_detail = None;
            self.rebuild_text();
        } else if self.kind == WindowKind::Library && self.library_detail.is_some() {
            // Клик мимо строки убирает и полный путь из нижней панели.
            self.library_detail = None;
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
        let point = self.design_point(position);
        // Регулятор в руке: уровень считается от точки захвата, поэтому мышь
        // можно вести и выше, и ниже окна — ручка дойдёт до края и упрётся.
        if let Some(grab) = self.nota_grab {
            let level = nota_knob_drag_level(grab.start_level, grab.start_y - point[1]);
            if let Some(nota) = self.nota.as_mut() {
                nota.set_knob_level(grab.index, level);
            }
            self.rebuild_sprites();
            return true;
        }
        if self.drag.is_some() {
            self.update_drag(position);
            self.rebuild_sprites();
            true
        } else {
            // Пересчитываем кнопку под курсором: её «лампочка» загорается при
            // наведении, поэтому смена кнопки требует перерисовки.
            let hovered = self.button_at(point);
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
        // Отпущенный регулятор «Ноты» — не кнопка: действия у него нет, а
        // уровень приложение забирает из `nota_play_levels`.
        if self.nota_grab.take().is_some() {
            self.rebuild_sprites();
            return None;
        }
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
        let grabbed = self.nota_grab.take().is_some();
        let dragged = self.drag.take();
        if let Some(DragTarget::PlaylistRow { from }) = dragged {
            self.playlist_selected = vec![from];
            self.playlist_drop = None;
            self.rebuild_text();
        }
        if pressed || hovered || grabbed || dragged.is_some() {
            self.rebuild_sprites();
        }
    }

    fn rebuild_sprites(&mut self) {
        let mut vertices = Vec::with_capacity(MAX_SPRITE_VERTICES);
        let mut draws = Vec::new();
        // Счётчик «Ноты» — первый слой кадра. Он лежит ПОД фоном: в `main_fon`
        // прорезано окно по кадру счётчика, и только фон может обрезать
        // длинные ленты по кромке. Поэтому его draw'ы идут первыми.
        let mut underlay_draws = 0;
        if self.kind == WindowKind::Nota
            && let Some(nota) = self.nota.as_ref()
        {
            push_sprite_alpha(
                &mut draws,
                &mut vertices,
                &self.sprites,
                self.design_size,
                "nota_counter_frame".to_owned(),
                NOTA_COUNTER_FRAME,
            );
            for (sprite, rect, place) in NOTA_COUNTER_STRIPS {
                // Непрерывное положение колеса: целая часть — цифра,
                // дробная — сдвиг к следующей. У сотен ход в десять раз
                // медленнее, чем у единиц, — как в механическом одометре.
                let position = nota.counter / 10.0_f32.powi(place as i32);
                let offset = nota_counter_offset(position);
                // Вторая копия ленты закрывает переход 9→0: когда первая
                // ушла вверх, сверху уже стоит её продолжение через 482 px.
                for shift in [0.0, NOTA_COUNTER_LOOP] {
                    push_sprite_alpha(
                        &mut draws,
                        &mut vertices,
                        &self.sprites,
                        self.design_size,
                        sprite.to_string(),
                        [rect[0], rect[1] + offset + shift, rect[2], rect[3]],
                    );
                }
            }
            underlay_draws = draws.len();
        }
        match self.kind {
            WindowKind::Main => {
                // Видеополе: чёрная подложка под кадр. Рисуется первой, пока
                // кадр виден, — она закрывает запечённые в фоне «призраки»
                // сегментов ЖК-дисплея, чтобы экран был чистым, а кадр при
                // letterbox — без остаточной подложки. Когда кадр временно
                // скрыт ради показаний громкости/баланса, подложка не
                // рисуется вовсе: настройки должны читаться на фоне ЖК, а не
                // на чёрном прямоугольнике.
                if self.video_covers() {
                    push_sprite_alpha(
                        &mut draws,
                        &mut vertices,
                        &self.sprites,
                        self.design_size,
                        "video_window".to_owned(),
                        VIDEO_RECT,
                    );
                }
                let power_level = self.power_level();
                // Табло зажигается сразу в момент включения: ЖК-дисплей,
                // шкалы VU и эквалайзер не «проявляются» постепенно.
                // Пока в видеополе идёт видео, показания деки не рисуются:
                // они лежат ровно в этом прямоугольнике (см. [`VIDEO_RECT`]).
                let lcd_on = self.lcd_lit() && !self.video_covers();
                // При включении шкалы VU горят с первого кадра: стрелки
                // «вскидываются» одновременно со столбцами эквалайзера, и
                // бросок должен быть виден на подсвеченной шкале.
                let dial_lit = power_level >= POWER_DIAL_LEVEL || self.power == PowerState::Booting;
                // В новом фоне нет запечённых горящих сегментов, поэтому
                // погашенный прибор показывает только призраки фона: маска,
                // закрывавшая старый «впаянный» нижний ряд, больше не нужна.
                let spectrum_rows = if self.video_covers() {
                    0
                } else {
                    self.spectrum_rows_visible()
                };
                if lcd_on {
                    for (cell, digit) in TIME_CELLS.iter().zip(self.display.time_digits()) {
                        push_sprite_alpha(
                            &mut draws,
                            &mut vertices,
                            &self.sprites,
                            self.design_size,
                            format!("main_digit_{digit}"),
                            *cell,
                        );
                    }
                    // Двоеточия времени мигают раз в секунду: полсекунды горят,
                    // полсекунды нет. Обе точки переключаются синхронно.
                    if lcd_blink_lit(self.lcd_blink_t) {
                        for (name, rect) in TIME_SEPARATORS {
                            push_sprite_alpha(
                                &mut draws,
                                &mut vertices,
                                &self.sprites,
                                self.design_size,
                                name.to_owned(),
                                rect,
                            );
                        }
                    }
                    // Битрate: четыре разряда, но старший зажигается только для
                    // значений 1000 и выше — иначе он остаётся погашенным, как на
                    // настоящем счётчике (1411 кбит/с занимает все четыре).
                    let kbps = self.display.bitrate_kbps;
                    let kbps_skip = usize::from(kbps < 1000);
                    for (index, (cell, digit)) in
                        BITRATE_CELLS.iter().zip(four_digits(kbps)).enumerate()
                    {
                        if index < kbps_skip {
                            continue;
                        }
                        push_sprite_alpha(
                            &mut draws,
                            &mut vertices,
                            &self.sprites,
                            self.design_size,
                            format!("kbps_digit_{digit}"),
                            *cell,
                        );
                    }
                    // Частота дискретизации: три разряда, старший зажигается со
                    // 100 кГц, младшие два горят всегда.
                    let khz = self.display.sample_rate_khz;
                    let khz_skip = usize::from(khz < 100);
                    for (index, (cell, digit)) in
                        SAMPLE_RATE_CELLS.iter().zip(three_digits(khz)).enumerate()
                    {
                        if index < khz_skip {
                            continue;
                        }
                        push_sprite_alpha(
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
                        push_sprite_alpha(
                            &mut draws,
                            &mut vertices,
                            &self.sprites,
                            self.design_size,
                            format!("vol_digit_{}", volume_level / 10),
                            VOL_LEVEL_CELLS[0],
                        );
                    }
                    push_sprite_alpha(
                        &mut draws,
                        &mut vertices,
                        &self.sprites,
                        self.design_size,
                        format!("vol_digit_{}", volume_level % 10),
                        VOL_LEVEL_CELLS[1],
                    );
                    // Баланс: спрайт `balance_lvl` едет по шкале ЖК-дисплея.
                    push_sprite_alpha(
                        &mut draws,
                        &mut vertices,
                        &self.sprites,
                        self.design_size,
                        "balance_lvl".to_owned(),
                        self.balance_level_rect(),
                    );
                    // Надписи ЖК-дисплея зажигаются вместе с сегментами: в фоне
                    // они запечены тусклыми призраками, спрайты — яркие.
                    for (name, rect) in LCD_LABELS {
                        push_sprite_alpha(
                            &mut draws,
                            &mut vertices,
                            &self.sprites,
                            self.design_size,
                            name.to_owned(),
                            rect,
                        );
                    }
                }
                // Во время анимации питания реального сигнала ещё нет, поэтому
                // полосы заполняются синтетически: при включении вскидываются
                // на максимум вместе со стрелками и затухают до нижнего ряда,
                // при выключении бьют в максимум и дружно гаснут.
                let spectrum_base = self.power_spectrum_base();
                // На включённом приборе нижний ряд горит всегда — даже когда
                // играет тишина: анализатор должен выглядеть «живым». На
                // включении он же остаётся последним при затухании.
                let min_rows = if self.video_covers() {
                    0
                } else {
                    usize::from(matches!(self.power, PowerState::On | PowerState::Booting))
                };
                for (column, live_height) in self.display.spectrum.iter().enumerate() {
                    let base = spectrum_base.unwrap_or(*live_height);
                    let height = base.round().clamp(0.0, SPECTRUM_ROWS as f32) as usize;
                    // Ряды зажигаются снизу вверх по мере разгорания прибора.
                    let height = height.min(spectrum_rows).max(min_rows);
                    for row in 0..height {
                        let x = SPECTRUM_ORIGIN[0] + column as f32 * SPECTRUM_PITCH[0];
                        let y = SPECTRUM_ORIGIN[1]
                            + (SPECTRUM_ROWS - 1 - row) as f32 * SPECTRUM_PITCH[1];
                        push_sprite_alpha(
                            &mut draws,
                            &mut vertices,
                            &self.sprites,
                            self.design_size,
                            "main_spec_cell_lit".to_owned(),
                            [x, y, SPECTRUM_CELL[0], SPECTRUM_CELL[1]],
                        );
                    }
                }
                // Стрелки: во время самотеста/выключения положением управляет
                // анимация питания, в рабочем режиме — реальный сигнал.
                let (vu_left, vu_right) = match self.vu_override() {
                    Some(value) => (value, value),
                    None => (self.display.vu_left, self.display.vu_right),
                };
                push_vu(
                    &mut draws,
                    &mut vertices,
                    &self.sprites,
                    self.design_size,
                    &VU_LEFT,
                    vu_left,
                    dial_lit,
                );
                push_vu(
                    &mut draws,
                    &mut vertices,
                    &self.sprites,
                    self.design_size,
                    &VU_RIGHT,
                    vu_right,
                    dial_lit,
                );
                if lcd_on {
                    match self.playback {
                        PlaybackState::Playing => push_sprite_alpha(
                            &mut draws,
                            &mut vertices,
                            &self.sprites,
                            self.design_size,
                            "main_ind_play".to_owned(),
                            PLAY_INDICATOR_RECT,
                        ),
                        PlaybackState::Paused => push_sprite_alpha(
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
                        push_sprite_alpha(
                            &mut draws,
                            &mut vertices,
                            &self.sprites,
                            self.design_size,
                            "main_mono".to_owned(),
                            MONO_INDICATOR_RECT,
                        );
                    } else if self.display.channels >= 2 {
                        push_sprite_alpha(
                            &mut draws,
                            &mut vertices,
                            &self.sprites,
                            self.design_size,
                            "main_stereo".to_owned(),
                            STEREO_INDICATOR_RECT,
                        );
                    }
                }
            }
            WindowKind::Playlist | WindowKind::Library => {
                // Нет подсветки строки через спрайт pl_row_selected
                // Выбор строки учитывается только при отрисовке текста
                // Фон собирается из трёх вертикальных срезов: шапка и нижний
                // блок фиксированы, а средний срез (область треков) меняет
                // высоту вместе с окном. Текстуру в середине не растягиваем:
                // показываем её в натуральном масштабе (1 design-пиксель =
                // 1 пиксель текстуры), иначе при изменении высоты окна металл
                // и центральный блик сжимаются и расползаются. При сжатии
                // средний срез обрезается нижним блоком, а при растягивании
                // выше макета лишняя высота добирается повтором нижней части
                // текстуры (см. ниже).
                let base_width = self.design_size[0];
                let base_height = PL_BASE_HEIGHT;
                let footer_top = self.playlist_footer_top();
                let middle_height = (footer_top - PL_BACKGROUND_TOP).max(1.0);
                // Высота среднего среза в самом макете (в текстуре).
                let middle_tex = PL_LIST_BOTTOM - PL_BACKGROUND_TOP;
                let visible_middle = middle_height.min(middle_tex);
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
                    [0.0, PL_BACKGROUND_TOP, base_width, visible_middle],
                    [
                        0.0,
                        PL_BACKGROUND_TOP / base_height,
                        1.0,
                        (PL_BACKGROUND_TOP + visible_middle) / base_height,
                    ],
                );
                if middle_height > middle_tex {
                    // Окно выше макета: добираем высоту повтором нижней части
                    // текстуры в натуральном масштабе (не растягиваем — иначе
                    // мелкий металл превращается в вертикальные полосы).
                    // Каждый следующий кусок зеркалим, чтобы стыки совпадали
                    // по яркости и не было видимых швов.
                    let mut remaining = middle_height - middle_tex;
                    let mut y = PL_BACKGROUND_TOP + middle_tex;
                    let mut flip = true;
                    while remaining > 0.5 {
                        let seg = remaining.min(middle_tex);
                        let v_near = PL_LIST_BOTTOM / base_height;
                        let v_far = (PL_LIST_BOTTOM - seg) / base_height;
                        let uv = if flip {
                            [0.0, v_near, 1.0, v_far]
                        } else {
                            [0.0, v_far, 1.0, v_near]
                        };
                        push_sprite_uv(
                            &mut draws,
                            &mut vertices,
                            &self.sprites,
                            self.design_size,
                            "pl_background".to_owned(),
                            [0.0, y, base_width, seg],
                            uv,
                        );
                        y += seg;
                        remaining -= seg;
                        flip = !flip;
                    }
                }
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
                // Панель времени — отдельный спрайт поверх фона плейлиста.
                // В библиотеке её нет: там нижняя панель — часть фона окна,
                // и статус/полный путь рисуются прямо на ней.
                if self.kind == WindowKind::Playlist {
                    push_sprite(
                        &mut draws,
                        &mut vertices,
                        &self.sprites,
                        self.design_size,
                        "pl_time_panel".to_owned(),
                        self.layout_rect(PL_TIME_PANEL),
                    );
                }
            }
            WindowKind::Nota => {
                if let Some(nota) = self.nota.as_ref() {
                    // Винты нижней кромки окна счётчика лежат в PSD выше
                    // корпуса, поэтому рисуются уже поверх фона.
                    for (name, rect) in NOTA_COUNTER_PINS {
                        push_sprite_alpha(
                            &mut draws,
                            &mut vertices,
                            &self.sprites,
                            self.design_size,
                            name.to_owned(),
                            rect,
                        );
                    }
                    // Плёнка лежит над корпусом и под катушками, поэтому её
                    // ветви рисуются здесь: после фона и до катушек. Плёнка
                    // намотана на катушки — на пустом магнитофоне нет ни того,
                    // ни другого (см. [`NotaState::has_tracks`]).
                    if nota.has_tracks {
                        push_sprite_alpha(
                            &mut draws,
                            &mut vertices,
                            &self.sprites,
                            self.design_size,
                            "nota_tape_left".to_owned(),
                            NOTA_TAPE_LEFT,
                        );
                        push_sprite_alpha(
                            &mut draws,
                            &mut vertices,
                            &self.sprites,
                            self.design_size,
                            "nota_tape_right".to_owned(),
                            NOTA_TAPE_RIGHT,
                        );
                        // Катушки лежат поверх корпуса, прижимные шайбы — поверх
                        // катушек. Лампа «СЕТЬ», шкалы и стрелки зажигаются
                        // только при включённом питании окна.
                        push_sprite_alpha_rotated(
                            &mut draws,
                            &mut vertices,
                            &self.sprites,
                            self.design_size,
                            "nota_reel_left".to_owned(),
                            NOTA_REEL_LEFT,
                            NOTA_REEL_LEFT_PIVOT,
                            nota.angle_left,
                        );
                        push_sprite_alpha_rotated(
                            &mut draws,
                            &mut vertices,
                            &self.sprites,
                            self.design_size,
                            "nota_reel_right".to_owned(),
                            NOTA_REEL_RIGHT,
                            NOTA_REEL_RIGHT_PIVOT,
                            nota.angle_right,
                        );
                    }
                    push_sprite_alpha(
                        &mut draws,
                        &mut vertices,
                        &self.sprites,
                        self.design_size,
                        "nota_spool_left".to_owned(),
                        NOTA_SPOOL_LEFT,
                    );
                    push_sprite_alpha(
                        &mut draws,
                        &mut vertices,
                        &self.sprites,
                        self.design_size,
                        "nota_spool_right".to_owned(),
                        NOTA_SPOOL_RIGHT,
                    );
                    // Центральные винты — часть механики катушки: крутятся
                    // синхронно с ней, чтобы был виден прорез шлица.
                    push_sprite_alpha_rotated(
                        &mut draws,
                        &mut vertices,
                        &self.sprites,
                        self.design_size,
                        "nota_spool_axis_left".to_owned(),
                        NOTA_SPOOL_AXIS_LEFT,
                        NOTA_SPOOL_AXIS_LEFT_PIVOT,
                        nota.angle_left,
                    );
                    push_sprite_alpha_rotated(
                        &mut draws,
                        &mut vertices,
                        &self.sprites,
                        self.design_size,
                        "nota_spool_axis_right".to_owned(),
                        NOTA_SPOOL_AXIS_RIGHT,
                        NOTA_SPOOL_AXIS_RIGHT_PIVOT,
                        nota.angle_right,
                    );
                    // Механизм верхней панели поднимается вместе с защёлкой
                    // Play и работает без электричества — поэтому слой и
                    // называется `on_mechanism_without_power_supply`. При
                    // паузе клавиша остаётся нажатой, значит механизм тоже:
                    // его отпускает только Stop (или соседняя защёлка).
                    if nota_mechanism_lifted(nota) {
                        push_sprite_alpha(
                            &mut draws,
                            &mut vertices,
                            &self.sprites,
                            self.design_size,
                            "nota_on_mechanism".to_owned(),
                            NOTA_ON_MECHANISM,
                        );
                    }
                    if nota.power_on {
                        // Подсветка кромки панели (слой `on_effect`) горит
                        // только при включённом питании и ложится поверх
                        // механизма.
                        push_sprite_alpha(
                            &mut draws,
                            &mut vertices,
                            &self.sprites,
                            self.design_size,
                            "nota_on_effect".to_owned(),
                            NOTA_ON_EFFECT,
                        );
                        push_sprite_alpha(
                            &mut draws,
                            &mut vertices,
                            &self.sprites,
                            self.design_size,
                            "nota_light_on".to_owned(),
                            NOTA_LIGHT_ON,
                        );
                        push_sprite_alpha(
                            &mut draws,
                            &mut vertices,
                            &self.sprites,
                            self.design_size,
                            "nota_vu_dial_left".to_owned(),
                            NOTA_VU_LEFT,
                        );
                        push_sprite_alpha(
                            &mut draws,
                            &mut vertices,
                            &self.sprites,
                            self.design_size,
                            "nota_vu_dial_right".to_owned(),
                            NOTA_VU_RIGHT,
                        );
                    }
                    // Стрелки VU — физическая механика шкалы: они остаются на
                    // месте и у выключенного прибора, гаснет только подсветка
                    // шкалы. Поэтому стрелки рисуются независимо от питания, а
                    // без сигнала (и без сети) лежат на `VU_REST`.
                    let needle_angle =
                        |value: f32| (value + VU_REST).clamp(0.0, 1.0) * NOTA_VU_SWEEP;
                    push_sprite_alpha_rotated(
                        &mut draws,
                        &mut vertices,
                        &self.sprites,
                        self.design_size,
                        "nota_needle_left".to_owned(),
                        NOTA_NEEDLE_LEFT,
                        NOTA_NEEDLE_LEFT_PIVOT,
                        needle_angle(self.display.vu_left),
                    );
                    push_sprite_alpha_rotated(
                        &mut draws,
                        &mut vertices,
                        &self.sprites,
                        self.design_size,
                        "nota_needle_right".to_owned(),
                        NOTA_NEEDLE_RIGHT,
                        NOTA_NEEDLE_RIGHT_PIVOT,
                        needle_angle(self.display.vu_right),
                    );
                    // Пластины «I КАНАЛ»/«II КАНАЛ» лежат поверх основания
                    // стрелки и не зависят от питания: они закрывают ось
                    // стрелки, как корпус настоящего индикатора. Поэтому слой
                    // рисуется всегда, а не только вместе с подсветкой шкал.
                    push_sprite_alpha(
                        &mut draws,
                        &mut vertices,
                        &self.sprites,
                        self.design_size,
                        "nota_mechanism_left".to_owned(),
                        NOTA_MECHANISM_LEFT,
                    );
                    push_sprite_alpha(
                        &mut draws,
                        &mut vertices,
                        &self.sprites,
                        self.design_size,
                        "nota_mechanism_right".to_owned(),
                        NOTA_MECHANISM_RIGHT,
                    );
                    // Регуляторы уровня каналов — физическая механика панели:
                    // видны и у выключенного прибора (в PSD они лежат отдельными
                    // слоями поверх корпуса). Ручка крутится вокруг центра
                    // диска, а угол отсчитывается от положения «0» в PSD.
                    for (index, knob) in NOTA_KNOBS.iter().enumerate() {
                        push_sprite_alpha_rotated(
                            &mut draws,
                            &mut vertices,
                            &self.sprites,
                            self.design_size,
                            knob.sprite.to_owned(),
                            knob.rect,
                            [
                                knob.rect[0] + knob.rect[2] * 0.5,
                                knob.rect[1] + knob.rect[3] * 0.5,
                            ],
                            nota_knob_angle(nota.knob_level(index)),
                        );
                    }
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
        // Главное окно живёт ровно в design-пикселях, поэтому кнопки рисуются
        // по видимой части спрайта: 1:1, без растяжения, поля PNG не мешают.
        // В плейлисте часть кнопок исторически описана зоной шире полотна PNG
        // (`pl_btn_close`: 46×46 в зоне 50×47), поэтому там спрайт подгоняется
        // по пропорциям и центрируется внутри зоны — как и раньше.
        let by_alpha = matches!(self.kind, WindowKind::Main | WindowKind::Nota);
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
                if by_alpha {
                    push_sprite_alpha(
                        &mut draws,
                        &mut vertices,
                        &self.sprites,
                        self.design_size,
                        "backlighting_on".to_owned(),
                        glow,
                    );
                } else {
                    push_sprite(
                        &mut draws,
                        &mut vertices,
                        &self.sprites,
                        self.design_size,
                        "backlighting_on".to_owned(),
                        glow,
                    );
                }
            }
            if let Some(name) = self.button_texture(index) {
                if by_alpha {
                    push_sprite_alpha(
                        &mut draws,
                        &mut vertices,
                        &self.sprites,
                        self.design_size,
                        name.to_owned(),
                        rect,
                    );
                    continue;
                }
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
        self.sprite_underlay_draws = underlay_draws;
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
        // Бегущая строка — часть подсветки: на выключенном приборе её нет.
        // Она лежит в видеополе (`TICKER_ORIGIN` ≈ верхний левый угол
        // [`VIDEO_RECT`]), поэтому при активном видео тоже не рисуется.
        if self.power != PowerState::On || self.video_covers() {
            self.ticker_vertices = 0;
            return;
        }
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
        let tex_width = self.text_layer.width.max(1);
        let tex_height = self.text_layer.height.max(1);
        self.text_layer.pixels.fill(0);
        self.text_dirty = false;
        // Масштаб считаем по размеру окна, а не текстуры: у окон со списком
        // текстура может быть выше окна (запас под растягивание нижней грани),
        // и тогда её лишняя высота не должна менять размер шрифта.
        let win_width = self.size.width.max(1);
        let win_height = self.size.height.max(1);
        let sx = win_width as f32 / self.design_size[0].max(1.0);
        let sy = win_height as f32 / self.design_size[1].max(1.0);

        match self.kind {
            WindowKind::Main => {
                // Название формата лежит в видеополе: при активном видео
                // панель уступает место кадру. ЖК-надписи появляются с первого
                // кадра включения, а при выключении гаснут по уровню питания.
                if self.lcd_lit()
                    && !self.video_covers()
                    && !self.display.format.is_empty()
                    && let Some(font) = self.font.as_ref()
                {
                    draw_scaled(
                        &mut self.text_layer.pixels,
                        tex_width,
                        tex_height,
                        font,
                        &self.display.format,
                        FORMAT_PANEL_RECT,
                        FORMAT_FONT,
                        TextAlign::Center,
                        TEXT_COLOR,
                        sx,
                        sy,
                    );
                }
            }
            WindowKind::Playlist | WindowKind::Library => {
                let rows = self.visible_rows();
                self.draw_list_rows(0..rows);
                self.draw_list_footer();
            }
            WindowKind::Nota => {}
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
                        draw_scaled(
                            &mut self.text_layer.pixels,
                            tex_width,
                            tex_height,
                            label_font,
                            &text,
                            rect,
                            px / sy.max(0.001),
                            TextAlign::Center,
                            KASSETTE_TITLE_COLOR,
                            sx,
                            sy,
                        );
                    }
                }
            }
        }

        self.upload_text_band(0, tex_height);
        self.text_list_layout = if self.kind.is_list() {
            Some(ListTextLayout {
                window_width: win_width,
                window_height: win_height,
                footer_top: self.playlist_footer_top() * sy,
                visible_rows: self.visible_rows(),
                scroll: self.playlist_scroll,
            })
        } else {
            None
        };
    }

    /// Рисует строки списка `rows` (номера видимых строк, не индексы треков).
    ///
    /// Вызывается и при полной пересборке текста, и при точечной дорисовке
    /// новых строк во время перетаскивания нижней грани. Строки стоят на
    /// неизменных местах, потому что масштаб по X при этом не меняется.
    fn draw_list_rows(&mut self, rows: std::ops::Range<usize>) {
        if !self.kind.is_list() {
            return;
        }
        let Some(font) = self.font.as_ref() else {
            return;
        };
        let tex_width = self.text_layer.width.max(1);
        let tex_height = self.text_layer.height.max(1);
        let win_width = self.size.width.max(1);
        let win_height = self.size.height.max(1);
        let sx = win_width as f32 / self.design_size[0].max(1.0);
        let sy = win_height as f32 / self.design_size[1].max(1.0);
        let library = self.kind == WindowKind::Library;
        let pixels = &mut self.text_layer.pixels;
        for visible in rows {
            let index = self.playlist_scroll + visible;
            let Some(row) = self.playlist_rows.get(index) else {
                break;
            };
            let y = PL_ROW_RECT[1] + visible as f32 * PL_ROW_RECT[3];
            let selected = self.playlist_selected.contains(&index)
                || (self.playlist_current == Some(index) && !library);
            let color = if selected {
                TEXT_COLOR_SELECTED
            } else {
                TEXT_COLOR
            };
            // В библиотеке путь обрезается по фактической ширине колонки:
            // длинный путь иначе наезжает на правую колонку с числом треков.
            let (title, right) = if library {
                (
                    truncate_text(
                        font,
                        &row.title,
                        PL_ROW_FONT * sy,
                        (LIB_PATH_RIGHT - PL_TITLE_LEFT) * sx,
                    ),
                    LIB_PATH_RIGHT,
                )
            } else {
                (row.title.clone(), PL_TITLE_RIGHT)
            };
            draw_scaled(
                pixels,
                tex_width,
                tex_height,
                font,
                &title,
                [PL_TITLE_LEFT, y, right - PL_TITLE_LEFT, PL_ROW_RECT[3]],
                PL_ROW_FONT,
                TextAlign::Left,
                color,
                sx,
                sy,
            );
            let detail = if library {
                row.detail
                    .clone()
                    .unwrap_or_else(|| format_duration(row.duration_secs))
            } else {
                format_duration(row.duration_secs)
            };
            draw_scaled(
                pixels,
                tex_width,
                tex_height,
                font,
                &detail,
                [PL_TIME_RIGHT - 420.0, y, 420.0, PL_ROW_RECT[3]],
                PL_TIME_FONT,
                TextAlign::Right,
                color,
                sx,
                sy,
            );
        }
    }

    /// Рисует нижний блок текста: панель времени плейлиста или подписи,
    /// статус и полный путь библиотеки.
    ///
    /// Блок «едет» вместе с нижней гранью окна, поэтому при перетаскивании его
    /// достаточно стереть и нарисовать заново — строки списка при этом не
    /// перерисовываются.
    fn draw_list_footer(&mut self) {
        if !self.kind.is_list() {
            return;
        }
        let Some(font) = self.font.as_ref() else {
            return;
        };
        let tex_width = self.text_layer.width.max(1);
        let tex_height = self.text_layer.height.max(1);
        let win_width = self.size.width.max(1);
        let win_height = self.size.height.max(1);
        let sx = win_width as f32 / self.design_size[0].max(1.0);
        let sy = win_height as f32 / self.design_size[1].max(1.0);

        if self.kind == WindowKind::Playlist {
            let time_current = self.layout_rect(PL_TIME_CURRENT);
            let time_total = self.layout_rect(PL_TIME_TOTAL);
            if self.playlist_rows.is_empty() {
                return;
            }
            let current = format!(
                "{} / {}",
                format_duration(self.display.time_seconds as f64),
                format_duration(self.playlist_current_secs)
            );
            let total = format!(
                "{} TRACKS   {}",
                self.playlist_rows.len(),
                format_duration(self.playlist_total_secs)
            );
            let pixels = &mut self.text_layer.pixels;
            draw_scaled(
                pixels,
                tex_width,
                tex_height,
                font,
                &current,
                time_current,
                PL_TOTAL_FONT,
                TextAlign::Center,
                TEXT_COLOR,
                sx,
                sy,
            );
            draw_scaled(
                pixels,
                tex_width,
                tex_height,
                font,
                &total,
                time_total,
                PL_TOTAL_FONT,
                TextAlign::Center,
                TEXT_COLOR,
                sx,
                sy,
            );
            return;
        }

        // Подписи под кнопками: две строки, как в скине плейлиста. Нижний блок
        // (кнопки, подписи, статус) сдвигается вместе с высотой окна, поэтому
        // прямоугольники считаются через `layout_rect`, а не по абсолютной
        // координате макета.
        let mut labels: Vec<(&str, [f32; 4])> = Vec::new();
        let captions = [["ADD", "SELECTED"], ["BROWSE", "PC"], ["RESCAN", "ALL"]];
        for (index, lines) in captions.iter().enumerate() {
            let Some(button) = self.buttons.get(index) else {
                continue;
            };
            let center = button.rect[0] + button.rect[2] * 0.5;
            let label_width = 260.0;
            for (line, text) in lines.iter().enumerate() {
                labels.push((
                    *text,
                    self.layout_rect([
                        center - label_width * 0.5,
                        LIB_LABEL_TOP + line as f32 * LIB_LABEL_LINE,
                        label_width,
                        LIB_LABEL_LINE,
                    ]),
                ));
            }
        }
        let detail_rect = self.layout_rect(LIB_DETAIL_RECT);
        let status_rect = self.layout_rect(LIB_STATUS_RECT);
        // Клик по папке показывает её полный путь в нижней панели; без
        // выбранной папки там остаётся подсказка/прогресс поиска.
        let detail = self.library_detail.clone();
        let status = self.library_status.clone();
        let status_color = if self.library_scanning {
            TEXT_COLOR_SELECTED
        } else {
            TEXT_COLOR
        };
        let detail_font_design = detail.as_ref().map(|detail| {
            let max_px = detail_rect[2] * sx;
            let desired_px = LIB_STATUS_FONT * sy;
            let text_width = measure_text(font, detail, desired_px);
            let px = if text_width > max_px && text_width > 0.0 {
                (desired_px * max_px / text_width).max(6.0)
            } else {
                desired_px
            };
            px / sy.max(0.001)
        });

        let pixels = &mut self.text_layer.pixels;
        for (text, rect) in &labels {
            draw_scaled(
                pixels,
                tex_width,
                tex_height,
                font,
                text,
                *rect,
                LIB_LABEL_FONT,
                TextAlign::Center,
                LIB_LABEL_COLOR,
                sx,
                sy,
            );
        }
        if let Some(detail) = detail.as_deref() {
            draw_scaled(
                pixels,
                tex_width,
                tex_height,
                font,
                detail,
                detail_rect,
                detail_font_design.unwrap_or(LIB_STATUS_FONT),
                TextAlign::Center,
                TEXT_COLOR_SELECTED,
                sx,
                sy,
            );
        } else if !status.is_empty() {
            draw_scaled(
                pixels,
                tex_width,
                tex_height,
                font,
                &status,
                status_rect,
                LIB_STATUS_FONT,
                TextAlign::Center,
                status_color,
                sx,
                sy,
            );
        }
    }

    /// Стирает строки `top..bottom` текстового слоя (пиксели окна).
    fn clear_text_band(&mut self, top: u32, bottom: u32) {
        let width = self.text_layer.width.max(1) as usize;
        let bottom = (bottom as usize).min(self.text_layer.height as usize);
        let top = (top as usize).min(bottom);
        let from = top * width * 4;
        let to = bottom * width * 4;
        if from < to {
            self.text_layer.pixels[from..to].fill(0);
        }
    }

    /// Выгружает строки `top..bottom` текстового слоя в текстуру.
    fn upload_text_band(&mut self, top: u32, bottom: u32) {
        let width = self.text_layer.width.max(1);
        let row_bytes = 4 * width as usize;
        let rows = self.text_layer.pixels.len() / row_bytes;
        let bottom = (bottom as usize).min(rows);
        let top = (top as usize).min(bottom);
        if top >= bottom {
            return;
        }
        let start = top * row_bytes;
        let end = bottom * row_bytes;
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.text_layer._texture,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: 0,
                    y: top as u32,
                    z: 0,
                },
                aspect: wgpu::TextureAspect::All,
            },
            &self.text_layer.pixels[start..end],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4 * width),
                rows_per_image: Some((bottom - top) as u32),
            },
            wgpu::Extent3d {
                width,
                height: (bottom - top) as u32,
                depth_or_array_layers: 1,
            },
        );
    }

    /// Точечная перерисовка текста при перетаскивании нижней грани.
    ///
    /// Ширина окна не меняется, поэтому строки списка остаются на своих
    /// местах: двигается только нижний блок, а из-за изменения высоты
    /// открываются или скрываются строки. Стираем полосу от верхней из двух
    /// позиций нижнего блока до низа окна, дорисовываем новые строки и нижний
    /// блок заново. Возвращает `false`, если нужна полная пересборка: слой
    /// ещё не готов, изменилась ширина окна или прокрутка.
    fn relayout_list_text_live(&mut self) -> bool {
        if !self.kind.is_list() {
            return false;
        }
        let win_width = self.size.width.max(1);
        let win_height = self.size.height.max(1);
        if win_width != self.text_layer.width {
            return false;
        }
        let Some(old) = self.text_list_layout else {
            return false;
        };
        if old.window_width != win_width || old.scroll != self.playlist_scroll {
            return false;
        }
        let sy = win_height as f32 / self.design_size[1].max(1.0);
        let visible = self.visible_rows();
        let footer_top = self.playlist_footer_top() * sy;
        // Стираем старый и новый нижний блок. Если открылись новые строки,
        // их верх может лежать выше старого нижнего блока (в промежутке между
        // последней строкой и панелью), поэтому полосу начинаем с первой
        // дорисованной строки — иначе её верх не попадёт в выгрузку.
        let mut top = old.footer_top.min(footer_top).floor().max(0.0) as u32;
        if visible > old.visible_rows {
            let row_top = (PL_ROW_RECT[1] + old.visible_rows as f32 * PL_ROW_RECT[3]) * sy;
            top = top.min(row_top.floor().max(0.0) as u32);
        }
        let bottom = old
            .window_height
            .max(win_height)
            .min(self.text_layer.height);
        self.clear_text_band(top, bottom);
        if visible > old.visible_rows {
            self.draw_list_rows(old.visible_rows..visible);
        }
        self.draw_list_footer();
        self.upload_text_band(top, bottom);
        self.text_list_layout = Some(ListTextLayout {
            window_width: win_width,
            window_height: win_height,
            footer_top,
            visible_rows: visible,
            scroll: self.playlist_scroll,
        });
        true
    }

    pub fn render(&mut self) -> Result<(), RenderError> {
        if self.text_dirty {
            self.rebuild_text();
        }
        // Поверхность догоняет окно только здесь: живой ресайз меняет размер
        // на каждый шаг мыши, а swapchain пересоздаётся под кадр.
        self.sync_target();
        if self.layered.is_some() {
            self.render_layered();
            return Ok(());
        }
        let Some(surface) = self.surface.as_ref() else {
            return Ok(());
        };
        let output = match surface.get_current_texture() {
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
        self.record_frame(&mut encoder, &view);
        self.queue.submit(Some(encoder.finish()));
        self.queue.present(output);
        Ok(())
    }

    /// Рисует кадр слоистого окна и копирует пиксели в память.
    ///
    /// Прочитать кадр обратно приходится потому, что `UpdateLayeredWindow`
    /// (единственный способ отдать окну попиксельную альфу на Windows) берёт
    /// пиксели из памяти. Один кадр «Ноты» — это ~1.1 МБ, на слабых машинах
    /// копирование стоит 1-3 мс, зато прозрачность честная.
    fn render_layered(&mut self) {
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("layered frame encoder"),
            });
        {
            let Some(target) = self.layered.as_ref() else {
                return;
            };
            self.record_frame(&mut encoder, &target.view);
            encoder.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo {
                    texture: &target.texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyBufferInfo {
                    buffer: &target.buffer,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(target.padded_row),
                        rows_per_image: Some(target.size.height),
                    },
                },
                wgpu::Extent3d {
                    width: target.size.width,
                    height: target.size.height,
                    depth_or_array_layers: 1,
                },
            );
        }
        self.queue.submit(Some(encoder.finish()));
        let Some(target) = self.layered.as_mut() else {
            return;
        };
        let slice = target.buffer.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        let row_bytes = target.size.width as usize * 4;
        let row_stride = target.padded_row as usize;
        if let Ok(data) = slice.get_mapped_range() {
            for (row, chunk) in data.chunks(row_stride).enumerate() {
                let Some(dst) = target
                    .pixels
                    .get_mut(row * row_bytes..(row + 1) * row_bytes)
                else {
                    break;
                };
                dst.copy_from_slice(&chunk[..row_bytes]);
            }
        }
        target.buffer.unmap();
    }

    /// Кадр слоистого окна: BGRA с premultiplied alpha, строки без выравнивания.
    ///
    /// `None` — окно выводится через swapchain, и кадр отдавать системе не нужно.
    pub fn layered_frame(&self) -> Option<(&[u8], PhysicalSize<u32>)> {
        let target = self.layered.as_ref()?;
        Some((&target.pixels, target.size))
    }

    /// Кадр окна должен попасть в систему через `UpdateLayeredWindow`.
    pub fn is_layered(&self) -> bool {
        self.layered.is_some()
    }

    /// Записывает в `encoder` проход отрисовки всего кадра в `view`.
    fn record_frame(&self, encoder: &mut wgpu::CommandEncoder, view: &wgpu::TextureView) {
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("background pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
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
            // Подложка счётчика «Ноты» рисуется ДО фона. В фоне прорезано
            // окно, и только он может обрезать длинные ленты по кромке.
            // Остальные окна начинают сразу с фона.
            if self.sprite_vertices > 0 && self.sprite_underlay_draws > 0 {
                pass.set_pipeline(&self.sprite_pipeline);
                pass.set_vertex_buffer(0, self.sprite_buffer.slice(..));
                for draw in &self.sprite_draws[..self.sprite_underlay_draws] {
                    if let Some(sprite) = self.sprites.get(&draw.name) {
                        pass.set_bind_group(0, &sprite.bind_group, &[]);
                        pass.draw(draw.start..draw.start + draw.count, 0..1);
                    }
                }
            }
            // У списков (плейлист, библиотека) фон собирается из трёх
            // sprite-срезов (см. rebuild_sprites), поэтому общий полноэкранный
            // фон здесь не рисуем.
            if !self.kind.is_list() {
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, &self.bind_group, &[]);
                pass.draw(0..3, 0..1);
            }
            if self.sprite_vertices > 0 {
                pass.set_pipeline(&self.sprite_pipeline);
                pass.set_vertex_buffer(0, self.sprite_buffer.slice(..));
                for draw in &self.sprite_draws[self.sprite_underlay_draws..] {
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
            // Видео — последним слоем, поверх спрайтов и надписей. Кадр
            // непрозрачный, поэтому alpha blending ничего не портит. На
            // выключенном приборе кадр не рисуется вовсе: он не должен
            // перекрывать погасание табло.
            if self.power == PowerState::On
                && self.video_vertices > 0
                && !self.video_suppressed
                && let Some(bind_group) = self.video_bind_group.as_ref()
            {
                pass.set_pipeline(&self.sprite_pipeline);
                pass.set_bind_group(0, bind_group, &[]);
                pass.set_vertex_buffer(0, self.video_buffer.slice(..));
                pass.draw(0..self.video_vertices, 0..1);
            }
        }
    }

    pub fn size(&self) -> PhysicalSize<u32> {
        self.size
    }
}

/// Отдельная поверхность для полноэкранного видео.
///
/// Это не полноценный [`Renderer`]: рисовать нужно только кадр, поэтому нет
/// ни спрайтов, ни текста, ни фона. Пайплайн тот же, что у спрайтов, но без
/// альфа-смешивания: кадр непрозрачный, а поля вокруг него закрывает чёрный
/// клир. Окно открывается двойным левым кликом по видеополю.
pub struct VideoSurface {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
    buffer: wgpu::Buffer,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    bind_group: Option<wgpu::BindGroup>,
    texture: Option<wgpu::Texture>,
    dims: (u32, u32),
    seq: u64,
    vertices: u32,
    size: PhysicalSize<u32>,
}

impl VideoSurface {
    pub fn new(gpu: &GpuContext, window: Arc<Window>) -> Result<Self> {
        let size = window.inner_size();
        let surface = gpu
            .instance
            .create_surface(window)
            .context("create video surface")?;
        let capabilities = surface.get_capabilities(&gpu.adapter);
        let format = capabilities
            .formats
            .iter()
            .copied()
            .find(wgpu::TextureFormat::is_srgb)
            .or_else(|| capabilities.formats.first().copied())
            .unwrap_or(wgpu::TextureFormat::Bgra8UnormSrgb);
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::Fifo,
            color_space: wgpu::SurfaceColorSpace::Auto,
            desired_maximum_frame_latency: 2,
            alpha_mode: capabilities
                .alpha_modes
                .first()
                .copied()
                .unwrap_or(wgpu::CompositeAlphaMode::Opaque),
            view_formats: vec![],
        };
        surface.configure(&gpu.device, &config);

        let layout = gpu
            .device
            .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("video surface bind group layout"),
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
        let pipeline_layout = gpu
            .device
            .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("video surface pipeline layout"),
                bind_group_layouts: &[Some(&layout)],
                immediate_size: 0,
            });
        let shader = gpu
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("video surface shader"),
                source: wgpu::ShaderSource::Wgsl(SPRITE_SHADER.into()),
            });
        let pipeline = gpu
            .device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("video surface pipeline"),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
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
                    module: &shader,
                    entry_point: Some("fs_sprite"),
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
        let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("video surface quad"),
            size: 6 * 16,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let sampler = gpu.device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("video surface sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        Ok(Self {
            surface,
            device: gpu.device.clone(),
            queue: gpu.queue.clone(),
            config,
            pipeline,
            buffer,
            layout,
            sampler,
            bind_group: None,
            texture: None,
            dims: (0, 0),
            seq: 0,
            vertices: 0,
            size,
        })
    }

    /// Новый размер окна (полноэкранное окно могут перетащить на другой монитор).
    pub fn resize(&mut self, size: PhysicalSize<u32>) {
        if size.width == 0 || size.height == 0 || size == self.size {
            return;
        }
        self.size = size;
        self.config.width = size.width;
        self.config.height = size.height;
        self.surface.configure(&self.device, &self.config);
        self.rebuild_quad();
    }

    /// Загружает кадр (BGRA, сверху вниз). Повторный `seq` игнорируется.
    pub fn set_frame(&mut self, width: u32, height: u32, seq: u64, pixels: &[u8]) {
        let row = width as usize * 4;
        if width == 0 || height == 0 || pixels.len() < row * height as usize {
            return;
        }
        if seq == self.seq {
            return;
        }
        if self.dims != (width, height) || self.bind_group.is_none() {
            let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("video surface frame"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Bgra8UnormSrgb,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("video surface bind group"),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                ],
            });
            self.texture = Some(texture);
            self.bind_group = Some(bind_group);
            self.dims = (width, height);
        }
        let Some(texture) = self.texture.as_ref() else {
            return;
        };
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: Some(height),
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        self.seq = seq;
        self.rebuild_quad();
    }

    /// Пересчитывает letterbox-квад под текущий размер окна и кадра.
    fn rebuild_quad(&mut self) {
        let (width, height) = self.dims;
        if width == 0 || height == 0 || self.size.width == 0 || self.size.height == 0 {
            self.vertices = 0;
            return;
        }
        let window_aspect = self.size.width as f32 / self.size.height as f32;
        let video_aspect = width as f32 / height as f32;
        let (x, y, w, h) = if video_aspect > window_aspect {
            let height = self.size.width as f32 / video_aspect;
            (
                0.0,
                (self.size.height as f32 - height) * 0.5,
                self.size.width as f32,
                height,
            )
        } else {
            let width = self.size.height as f32 * video_aspect;
            (
                (self.size.width as f32 - width) * 0.5,
                0.0,
                width,
                self.size.height as f32,
            )
        };
        let design = [self.size.width as f32, self.size.height as f32];
        let mut vertices: Vec<[f32; 4]> = Vec::with_capacity(6);
        push_sprite_quad_uv(&mut vertices, [x, y, w, h], [0.0, 0.0, 1.0, 1.0], design);
        let mut bytes = Vec::with_capacity(6 * 16);
        for vertex in &vertices {
            for value in vertex {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
        }
        self.queue.write_buffer(&self.buffer, 0, &bytes);
        self.vertices = 6;
    }

    pub fn render(&mut self) -> Result<(), RenderError> {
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
                label: Some("video frame encoder"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("video pass"),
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
            if self.vertices > 0
                && let Some(bind_group) = self.bind_group.as_ref()
            {
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, bind_group, &[]);
                pass.set_vertex_buffer(0, self.buffer.slice(..));
                pass.draw(0..self.vertices, 0..1);
            }
        }
        self.queue.submit(Some(encoder.finish()));
        self.queue.present(output);
        Ok(())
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
        assert_eq!(BALANCE_LEVEL_X[balance_level_index(0.5)], 1884.0);
        // Значения между рисками притягиваются к ближайшей, а не «висят» между.
        assert_eq!(balance_level_index(0.175), 1);
        assert_eq!(balance_level_index(0.56), 4);
        assert_eq!(balance_level_index(1.5), BALANCE_LEVEL_X.len() - 1);
    }

    #[test]
    fn power_slam_needle_rises_and_falls_without_hold() {
        // Старт и финиш — стрелка у левого упора на всём диапазоне фаз.
        assert_eq!(power_slam_needle(-1.0, VU_REST), VU_REST);
        assert_eq!(power_slam_needle(0.0, VU_REST), VU_REST);
        assert_eq!(power_slam_needle(1.0, VU_REST), VU_REST);
        assert_eq!(power_slam_needle(2.0, VU_REST), VU_REST);
        // К концу фазы броска стрелка уже у правого упора.
        assert!((power_slam_needle(POWER_SLAM_PHASE, VU_REST) - 1.0).abs() < 1e-6);
        // Бросок монотонен и не выходит за шкалу.
        let mut previous = -1.0;
        let mut phase = 0.0;
        while phase <= POWER_SLAM_PHASE {
            let value = power_slam_needle(phase, VU_REST);
            assert!(
                value >= previous - 1e-6 && (0.0..=1.0).contains(&value),
                "phase {phase}: {value} < {previous}"
            );
            previous = value;
            phase += 0.005;
        }
        // Паузы на максимуме нет: уже на первом шаге после броска стрелка уходит
        // вниз, а участок спада по длительности равен участку броска.
        let just_after = power_slam_needle(POWER_SLAM_PHASE + 0.01, VU_REST);
        assert!(just_after < 0.99, "hold leak: {just_after}");
        assert!((POWER_FALL_END - POWER_SLAM_PHASE - POWER_SLAM_PHASE).abs() < 1e-6);
        // Спад монотонен и завершается в покое.
        let mut previous = 1.0;
        let mut phase = POWER_SLAM_PHASE;
        while phase <= POWER_FALL_END {
            let value = power_slam_needle(phase, VU_REST);
            assert!(
                value <= previous + 1e-6,
                "fall at phase {phase}: {value} > {previous}"
            );
            previous = value;
            phase += 0.005;
        }
        assert_eq!(power_slam_needle(POWER_FALL_END, VU_REST), VU_REST);
    }

    #[test]
    fn power_levels_and_phases_are_ordered() {
        // ЖК-дисплей загорается по уровню питания, лампочка кнопки — последней.
        let levels = [POWER_LCD_LEVEL, POWER_DIAL_LEVEL, POWER_LAMP_LEVEL, 1.0];
        for pair in levels.windows(2) {
            assert!(
                pair[0] < pair[1],
                "уровни питания идут не по возрастанию: {levels:?}"
            );
        }
        // Фазы броска и затухания укладываются в анимацию, а паузы на максимуме
        // нет: спад начинается ровно там, где закончился бросок.
        let phases = [POWER_SLAM_PHASE, POWER_FALL_END, 1.0];
        for pair in phases.windows(2) {
            assert!(
                pair[0] < pair[1],
                "фазы анимации идут не по возрастанию: {phases:?}"
            );
        }
        assert!(
            (POWER_FALL_END - POWER_SLAM_PHASE - POWER_SLAM_PHASE).abs() < 1e-6,
            "спад должен быть таким же по длительности, как бросок"
        );
        // Обе анимации одинаковы по длительности: прибор гаснет с той же
        // скоростью, с какой загорается.
        let durations = [POWER_OFF_SECS, POWER_ON_SECS];
        assert!(
            durations[0] <= durations[1],
            "выключение должно быть не медленнее включения: {durations:?}"
        );
        assert!((POWER_OFF_SECS - POWER_ON_SECS).abs() < 1e-6);
    }

    #[test]
    fn shutdown_needle_slams_then_falls() {
        // Стартовая позиция стрелки в момент выключения.
        let start = 0.35;
        // В начале выключения стрелка бросается к правому упору.
        let early = power_slam_needle(0.0, start);
        assert!((early - start).abs() < 1e-6, "early={early}");
        // К концу фазы броска стрелка уже у правого упора.
        let slammed = power_slam_needle(POWER_SLAM_PHASE, start);
        assert!((slammed - 1.0).abs() < 1e-6, "slammed={slammed}");
        // Паузы на максимуме нет: сразу после броска начинается спад, и уже на
        // первом шаге после пика стрелка уходит с упора.
        let mut previous = 1.0;
        let mut phase = POWER_SLAM_PHASE;
        while phase < POWER_FALL_END {
            let value = power_slam_needle(phase, start);
            assert!(
                value <= previous + 1e-6,
                "fall at phase {phase}: {value} > {previous}"
            );
            previous = value;
            phase += 0.005;
        }
        let just_after = power_slam_needle(POWER_SLAM_PHASE + 0.01, start);
        assert!(just_after < 0.99, "hold leak: {just_after}");
        // Спад резкий: к середине участка спада стрелка уже далеко от упора.
        let middle = power_slam_needle((POWER_SLAM_PHASE + POWER_FALL_END) / 2.0, start);
        assert!(middle < 0.85, "middle={middle}");
        // После конца анимации стрелка стоит в покое.
        assert_eq!(power_slam_needle(POWER_FALL_END, start), VU_REST);
        assert_eq!(power_slam_needle(1.0, start), VU_REST);
    }

    #[test]
    fn shutdown_spectrum_slams_then_drops() {
        // Пока идёт бросок, все ряды горят на полную.
        assert_eq!(shutdown_spectrum_rows(0.0), SPECTRUM_ROWS);
        assert_eq!(shutdown_spectrum_rows(POWER_SLAM_PHASE), SPECTRUM_ROWS);
        // Паузы на максимуме нет: сразу после броска полосы опускаются.
        let just_after = shutdown_spectrum_rows(POWER_SLAM_PHASE + 0.02);
        assert!(just_after < SPECTRUM_ROWS, "hold leak: {just_after}");
        // Спад монотонный, без «залипания» на максимуме.
        let mut previous = SPECTRUM_ROWS;
        let mut phase = POWER_SLAM_PHASE;
        while phase < POWER_FALL_END {
            let rows = shutdown_spectrum_rows(phase);
            assert!(
                rows <= previous,
                "rows at phase {phase}: {rows} > {previous}"
            );
            previous = rows;
            phase += 0.005;
        }
        // К концу анимации спектр полностью гаснет.
        assert_eq!(shutdown_spectrum_rows(POWER_FALL_END), 0);
        assert_eq!(shutdown_spectrum_rows(1.0), 0);
    }

    #[test]
    fn boot_spectrum_slams_and_falls_to_bottom_row() {
        // С первого кадра включения виден нижний ряд — «затравка» прибора.
        assert_eq!(boot_spectrum_rows(0.0), 1);
        assert_eq!(boot_spectrum_rows(-1.0), 1);
        // К концу фазы броска горят все восемь рядов, включая верхний.
        assert_eq!(boot_spectrum_rows(POWER_SLAM_PHASE), SPECTRUM_ROWS);
        // Подъём монотонен и доходит до верхнего ряда.
        let mut previous = 0;
        let mut step = 0;
        while step <= 8 {
            let phase = step as f32 / 100.0;
            let rows = boot_spectrum_rows(phase);
            assert!(rows >= previous, "phase {phase}: {rows} < {previous}");
            assert!(rows <= SPECTRUM_ROWS, "phase {phase}: {rows}");
            previous = rows;
            step += 1;
        }
        // Паузы на максимуме нет: сразу после броска полосы опускаются.
        let just_after = boot_spectrum_rows(POWER_SLAM_PHASE + 0.02);
        assert!(just_after < SPECTRUM_ROWS, "hold leak: {just_after}");
        // Затухание идёт до нижнего ряда и не гаснет в ноль.
        let mut previous = SPECTRUM_ROWS;
        let mut phase = POWER_SLAM_PHASE;
        while phase < POWER_FALL_END {
            let rows = boot_spectrum_rows(phase);
            assert!(
                rows <= previous && rows >= 1,
                "phase {phase}: {rows} (previous {previous})"
            );
            previous = rows;
            phase += 0.005;
        }
        assert_eq!(boot_spectrum_rows(POWER_FALL_END), 1);
        assert_eq!(boot_spectrum_rows(1.0), 1);
    }

    #[test]
    fn boot_needle_and_spectrum_move_together() {
        // Стрелки и столбцы эквалайзера идут по одним и тем же фазам:
        // одновременно вскидываются и сразу, без паузы, одновременно затухают
        // (спектр — до нижнего ряда, стрелки — в покой).
        let needle = |phase: f32| power_slam_needle(phase, VU_REST);
        assert!((needle(0.0) - VU_REST).abs() < 1e-6);
        assert_eq!(boot_spectrum_rows(0.0), 1);
        assert!((needle(POWER_SLAM_PHASE) - 1.0).abs() < 1e-6);
        assert_eq!(boot_spectrum_rows(POWER_SLAM_PHASE), SPECTRUM_ROWS);
        assert!((needle(POWER_SLAM_PHASE / 2.0) - 0.5).abs() > 0.1);
        assert!(boot_spectrum_rows(POWER_SLAM_PHASE / 2.0) > 1);
        // Пик — единственная точка максимума: обе системы уходят с него сразу.
        assert!(needle(POWER_SLAM_PHASE + 0.01) < 0.99);
        // Рядов всего восемь, поэтому верхний ряд гаснет не мгновенно, а через
        // 1/8 участка спада — квант высоты полосы.
        let row_step = (POWER_FALL_END - POWER_SLAM_PHASE) / SPECTRUM_ROWS as f32;
        assert!(
            boot_spectrum_rows(POWER_SLAM_PHASE + row_step) < SPECTRUM_ROWS,
            "верхний ряд не погас за один квант спада"
        );
        // Конец затухания: стрелки в покое, спектр на нижнем ряду.
        assert!((needle(POWER_FALL_END) - VU_REST).abs() < 1e-6);
        assert_eq!(boot_spectrum_rows(POWER_FALL_END), 1);
    }

    /// Папка спрайтов главного окна.
    fn main_window_sprites() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/sprites/main_window")
    }

    /// Куда попадёт видимая часть PNG, если нарисовать спрайт в `rect`.
    ///
    /// Повторяет ровно ту геометрию, которой пользуется рендер
    /// ([`content_quad`]): видимая часть встаёт 1:1 со сдвигом на прозрачное
    /// поле полотна. Размер полотна PNG на результат не влияет.
    fn landed_content(rect: [f32; 4], name: &str) -> [f32; 4] {
        let path = main_window_sprites().join(format!("{name}.png"));
        let image = image::open(&path)
            .unwrap_or_else(|error| panic!("open {}: {error}", path.display()))
            .to_rgba8();
        let content = alpha_bounding_box(&image)
            .unwrap_or_else(|| panic!("{name}: спрайт без непрозрачных пикселей"));
        let (quad, _) = content_quad(rect, [image.width(), image.height()], content)
            .unwrap_or_else(|| panic!("{name}: пустая видимая часть"));
        quad
    }

    /// Все части обоих VU-приборов: (роль, draw-rect, имя спрайта).
    fn vu_parts(vu: &VuSpec) -> [(&'static str, [f32; 4], &'static str); 5] {
        [
            ("dial", vu.dial, vu.dial_name),
            ("dial_off", vu.dial_off, vu.dial_off_name),
            ("needle", vu.needle, vu.needle_name),
            ("mechanism", vu.mechanism, vu.mechanism_name),
            ("mechanism_off", vu.mechanism_off, vu.mechanism_off_name),
        ]
    }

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

    /// Размер полотна PNG спрайта главного окна.
    fn sprite_canvas(name: &str) -> (u32, u32) {
        let path = main_window_sprites().join(format!("{name}.png"));
        image::image_dimensions(&path)
            .unwrap_or_else(|error| panic!("size of {}: {error}", path.display()))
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

    /// Папка спрайтов «Ноты-202».
    fn nota_sprites() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/sprites/nota_202")
    }

    #[test]
    fn nota_sprites_match_their_draw_rects() {
        // Полотно каждого PNG — это bbox слоя PSD после обрезки полей.
        // Если PSD пересобрали, а прямоугольник в коде забыли, спрайт уедет
        // или растянется; тест ловит это до запуска приложения.
        let dir = nota_sprites();
        let mut checked: Vec<(&str, [f32; 4])> = vec![
            ("nota_reel_left", NOTA_REEL_LEFT),
            ("nota_reel_right", NOTA_REEL_RIGHT),
            ("nota_tape_left", NOTA_TAPE_LEFT),
            ("nota_tape_right", NOTA_TAPE_RIGHT),
            ("nota_spool_left", NOTA_SPOOL_LEFT),
            ("nota_spool_right", NOTA_SPOOL_RIGHT),
            ("nota_spool_axis_left", NOTA_SPOOL_AXIS_LEFT),
            ("nota_spool_axis_right", NOTA_SPOOL_AXIS_RIGHT),
            ("nota_vu_dial_left", NOTA_VU_LEFT),
            ("nota_vu_dial_right", NOTA_VU_RIGHT),
            ("nota_needle_left", NOTA_NEEDLE_LEFT),
            ("nota_needle_right", NOTA_NEEDLE_RIGHT),
            ("nota_mechanism_left", NOTA_MECHANISM_LEFT),
            ("nota_mechanism_right", NOTA_MECHANISM_RIGHT),
            ("nota_on_effect", NOTA_ON_EFFECT),
            ("nota_on_mechanism", NOTA_ON_MECHANISM),
            ("nota_light_on", NOTA_LIGHT_ON),
            ("nota_counter_frame", NOTA_COUNTER_FRAME),
        ];
        for (name, rect, _) in NOTA_COUNTER_STRIPS {
            checked.push((name, rect));
        }
        for (name, rect) in NOTA_COUNTER_PINS {
            checked.push((name, rect));
        }
        for button in &NOTA_BUTTONS {
            for name in [button.normal, button.hover, button.pressed] {
                checked.push((name, button.rect));
            }
        }
        for knob in &NOTA_KNOBS {
            checked.push((knob.sprite, knob.rect));
        }
        for (name, rect) in checked {
            let path = dir.join(format!("{name}.png"));
            let image = image::open(&path)
                .unwrap_or_else(|error| panic!("open {}: {error}", path.display()))
                .to_rgba8();
            assert_eq!(
                (image.width() as f32, image.height() as f32),
                (rect[2], rect[3]),
                "{name}: полотно PNG не совпадает с draw-rect {rect:?} — \
                 обновите таблицу (`python tools/export_nota_window.py --table-only`)"
            );
        }
    }

    #[test]
    fn nota_knob_angle_starts_at_the_psd_zero_and_reaches_the_scale_end() {
        // «0» в PSD — нулевой поворот: спрайт рисуется ровно как в макете.
        assert_eq!(nota_knob_angle(0.0), 0.0);
        // Полный ход доходит до края шкалы «7».
        assert!((nota_knob_angle(1.0) - NOTA_KNOB_SWEEP).abs() < 1e-6);
        assert!((nota_knob_angle(0.5) - NOTA_KNOB_SWEEP * 0.5).abs() < 1e-6);
        assert!(nota_knob_angle(0.25) < nota_knob_angle(0.75));
        // Уровень вне диапазона не выводит метку за шкалу.
        assert_eq!(nota_knob_angle(-1.0), 0.0);
        assert_eq!(nota_knob_angle(2.0), NOTA_KNOB_SWEEP);
        // 220° — путь метки по напечатанной дуге: «0» (вниз-влево) → влево →
        // вверх → «7» (вправо).
        let sweep_deg = NOTA_KNOB_SWEEP.to_degrees();
        assert!((sweep_deg - 220.0).abs() < 1e-3, "sweep = {sweep_deg}");
    }

    #[test]
    fn nota_knob_drag_follows_vertical_mouse() {
        // Вверх — громче: полный ход укладывается в NOTA_KNOB_DRAG_SPAN.
        assert!((nota_knob_drag_level(0.0, NOTA_KNOB_DRAG_SPAN * 0.5) - 0.5).abs() < 1e-6);
        assert_eq!(nota_knob_drag_level(0.0, NOTA_KNOB_DRAG_SPAN), 1.0);
        // Вниз — тише, ниже нуля ручка упирается.
        assert_eq!(nota_knob_drag_level(0.0, -10.0), 0.0);
        // Отсчёт от уровня в момент захвата: ручка не «прыгает» под курсором.
        assert!((nota_knob_drag_level(0.6, -NOTA_KNOB_DRAG_SPAN * 0.25) - 0.35).abs() < 1e-6);
        assert_eq!(nota_knob_drag_level(0.9, 1_000.0), 1.0);
    }

    #[test]
    fn nota_knob_rects_sit_on_the_panel_and_miss_the_buttons() {
        let design = WindowKind::Nota.design_size();
        for knob in &NOTA_KNOBS {
            assert!(knob.rect[0] >= 0.0 && knob.rect[1] >= 0.0);
            assert!(
                knob.rect[0] + knob.rect[2] <= design[0]
                    && knob.rect[1] + knob.rect[3] <= design[1],
                "{} выходит за полотно окна",
                knob.sprite
            );
            for button in &NOTA_BUTTONS {
                let (a, b) = (knob.rect, button.rect);
                let overlap = a[0] < b[0] + b[2]
                    && b[0] < a[0] + a[2]
                    && a[1] < b[1] + b[3]
                    && b[1] < a[1] + a[3];
                assert!(
                    !overlap,
                    "{} перекрывает кнопку {} — клик попадёт не туда",
                    knob.sprite, button.normal
                );
            }
        }
    }

    #[test]
    fn nota_knob_levels_are_stored_per_channel() {
        let mut nota = NotaState::new();
        // Уровни воспроизведения по умолчанию полные: аудиодвижок один на все
        // окна, и нулевой уровень в мини-режиме заглушил бы и главное окно.
        assert_eq!(nota.play_levels, [1.0, 1.0]);
        // Индексы 2 и 3 — «СПРОИЗВЕДЕНИЕ» каналов I и II.
        nota.set_knob_level(2, 0.25);
        assert_eq!(nota.play_levels, [0.25, 1.0]);
        nota.set_knob_level(3, 0.5);
        assert_eq!(nota.play_levels, [0.25, 0.5]);
        // Индексы 0 и 1 — «ЗАПИСЬ»: она двигает только свои ручки.
        nota.set_knob_level(0, 0.75);
        assert_eq!(nota.record_levels, [0.75, 1.0]);
        assert_eq!(nota.play_levels, [0.25, 0.5]);
        assert_eq!(nota.knob_level(0), 0.75);
        assert_eq!(nota.knob_level(3), 0.5);
        // Уровень зажат в 0..1.
        nota.set_knob_level(2, -2.0);
        assert_eq!(nota.play_levels[0], 0.0);
        nota.set_knob_level(2, 5.0);
        assert_eq!(nota.play_levels[0], 1.0);
    }

    #[test]
    fn nota_logo_hit_area_covers_the_badge_only() {
        // Внутри таблички «НОТА».
        assert!(point_in_rect(NOTA_LOGO_RECT, [1200.0, 1670.0]));
        // Транспортные клавиши слева и катушка справа не должны возвращать
        // в главное окно.
        assert!(!point_in_rect(NOTA_LOGO_RECT, [600.0, 1700.0]));
        assert!(!point_in_rect(NOTA_LOGO_RECT, [2100.0, 1660.0]));
        assert!(
            NOTA_LOGO_RECT[0] + NOTA_LOGO_RECT[2] <= WindowKind::Nota.design_size()[0]
                && NOTA_LOGO_RECT[1] + NOTA_LOGO_RECT[3] <= WindowKind::Nota.design_size()[1]
        );
    }

    #[test]
    fn nota_transport_is_latched_and_switches_with_stop_sound() {
        let mut nota = NotaState::new();

        // Свободная клавиша нажимается со звуком pressed.mp3.
        let play = nota_apply(&mut nota, ButtonAction::NotaPlay);
        assert_eq!(play.status.transport, NotaTransport::Play);
        assert!(play.pressed && !play.stop && play.changed);

        // Повторное нажатие активной клавиши ничего не делает и молчит.
        let again = nota_apply(&mut nota, ButtonAction::NotaPlay);
        assert_eq!(again.status.transport, NotaTransport::Play);
        assert!(!again.pressed && !again.stop && !again.changed);

        // Переключение на другую клавишу — только stop.mp3.
        let next = nota_apply(&mut nota, ButtonAction::NotaNext);
        assert_eq!(next.status.transport, NotaTransport::Next);
        assert!(!next.pressed && next.stop && next.changed);

        // Stop снимает защёлку и щёлкает stop.mp3.
        let stop = nota_apply(&mut nota, ButtonAction::NotaStop);
        assert_eq!(stop.status.transport, NotaTransport::None);
        assert!(!stop.pressed && stop.stop && stop.changed);

        // Stop без активных клавиш всё равно щёлкает stop.mp3.
        let idle_stop = nota_apply(&mut nota, ButtonAction::NotaStop);
        assert!(idle_stop.stop && !idle_stop.changed);
    }

    #[test]
    fn nota_record_is_independent_and_stop_releases_it() {
        let mut nota = NotaState::new();
        let record = nota_apply(&mut nota, ButtonAction::NotaRecord);
        assert!(record.status.record && record.pressed);

        // Запись не мешает транспорту и не снимается его переключением.
        let play = nota_apply(&mut nota, ButtonAction::NotaPlay);
        assert_eq!(play.status.transport, NotaTransport::Play);
        assert!(play.status.record);

        let stop = nota_apply(&mut nota, ButtonAction::NotaStop);
        assert!(!stop.status.record && stop.status.transport == NotaTransport::None);
        assert!(stop.stop);
    }

    #[test]
    fn nota_pause_does_not_release_play() {
        let mut nota = NotaState::new();
        nota_apply(&mut nota, ButtonAction::NotaPlay);

        let paused = nota_apply(&mut nota, ButtonAction::NotaPause);
        assert!(paused.status.paused);
        assert_eq!(paused.status.transport, NotaTransport::Play);
        assert!(paused.pressed);

        let resumed = nota_apply(&mut nota, ButtonAction::NotaPause);
        assert!(!resumed.status.paused);
        assert_eq!(resumed.status.transport, NotaTransport::Play);
        assert!(resumed.pressed);
    }

    #[test]
    fn nota_small_keys_only_click() {
        let mut nota = NotaState::new();
        nota_apply(&mut nota, ButtonAction::NotaPlay);
        let before = nota.status();

        for key in [
            NotaKey::OneFour,
            NotaKey::ThreeTwo,
            NotaKey::ZeroZero,
            NotaKey::One,
            NotaKey::Two,
            NotaKey::Three,
            NotaKey::Four,
        ] {
            let press = nota_apply(&mut nota, ButtonAction::NotaKey(key));
            assert!(press.power, "{key:?}: должен щёлкать pressed_on.mp3");
            assert!(!press.pressed && !press.stop, "{key:?}: лишний звук");
            assert!(!press.changed, "{key:?}: защёлки не должны меняться");
            assert_eq!(press.status, before, "{key:?}: состояние изменилось");
        }
    }

    #[test]
    fn nota_power_off_keeps_mechanics_clicking() {
        let mut nota = NotaState::new();
        // Прибор включён: дальше сеть выключается клавишей «СЕТЬ».
        nota.power_on = true;
        nota_apply(&mut nota, ButtonAction::NotaPlay);

        let off = nota_apply(&mut nota, ButtonAction::NotaPower);
        assert!(off.power && off.changed && !off.status.power_on);
        // Механические защёлки остаются нажатыми.
        assert_eq!(off.status.transport, NotaTransport::Play);

        // Клавиши — механика: без питания они всё равно щёлкают и
        // переключают защёлки, обесточены только звук и мотор.
        let stop = nota_apply(&mut nota, ButtonAction::NotaStop);
        assert!(stop.stop && stop.changed);
        assert_eq!(stop.status.transport, NotaTransport::None);

        let next = nota_apply(&mut nota, ButtonAction::NotaNext);
        assert!(next.pressed && next.changed);
        assert_eq!(next.status.transport, NotaTransport::Next);

        let pause = nota_apply(&mut nota, ButtonAction::NotaPause);
        assert!(pause.pressed && pause.changed);
        assert!(pause.status.paused);

        let speed = nota_apply(&mut nota, ButtonAction::NotaSpeed9);
        assert!(speed.stop && speed.pressed && speed.changed);
        assert!(!speed.status.speed_19);

        let record = nota_apply(&mut nota, ButtonAction::NotaRecord);
        assert!(record.pressed && record.changed);
        assert!(record.status.record);

        // Включение питания ничего не сбрасывает: защёлки остаются как есть.
        let on = nota_apply(&mut nota, ButtonAction::NotaPower);
        assert!(on.power && on.changed && on.status.power_on);
        assert_eq!(on.status.transport, NotaTransport::Next);
        assert!(on.status.record && on.status.paused && !on.status.speed_19);
    }

    #[test]
    fn nota_mechanism_sprite_follows_play_latch() {
        let mut nota = NotaState::new();
        assert!(
            !nota_mechanism_lifted(&nota),
            "свободные защёлки: механизм опущен"
        );

        // Play поднимает механизм и держит его на паузе: клавиша не отпущена.
        nota_apply(&mut nota, ButtonAction::NotaPlay);
        assert!(nota_mechanism_lifted(&nota), "Play: механизм поднят");
        nota_apply(&mut nota, ButtonAction::NotaPause);
        assert_eq!(nota.transport, NotaTransport::Play);
        assert!(
            nota_mechanism_lifted(&nota),
            "пауза не отпускает клавишу Play"
        );
        nota_apply(&mut nota, ButtonAction::NotaPause);

        // Перемотка работает с отведённой от головок лентой.
        nota_apply(&mut nota, ButtonAction::NotaNext);
        assert_eq!(nota.transport, NotaTransport::Next);
        assert!(!nota_mechanism_lifted(&nota), "FF: механизм опущен");
        nota_apply(&mut nota, ButtonAction::NotaPrev);
        assert!(!nota_mechanism_lifted(&nota), "Rewind: механизм опущен");

        // Stop — единственная клавиша, которая снимает Play и опускает механизм.
        nota_apply(&mut nota, ButtonAction::NotaStop);
        assert_eq!(nota.transport, NotaTransport::None);
        assert!(!nota_mechanism_lifted(&nota), "Stop: механизм опущен");

        // Питание на механизм не влияет вообще.
        nota_apply(&mut nota, ButtonAction::NotaPlay);
        nota.power_on = true;
        nota_apply(&mut nota, ButtonAction::NotaPower);
        assert!(!nota.power_on);
        assert!(
            nota_mechanism_lifted(&nota),
            "механизм работает и без питания"
        );
    }

    #[test]
    fn nota_reels_settle_with_inertia_after_stop() {
        let mut nota = NotaState::new();
        nota.power_on = true;
        nota.transport = NotaTransport::Next;
        // Двадцать шагов на период: кивок ускорен в пять раз (0,1 с), и
        // прежний кадр 30 мс проскочил бы его за три шага.
        let dt = NOTA_WOBBLE_PERIOD / 20.0;
        assert!(nota_advance_reels(&mut nota, dt));

        // Остановка: кивок заводится в том же кадре, что и Stop, — пустого
        // тика между остановкой и инерцией нет.
        nota.transport = NotaTransport::None;
        let half_turn = TAU / 2.0;
        let mut prev = nota.angle_left;
        assert!(nota_advance_reels(&mut nota, dt));
        let kick = (nota.angle_left - prev + half_turn).rem_euclid(TAU) - half_turn;
        // Первый выброс — против хода ленты (прямой ход идёт в минус, значит
        // кивок уводит катушку в плюс) и виден уже на кадре остановки.
        assert!(kick > 0.0, "wobble must start on the stop frame: {kick}");
        assert!(nota.wobble_time > 0.0 && nota.wobble_time <= NOTA_WOBBLE_PERIOD);
        prev = nota.angle_left;

        // Крутим кивок, пока он не доигран: приращения первой половины
        // периода идут против хода ленты, второй — по ходу.
        let (mut first_kick, mut second_kick) = (kick, 0.0f32);
        let (mut first_seen, mut second_seen) = (true, false);
        while nota.wobble_time < NOTA_WOBBLE_PERIOD {
            let from = nota.wobble_time;
            assert!(nota_advance_reels(&mut nota, dt));
            // Приращение с учётом перехода угла через TAU.
            let delta = (nota.angle_left - prev + half_turn).rem_euclid(TAU) - half_turn;
            if from < NOTA_WOBBLE_PERIOD * 0.5 {
                first_kick += delta.abs();
                first_seen |= delta > 0.0;
            } else {
                second_kick += delta.abs();
                second_seen |= delta < 0.0;
            }
            prev = nota.angle_left;
        }
        // Первый выброс — против хода ленты (прямой ход идёт в минус,
        // значит кивок уводит катушку в плюс).
        assert!(first_seen, "first kick must go against the tape");
        // Второй — в сторону ленты, и он тоже виден.
        assert!(second_seen, "second kick must follow the tape");

        // Оба выброса микроскопические: заметно меньше градуса дуги катушки
        // на глаз, но больше шума округления. Второй слабее первого.
        assert!(first_kick > 0.004 && first_kick < 2.0 * NOTA_WOBBLE_MAX);
        assert!(second_kick > 0.001 && second_kick < first_kick);

        // Ускорение ровно пятикратное: период 0,1 с вместо 0,5 с.
        assert!((NOTA_WOBBLE_SPEEDUP - 5.0).abs() < 1e-6);
        assert!((NOTA_WOBBLE_PERIOD - 0.1).abs() < 1e-6);

        // Конечная остановка: кивок доигран и катушки больше не двигаются.
        assert!(!nota_advance_reels(&mut nota, dt));
        assert!(!nota_advance_reels(&mut nota, dt));
    }

    #[test]
    fn nota_reels_turn_one_way_and_take_up_is_faster() {
        let mut nota = NotaState::new();
        nota.power_on = true;
        nota.transport = NotaTransport::Play;
        assert!(nota_advance_reels(&mut nota, 0.1));
        assert!(
            nota.angle_left < 0.0,
            "play: left reel turns counter-clockwise"
        );
        assert!(
            nota.angle_right < 0.0,
            "play: both reels turn the same way — лента идёт в одну сторону"
        );
        assert!(
            (nota.angle_right.abs() - nota.angle_left.abs() * 4.0).abs() < 1e-4,
            "play: take-up right reel must be four times as fast"
        );

        // Rewind зеркален: обе катушки меняют направление, быстрее левая.
        // Шаг меньше, чтобы быстрая левая катушка не успела уйти за полный
        // оборот: иначе сравнение углов потеряет смысл.
        nota.angle_left = 0.0;
        nota.angle_right = 0.0;
        nota.transport = NotaTransport::Prev;
        assert!(nota_advance_reels(&mut nota, 0.05));
        assert!(nota.angle_left > 0.0, "rewind: left reel turns clockwise");
        assert!(nota.angle_right > 0.0, "rewind: both reels turn clockwise");
        assert!(
            (nota.angle_left.abs() - nota.angle_right.abs() * 2.0).abs() < 1e-4,
            "rewind: take-up left reel must be twice as fast"
        );
        // Перемотка в двадцать один раз быстрее воспроизведения (было 30 —
        // скорость снижена на 30%, чтобы вращение читалось глазом) — у каждой
        // катушки своя кратность к её же скорости Play.
        nota.angle_left = 0.0;
        nota.angle_right = 0.0;
        nota.transport = NotaTransport::Play;
        nota_advance_reels(&mut nota, 0.1);
        let play_left = nota.angle_left.abs();
        let play_right = nota.angle_right.abs();
        nota.angle_left = 0.0;
        nota.angle_right = 0.0;
        nota.transport = NotaTransport::Next;
        assert!(nota_advance_reels(&mut nota, 0.1));
        assert!(nota.angle_left < 0.0 && nota.angle_right < 0.0);
        // Угол накапливается по модулю TAU: на перемотке правая катушка
        // успевает сделать больше полного оборота за один шаг.
        let expected_right = (play_right * NOTA_WIND_FACTOR) % TAU;
        let expected_left = (play_left * NOTA_WIND_FACTOR) % TAU;
        assert!(
            (nota.angle_right.abs() - expected_right).abs() < 1e-4
                && (nota.angle_left.abs() - expected_left).abs() < 1e-4,
            "ff: each reel winds NOTA_WIND_FACTOR times faster than its own play spin"
        );
        assert!((NOTA_WIND_FACTOR - 21.0).abs() < 1e-6);

        // Пауза останавливает только Play: катушка не крутится дальше, а
        // сразу отдаётся инерционному кивку — пустого кадра нет.
        nota.transport = NotaTransport::Play;
        nota.paused = true;
        assert!(nota_advance_reels(&mut nota, 0.1));
        assert_eq!((nota.spin_left, nota.spin_right), (0.0, 0.0));

        nota.transport = NotaTransport::Next;
        assert!(nota_advance_reels(&mut nota, 0.1));

        // Выключенное питание останавливает всё.
        nota.power_on = false;
        assert!(!nota_advance_reels(&mut nota, 0.1));
    }

    #[test]
    fn nota_counter_digits_wrap_like_a_mechanical_counter() {
        assert_eq!(nota_counter_digits(0.0), [0, 0, 0]);
        // Дробная часть — это недокрученная лента, цифра берётся по полу.
        assert_eq!(nota_counter_digits(7.99), [0, 0, 7]);
        assert_eq!(nota_counter_digits(42.0), [0, 4, 2]);
        assert_eq!(nota_counter_digits(999.9), [9, 9, 9]);
        // После 999 идёт 000, назад через ноль — 999.
        assert_eq!(nota_counter_digits(1000.0), [0, 0, 0]);
        assert_eq!(nota_counter_digits(-1.0), [9, 9, 9]);
    }

    #[test]
    fn nota_counter_offset_uses_the_scanned_digit_pitches() {
        // В PSD в окне стоит «0»: смещение ноль.
        assert_eq!(nota_counter_offset(0.0), 0.0);
        // Шаг к следующей цифре — не 48,2, а реальное расстояние между её
        // центром и центром нуля на отсканированной ленте.
        let to_one = -(NOTA_COUNTER_DIGIT_Y[1] - NOTA_COUNTER_DIGIT_Y[0]);
        assert_eq!(nota_counter_offset(1.0), to_one);
        let to_nine = -(NOTA_COUNTER_DIGIT_Y[9] - NOTA_COUNTER_DIGIT_Y[0]);
        assert_eq!(nota_counter_offset(9.0), to_nine);
        // Переход 9→0 идёт через длину ленты 482 px, а не через 48,2.
        let mid_wrap = -((NOTA_COUNTER_DIGIT_Y[9] + NOTA_COUNTER_LOOP + NOTA_COUNTER_DIGIT_Y[0])
            * 0.5
            - NOTA_COUNTER_DIGIT_Y[0]);
        assert!((nota_counter_offset(9.5) - mid_wrap).abs() < 1e-4);
        // Полный цикл и отрицательное положение зациклены.
        assert_eq!(nota_counter_offset(10.0), 0.0);
        assert_eq!(nota_counter_offset(-1.0), nota_counter_offset(9.0));
        for step in 0..100 {
            let offset = nota_counter_offset(step as f32 * 0.1);
            assert!(
                (-NOTA_COUNTER_LOOP - 1e-4..=1e-4).contains(&offset),
                "offset {offset} вне цикла ленты"
            );
        }
    }

    #[test]
    fn nota_counter_rolls_with_the_tape_direction_and_resets() {
        let mut nota = NotaState::new();
        nota.power_on = true;
        nota.transport = NotaTransport::Play;
        assert!(nota_advance_reels(&mut nota, 0.5));
        let forward = nota.counter;
        // Play 19: правая катушка делает 4,4 рад/с, один оборот — одна цифра.
        assert!(
            (forward - 2.2 / TAU).abs() < 1e-3,
            "play counter = {forward}"
        );

        // Rewind крутит ленту назад: счётчик уменьшается. Шаг короткий,
        // чтобы не уйти через ноль и не проверить заодно зацикливание.
        nota.transport = NotaTransport::Prev;
        assert!(nota_advance_reels(&mut nota, 0.02));
        assert!(nota.counter < forward, "rewind = {}", nota.counter);

        // Пауза останавливает Play: счётчик стоит, хотя катушки ещё
        // доигрывают кивок — он в счётчик не попадает.
        nota.transport = NotaTransport::Play;
        nota.paused = true;
        let paused = nota.counter;
        assert!(nota_advance_reels(&mut nota, 0.5));
        assert_eq!((nota.spin_left, nota.spin_right), (0.0, 0.0));
        assert_eq!(nota.counter, paused);
        nota.paused = false;
        nota.power_on = false;
        assert!(!nota_advance_reels(&mut nota, 0.5));
        assert_eq!(nota.counter, paused);

        // Сброс — механическая кнопка: счётчик в ноль, щелчок есть, защёлки
        // не меняются (аудио пересинхронизировать не нужно).
        nota.power_on = true;
        nota.counter = 123.4;
        let press = nota_apply(&mut nota, ButtonAction::NotaCounterReset);
        assert_eq!(nota.counter, 0.0);
        assert!(press.pressed);
        assert!(!press.changed);
    }

    #[test]
    fn nota_latches_follow_the_running_player() {
        // Музыка играет из главного окна — вход в мини-режим защёлкивает Play.
        let mut nota = NotaState::new();
        assert_eq!(nota.transport, NotaTransport::None);
        assert!(nota_sync_latches(&mut nota, PlaybackState::Playing));
        assert_eq!(nota.transport, NotaTransport::Play);
        assert!(!nota.paused);
        // Питание — за приложением: магнитофон включает ту же сеть, что и
        // главное окно, и синхронизация защёлок её не трогает.
        assert!(!nota.power_on, "синхронизация не включает питание");

        // Повторная синхронизация ничего не меняет: спрайты не пересобираются.
        assert!(!nota_sync_latches(&mut nota, PlaybackState::Playing));

        // Плеер на паузе — Play остаётся защёлкнутым, пауза повторяет плеер.
        assert!(nota_sync_latches(&mut nota, PlaybackState::Paused));
        assert_eq!(nota.transport, NotaTransport::Play);
        assert!(nota.paused);

        // Остановка снимает защёлку Play, катушки встают.
        assert!(nota_sync_latches(&mut nota, PlaybackState::Stopped));
        assert_eq!(nota.transport, NotaTransport::None);
        assert!(!nota.paused);

        // Стоящий плеер не защёлкивает механику: катушки ждут клавиши Play.
        let mut idle = NotaState::new();
        assert!(!nota_sync_latches(&mut idle, PlaybackState::Stopped));
        assert_eq!(idle.transport, NotaTransport::None);

        // Пауза плеера без защёлок — это всё ещё нажатый Play с паузой.
        let mut paused = NotaState::new();
        assert!(nota_sync_latches(&mut paused, PlaybackState::Paused));
        assert_eq!(paused.transport, NotaTransport::Play);
        assert!(paused.paused);

        // Перемотку синхронизация не трогает: её ведёт приложение.
        let mut rewind = NotaState::new();
        rewind.transport = NotaTransport::Next;
        assert!(!nota_sync_latches(&mut rewind, PlaybackState::Stopped));
        assert_eq!(rewind.transport, NotaTransport::Next);
    }

    #[test]
    fn nota_power_is_the_same_mains_switch() {
        // Магнитофон сам по себе обесточен: окно открывается при выключенном
        // приборе, а питание выставляет приложение по главному окну.
        let mut nota = NotaState::new();
        assert!(!nota.power_on);

        // Защёлки живут отдельно от питания: лента на головках при выключенной
        // сети не крутится, но клавиши остаются нажатыми.
        nota_apply(&mut nota, ButtonAction::NotaPlay);
        assert!(!nota.power_on);
        assert!(!nota_advance_reels(&mut nota, 0.1));

        // Сеть включили — катушки пошли, на паузе снова стоят: пауза сразу
        // отдаёт их инерции, пустого кадра простоя нет.
        nota.power_on = true;
        assert!(nota_advance_reels(&mut nota, 0.1));
        nota.paused = true;
        assert!(nota_advance_reels(&mut nota, 0.1));
        assert_eq!((nota.spin_left, nota.spin_right), (0.0, 0.0));
        // Кивок доигран — катушки окончательно встали.
        assert!(!nota_advance_reels(&mut nota, NOTA_WOBBLE_PERIOD));
    }

    #[test]
    fn nota_mechanism_keeps_the_window_busy_while_reels_turn() {
        // Защёлка Play при заправленной ленте: звука может не быть, но мотор
        // крутит катушки — окно обязано просыпаться каждый тик.
        let mut nota = NotaState::new();
        nota.transport = NotaTransport::Play;
        assert!(!nota_mechanism_moving(&nota));

        nota.power_on = true;
        assert!(nota_mechanism_moving(&nota));

        // Пауза останавливает Play, но не перемотку.
        nota.paused = true;
        assert!(!nota_mechanism_moving(&nota));
        nota.transport = NotaTransport::Next;
        assert!(nota_mechanism_moving(&nota));

        // После Stop катушки доигрывают инерционный кивок.
        nota.transport = NotaTransport::None;
        nota.paused = false;
        nota.wobble_time = 0.0;
        assert!(nota_mechanism_moving(&nota));
        nota.wobble_time = NOTA_WOBBLE_PERIOD;
        assert!(!nota_mechanism_moving(&nota));

        // Без катушек окно тоже просыпается: прижимные шайбы остаются на
        // приборе, и мотор гонит их винты вхолостую.
        nota.has_tracks = false;
        nota.transport = NotaTransport::Next;
        assert!(nota_mechanism_moving(&nota));
    }

    #[test]
    fn nota_without_tape_turns_the_spindles_but_not_the_counter() {
        // Пустой плейлист — магнитофон без катушек: клавиша Play защёлкивается
        // и поднимает механизм, спрайты катушек и плёнки не рисуются, но оси
        // фиксаторов крутятся — мотор работает и вхолостую.
        let mut nota = NotaState::new();
        nota.has_tracks = false;
        nota.power_on = true;
        let press = nota_apply(&mut nota, ButtonAction::NotaPlay);
        assert_eq!(press.status.transport, NotaTransport::Play);
        assert!(nota_mechanism_lifted(&nota));
        assert!(nota_mechanism_moving(&nota));

        assert!(nota_advance_reels(&mut nota, 0.1));
        assert_ne!(nota.angle_left, 0.0);
        assert_ne!(nota.angle_right, 0.0);
        // Ленты нет — счётчик стоит: он считает метраж, а не обороты вала.
        assert_eq!(nota.counter, 0.0);

        // Пауза останавливает оси так же, как катушки: кивок, потом покой.
        nota.paused = true;
        assert!(nota_advance_reels(&mut nota, 0.1));
        assert_eq!((nota.spin_left, nota.spin_right), (0.0, 0.0));
        assert!(!nota_advance_reels(&mut nota, NOTA_WOBBLE_PERIOD));

        // Трек появился — лента заправлена, счётчик ожил.
        nota.paused = false;
        nota.has_tracks = true;
        assert!(nota_advance_reels(&mut nota, 0.1));
        assert_ne!(nota.counter, 0.0);
    }

    #[test]
    fn nota_silhouette_drops_reels_without_tape() {
        // Полотно «Ноты» совпадает с design-пространством пиксель в пиксель,
        // поэтому силуэт проверяется на синтетическом корпусе: строка на
        // уровне оси катушек не должна выходить за кромку, когда ленты нет.
        let height = WindowKind::Nota.design_size()[1] as u32;
        let mut image = image::RgbaImage::from_pixel(1500, height, image::Rgba([0, 0, 0, 0]));
        for y in 0..height {
            for x in 200..1400 {
                image.put_pixel(x, y, image::Rgba([120, 120, 120, 255]));
            }
        }
        let masks = nota_shape_masks(&image, &nota_sprites());
        let row = NOTA_REEL_LEFT_PIVOT[1] as isize;
        let left_of = |mask: &ShapeMask| mask.row(row).first().map(|span| span.0);
        assert_eq!(left_of(&masks.plain), Some(200));
        // Катушка свисает левее корпуса: в силуэте с лентой строка начинается
        // у левого края заметаемого ею диска.
        assert!(
            left_of(&masks.with_reels).is_some_and(|x| x < 200),
            "катушка не попала в силуэт: {:?}",
            masks.with_reels.row(row)
        );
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
            design_width: 2561,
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
}
