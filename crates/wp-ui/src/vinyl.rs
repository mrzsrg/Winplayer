//! Проигрыватель виниловых дисков: состояние, кнопки панели и геометрия слоёв.
//!
//! Все прямоугольники взяты из bbox слоёв PSD `vinyl_record_player.psd`
//! (таблица печатается `tools/export_vinyl.py --table-only`). Спрайты
//! рисуются 1:1: полотно PNG ставится в левый верхний угол прямоугольника.

use super::*;

/// Геометрия слоёв PSD (design-единицы, полотно 2338×1940).
pub(crate) const VINYL_PLATTER: [f32; 4] = [136.0, 118.0, 1636.0, 1636.0];
/// Регулятор скорости (OFF/33/45) в левом нижнем углу панели: погашенный и
/// подсвеченный варианты лежат в одном прямоугольнике. Рисуется под
/// пластинкой — её край перекрывает часть синего свечения, как в PSD.
pub(crate) const VINYL_SPEED_CONTROL: [f32; 4] = [75.0, 1274.0, 370.0, 302.0];
/// Ручка регулятора строуба (pitch) над синим свечением: слой
/// `stroboscop_control`. В PSD на ней напечатана дуга OFF…ON, поэтому ручка
/// поворачивается целиком вокруг своего центра.
pub(crate) const VINYL_STROBE_KNOB: [f32; 4] = [106.0, 1404.0, 136.0, 136.0];
/// Блик на ручке строуба (слой `блик_stroboscop_control`): веерообразное
/// отражение света на металле. Рисуется ПОВЕРХ ручки и не поворачивается —
/// при вращении ручки блик остаётся на месте, как настоящее отражение.
pub(crate) const VINYL_STROBE_KNOB_GLINT: [f32; 4] = [105.0, 1402.0, 137.0, 136.0];
pub(crate) const VINYL_DISK: [f32; 4] = [203.0, 188.0, 1500.0, 1484.0];
/// Блик на пластинке (слой `блик_disk`): кольцевое отражение света с
/// прозрачным отверстием под этикетку. Рисуется ПОВЕРХ диска и не
/// поворачивается — при вращении пластинки блик остаётся на месте.
pub(crate) const VINYL_DISK_GLINT: [f32; 4] = [203.0, 186.0, 1501.0, 1501.0];
pub(crate) const VINYL_TRACK_TITLE: [f32; 4] = [765.0, 1024.0, 386.0, 129.0];

/// Ось вращения пластинки — центр отверстия этикетки, общий для слоёв
/// `disk` и `блик_disk`. Это не центр bbox [`VINYL_DISK`]: прозрачные поля и
/// пыль в PSD смещают прямоугольник слоя, и вращение вокруг его центра давало
/// бы заметное биение пластинки относительно шпинделя и неподвижного блика.
pub(crate) const VINYL_DISK_PIVOT: [f32; 2] = [953.0, 937.5];

/// Геометрия DJ-вертушки (`vinyl_dj_player.psd`). Панель, платтер, ручки и
/// кнопки совпадают с основным «винилом»; отличаются диск, блик, ось и
/// готовый слой тонарма `tonarm_on` (широкое полотно, лежащее на пластинке).
/// Этикетка DJ-диска без площадки названия трека (`vinyl_track_title`).
pub(crate) const DJ_DISK: [f32; 4] = [251.0, 236.0, 1402.0, 1402.0];
pub(crate) const DJ_DISK_GLINT: [f32; 4] = [250.0, 236.0, 1405.0, 1404.0];
pub(crate) const DJ_DISK_PIVOT: [f32; 2] = [952.0, 937.0];
pub(crate) const DJ_TONARM_ON: [f32; 4] = [1163.0, 177.0, 1025.0, 1409.0];
/// Радиусы зоны захвата бороздок DJ-пластинки (полотно 1402×1402): кромка
/// этикетки ≈ 251 px, край диска ≈ 700 px.
pub(crate) const DJ_SCRATCH_R_INNER: f32 = 251.0;
pub(crate) const DJ_SCRATCH_R_OUTER: f32 = 700.0;

/// Принадлежит ли окно семейству «винила» (основное или DJ).
pub(crate) fn is_vinyl_kind(kind: WindowKind) -> bool {
    matches!(kind, WindowKind::Vinyl | WindowKind::VinylDj)
}

/// Ось вращения пластинки для конкретного окна семейства «винила».
pub(crate) fn vinyl_disk_pivot_for(kind: WindowKind) -> [f32; 2] {
    if kind == WindowKind::VinylDj {
        DJ_DISK_PIVOT
    } else {
        VINYL_DISK_PIVOT
    }
}

/// Прямоугольник площадки названия: только у основного «винила».
/// У DJ-вертушки площадки `vinyl_track_title` и текста на этикетке нет.
pub(crate) fn vinyl_title_rect_for(kind: WindowKind) -> Option<[f32; 4]> {
    if kind != WindowKind::Vinyl {
        return None;
    }
    let track = VINYL_TRACK_TITLE;
    let width = track[2] * 0.74;
    let center_x = vinyl_disk_pivot_for(kind)[0];
    Some([
        center_x - width * 0.5,
        track[1] + track[3] * 0.15,
        width,
        track[3] * 0.50,
    ])
}

/// Попадает ли точка в кольцо бороздок пластинки конкретного окна.
pub(crate) fn vinyl_scratch_hit_for(kind: WindowKind, point: [f32; 2]) -> bool {
    let pivot = vinyl_disk_pivot_for(kind);
    let (inner, outer) = if kind == WindowKind::VinylDj {
        (DJ_SCRATCH_R_INNER, DJ_SCRATCH_R_OUTER)
    } else {
        (VINYL_SCRATCH_R_INNER, VINYL_SCRATCH_R_OUTER)
    };
    let dx = point[0] - pivot[0];
    let dy = point[1] - pivot[1];
    let dist2 = dx * dx + dy * dy;
    (inner * inner..=outer * outer).contains(&dist2)
}

/// Угол точки относительно оси пластинки конкретного окна (рад).
pub(crate) fn vinyl_scratch_angle_for(kind: WindowKind, point: [f32; 2]) -> f32 {
    let pivot = vinyl_disk_pivot_for(kind);
    (point[1] - pivot[1]).atan2(point[0] - pivot[0])
}
pub(crate) const VINYL_SPINDLE: [f32; 4] = [928.0, 912.0, 46.0, 46.0];
pub(crate) const VINYL_MECHANISM: [f32; 4] = [1615.0, 166.0, 662.0, 697.0];
pub(crate) const VINYL_TONARM: [f32; 4] = [1659.0, 145.0, 411.0, 1653.0];
pub(crate) const VINYL_UNDER_TONARM: [f32; 4] = [1769.0, 341.0, 321.0, 253.0];
pub(crate) const VINYL_FIXATOR_OPEN: [f32; 4] = [1900.0, 734.0, 188.0, 53.0];
pub(crate) const VINYL_FIXATOR_CLOSED: [f32; 4] = [1900.0, 734.0, 97.0, 53.0];
pub(crate) const VINYL_VOLUME_THUMB: [f32; 4] = [2161.0, 1288.0, 95.0, 110.0];

/// Ось тонарма — центр блестящей шайбы на пластине `under_tonarm`.
///
/// Подгонка поворота по переработанному PSD: маска `tonarm_off`, повёрнутая
/// вокруг этой точки на [`VINYL_TONEARM_ON_ANGLE`], совпадает с маской
/// `tonarm_on` (перекрытие почти полное, расхождение — только по кромке в
/// один пиксель).
pub(crate) const VINYL_TONEARM_PIVOT: [f32; 2] = [1963.25, 507.5];

/// Угол тонарма в положении «на пластинке»: поворот, переводящий штатную
/// позу PSD (`tonarm_off`) в позу над пластинкой (`tonarm_on`).
pub(crate) const VINYL_TONEARM_ON_ANGLE: f32 = 25.35_f32.to_radians();

/// Пауза после открытия защёлки перед началом хода тонарма (с): сначала
/// защёлка открывается, и только потом рука трогается с места. На обратном
/// пути порядок обратный — защёлка закрывается после возврата руки.
pub(crate) const VINYL_FIXATOR_OPEN_DELAY: f32 = 0.2;

/// Скорость вращения пластинки: стандарт LP — 33⅓ оборота в минуту
/// (0,5556 об/с ≈ 3,49 рад/с). На этикетке в PSD тоже «33».
/// Экспортируется наружу: приложение «винила» переводит поворот диска в руке
/// (скретч) в секунды позиции по этой же скорости (см. `VinylScratch`).
pub const VINYL_DISK_SPEED: f32 = TAU * (100.0 / 3.0) / 60.0;

/// Внутренний и внешний радиусы зоны захвата бороздок пластинки — чёрной
/// области между этикеткой и краем диска («диджейский» скретч: левая кнопка
/// мыши на Windows, палец в PWA). Радиусы сняты со спрайта `vinyl_disk`
/// (полотно 1500×1484, ось ≈ 750,749.5): кромка синей этикетки ≈ 250 px,
/// край диска ≈ 713 px; спрайт рисуется 1:1, поэтому design-единицы совпадают
/// с пикселями полотна. Паритет: `VINYL_SCRATCH_R_*` в `mobile/nota/src/vinyl.ts`.
pub(crate) const VINYL_SCRATCH_R_INNER: f32 = 254.0;
pub(crate) const VINYL_SCRATCH_R_OUTER: f32 = 712.0;

/// Во сколько раз опорный диск с пластинкой ускоряется на время удержания
/// NEXT/PREV относительно штатных 33⅓. Перемотка удержанием двигает позицию
/// на `SEEK_HOLD_STEP_SECS` (1 с) за `SEEK_HOLD_REPEAT` (100 мс), то есть на
/// 10× быстрее реального времени — диск вращается с тем же множителем,
/// в направление перемотки (вперёд для NEXT, назад для PREV).
pub(crate) const VINYL_SEEK_SPEED_FACTOR: f32 = 10.0;

/// Диапазон регулировки скорости ручкой строуба: ±8 %. Это штатный диапазон
/// Technics SL-1210 MK7 (у него переключатель ±8 % / ±16 %); напечатанная
/// рядом шкала +6.4 / 3.3 / 0 / −3.3 % — контрольные строки стробоскопа.
pub(crate) const VINYL_PITCH_RANGE: f32 = 0.08;

/// Нейтральное положение ручки (0 %): середина полного хода.
pub const VINYL_PITCH_NEUTRAL: f32 = 0.5;

/// Полный угол поворота ручки от −8 % до +8 %. Ход в 240° оставляет ручку
/// читаемой и хорошо заметной на фоне панели.
pub(crate) const VINYL_PITCH_SWEEP: f32 = 240.0_f32.to_radians();

/// Сколько design-единиц мыши перекрывают весь ход ручки (−8 % … +8 %).
///
/// Как и у регуляторов «Ноты»: полный диапазон проходится одним уверенным
/// движением вверх/вниз, а отсчёт идёт от точки захвата.
pub(crate) const VINYL_PITCH_DRAG_SPAN: f32 = 400.0;

/// Скорость раскрутки мотора (1/с): пластинка выходит на 33⅓ примерно
/// за полсекунды — как у настоящего проигрывателя с инерционным маховиком.
pub(crate) const VINYL_SPIN_UP_RATE: f32 = 6.0;

/// Скорость выбега после отключения мотора (1/с): пластинка не замирает
/// на месте, а по инерции теряет обороты около трёх секунд.
pub(crate) const VINYL_SPIN_DOWN_RATE: f32 = 1.4;

/// Угловая скорость, ниже которой пластинка считается остановленной
/// (рад/с): экспоненциальный хвост обрезаем, чтобы не рисовать вхолостую.
pub(crate) const VINYL_SPIN_EPS: f32 = 0.05;

/// Ход бегунка громкости (центр бегунка, design-единицы): верх шкалы и
/// низ шкалы панели VOLUME. Верх выбран так, чтобы при максимальной
/// громкости верхний край бегунка (высота 110) совпадал с верхней границей
/// утопленной панели шкалы (y = 1145). Положение в PSD (y = 1288) теперь
/// соответствует громкости около 0,68.
pub(crate) const VINYL_VOL_TOP: f32 = 1200.0;
pub(crate) const VINYL_VOL_BOTTOM: f32 = 1635.0;

/// Зона захвата ползунка: утопленная панель шкалы с запасом по краям.
pub(crate) const VINYL_VOL_ZONE: [f32; 4] = [2139.0, 1150.0, 140.0, 560.0];

/// Цвет названия трека на тёмно-синей площадке `track_title`: светлый,
/// контрастный этикетке — как печать на новой пластинке.
pub(crate) const VINYL_TITLE_COLOR: [u8; 4] = [224, 228, 238, 255];

/// Уровень громкости по y-координате точки захвата (0..1).
pub(crate) fn vinyl_volume_level(y: f32) -> f32 {
    ((VINYL_VOL_BOTTOM - y) / (VINYL_VOL_BOTTOM - VINYL_VOL_TOP)).clamp(0.0, 1.0)
}

/// Прямоугольник бегунка при текущей громкости.
pub(crate) fn vinyl_volume_thumb_rect(volume: f32) -> [f32; 4] {
    let center =
        VINYL_VOL_TOP + (VINYL_VOL_BOTTOM - VINYL_VOL_TOP) * (1.0 - volume.clamp(0.0, 1.0));
    [
        VINYL_VOLUME_THUMB[0],
        center - VINYL_VOLUME_THUMB[3] * 0.5,
        VINYL_VOLUME_THUMB[2],
        VINYL_VOLUME_THUMB[3],
    ]
}

/// Попадает ли точка в круг опорного диска (правый клик «винил → нота»).
pub(crate) fn vinyl_platter_hit(point: [f32; 2]) -> bool {
    let center = [
        VINYL_PLATTER[0] + VINYL_PLATTER[2] * 0.5,
        VINYL_PLATTER[1] + VINYL_PLATTER[3] * 0.5,
    ];
    let radius = VINYL_PLATTER[2].max(VINYL_PLATTER[3]) * 0.5;
    let dx = point[0] - center[0];
    let dy = point[1] - center[1];
    dx * dx + dy * dy <= radius * radius
}

/// Попадает ли точка в кольцо бороздок пластинки (зона «диджейского» захвата):
/// чёрная область между этикеткой и краем диска. Паритет: `vinylScratchHit`
/// в `mobile/nota/src/vinyl.ts`.
#[cfg(test)]
pub(crate) fn vinyl_scratch_hit(point: [f32; 2]) -> bool {
    vinyl_scratch_hit_for(WindowKind::Vinyl, point)
}

/// Угол точки относительно оси пластинки (рад): отсчёт для руки во время
/// скретча — рука «берёт» пластинку под этим углом и водит её вокруг оси.
/// Паритет: `vinylScratchAngle` в `mobile/nota/src/vinyl.ts`.
#[cfg(test)]
pub(crate) fn vinyl_scratch_angle(point: [f32; 2]) -> f32 {
    vinyl_scratch_angle_for(WindowKind::Vinyl, point)
}

/// Центр пластинки: вокруг него вращаются диск, площадка названия и текст.
///
/// Ось берётся из центра отверстия этикетки ([`VINYL_DISK_PIVOT`]), а не из
/// центра bbox слоя: у переработанного PSD прозрачные поля слоя `disk`
/// несимметричны, и по bbox пластинка «била» бы при вращении.
#[cfg(test)]
pub(crate) fn vinyl_disk_pivot() -> [f32; 2] {
    VINYL_DISK_PIVOT
}

/// Центр ручки строуба: ось её поворота и точка, вокруг которой крутится
/// напечатанная шкала OFF…ON.
pub(crate) fn vinyl_strobe_knob_pivot() -> [f32; 2] {
    [
        VINYL_STROBE_KNOB[0] + VINYL_STROBE_KNOB[2] * 0.5,
        VINYL_STROBE_KNOB[1] + VINYL_STROBE_KNOB[3] * 0.5,
    ]
}

/// Множитель скорости пластинки для положения ручки `level` (0..1).
///
/// 0.5 — нейтраль (1.0×), 0 — −8 % (0.92×), 1 — +8 % (1.08×). Тот же
/// множитель уходит в аудиодвижок, поэтому звук и диск замедляются вместе.
pub(crate) fn vinyl_pitch_factor(level: f32) -> f32 {
    1.0 + (level.clamp(0.0, 1.0) - VINYL_PITCH_NEUTRAL) * 2.0 * VINYL_PITCH_RANGE
}

/// Угол поворота спрайта ручки для положения `level` (0..1).
///
/// Нейтраль совпадает с ориентацией слоя в PSD (угол 0), поэтому в исходном
/// состоянии ручка выглядит точно как в макете.
pub(crate) fn vinyl_pitch_angle(level: f32) -> f32 {
    (level.clamp(0.0, 1.0) - VINYL_PITCH_NEUTRAL) * VINYL_PITCH_SWEEP
}

/// Положение ручки после перетаскивания: `dy` — смещение мыши вверх в
/// design-единицах (ось Y направлена вниз, поэтому вверх — это `+`).
///
/// Как и у регуляторов «Ноты», отсчёт идёт от уровня в момент захвата, а не
/// шагами: иначе округление накапливалось бы и ручка «уезжала» от курсора.
pub(crate) fn vinyl_pitch_drag_level(start_level: f32, dy: f32) -> f32 {
    (start_level + dy / VINYL_PITCH_DRAG_SPAN).clamp(0.0, 1.0)
}

/// Прямоугольник надписи названия трека внутри площадки `track_title`.
///
/// Новая площадка — сегмент нижней половины этикетки: сверху широкая, книзу
/// сужается. Заголовок центрируем по оси пластинки и держим в широкой части
/// сегмента, чтобы длинная строка не вылезла за его сужающийся низ. Тот же
/// прямоугольник используют растеризация текста и поворот текстового квада
/// (надпись написана на пластинке и крутится с ней).
#[cfg(test)]
pub(crate) fn vinyl_title_rect() -> [f32; 4] {
    vinyl_title_rect_for(WindowKind::Vinyl).expect("у основного винила есть площадка названия")
}

/// Кнопки панели «винила». Функции — как в главном окне: питание,
/// предыдущий трек, play/pause, следующий и stop (со сбросом в конец).
pub(crate) const VINYL_BUTTONS: [ButtonSpec; 5] = [
    ButtonSpec {
        rect: [62.0, 1638.0, 135.0, 135.0],
        normal: "vinyl_btn_power",
        hover: "vinyl_btn_power",
        pressed: "vinyl_btn_power_pressed",
        action: ButtonAction::Power,
    },
    ButtonSpec {
        rect: [1538.0, 1801.0, 130.0, 47.0],
        normal: "vinyl_btn_prew",
        hover: "vinyl_btn_prew",
        pressed: "vinyl_btn_prew_pressed",
        action: ButtonAction::Previous,
    },
    ButtonSpec {
        rect: [1732.0, 1801.0, 130.0, 47.0],
        normal: "vinyl_btn_play_pause",
        hover: "vinyl_btn_play_pause",
        pressed: "vinyl_btn_play_pause_pressed",
        action: ButtonAction::TogglePlayPause,
    },
    ButtonSpec {
        rect: [1926.0, 1801.0, 130.0, 47.0],
        normal: "vinyl_btn_next",
        hover: "vinyl_btn_next",
        pressed: "vinyl_btn_next_pressed",
        action: ButtonAction::Next,
    },
    ButtonSpec {
        rect: [2120.0, 1801.0, 130.0, 47.0],
        normal: "vinyl_btn_stop",
        hover: "vinyl_btn_stop",
        pressed: "vinyl_btn_stop_pressed",
        action: ButtonAction::StopEject,
    },
];

/// Состояние окна «винил»: вращение пластинки, положение тонарма, наличие
/// диска, питание и название трека на этикетке.
pub(crate) struct VinylState {
    /// Накопленный угол поворота пластинки (рад).
    pub(crate) angle: f32,
    /// Текущая угловая скорость пластинки (рад/с): мотор разгоняет её до
    /// [`VINYL_DISK_SPEED`], а после остановки пластинка выбегает по инерции.
    pub(crate) spin: f32,
    /// Текущий поворот тонарма вокруг оси: 0 — штатное место,
    /// [`VINYL_TONEARM_ON_ANGLE`] — на пластинке.
    pub(crate) arm_angle: f32,
    /// Защёлка тонарма открыта: включается до начала хода руки и остаётся
    /// открытой, пока рука не вернётся на штатное место.
    pub(crate) fixator_open: bool,
    /// Остаток паузы после открытия защёлки до начала хода тонарма (с).
    pub(crate) fixator_delay: f32,
    /// Запрошен запуск: тонарм едет на пластинку, а звук должен начаться
    /// только после того, как игла коснётся диска (приложение ждёт
    /// [`Renderer::vinyl_tonearm_on_record`]).
    pub(crate) tonearm_cue: bool,
    /// Направление «перемотки» удержанием NEXT/PREV: `0` — нет, `+1` —
    /// перемотка вперёд, `-1` — назад. Опорный диск с пластинкой ускоряется
    /// до [`VINYL_SEEK_SPEED_FACTOR`] штатной скорости в это направление
    /// (выставляет приложение, пока кнопка удерживается).
    pub(crate) seek_dir: i8,
    /// Положение ручки строуба (0..1): 0.5 — нейтраль, 0 — −8 %, 1 — +8 %.
    /// Множитель [`vinyl_pitch_factor`] применяется и к диску, и к звуку.
    pub(crate) pitch_level: f32,
    /// Диск на шпинделе есть: в плейлисте хотя бы один трек.
    /// Состояние ведёт приложение по плейлисту.
    pub(crate) has_tracks: bool,
    /// Питание прибора (общее с главным окном): лампочка ON/OFF, вращение
    /// и положение тонарма.
    pub(crate) power_on: bool,
    /// Название трека на площадке `track_title`.
    pub(crate) title: String,
    /// Пластинка в руке («диджейский» скретч): левая кнопка мыши на Windows,
    /// палец в PWA. Мотор продолжает крутить шпиндель, но угол диска задаёт
    /// рука (`Renderer::vinyl_scratch_set`), а позиция звука едет за поворотом.
    pub(crate) scratch_held: bool,
}

impl VinylState {
    pub(crate) fn new() -> Self {
        Self {
            angle: 0.0,
            spin: 0.0,
            arm_angle: 0.0,
            fixator_open: false,
            fixator_delay: 0.0,
            tonearm_cue: false,
            seek_dir: 0,
            pitch_level: VINYL_PITCH_NEUTRAL,
            // Диск по умолчанию надет: приложение сразу выставляет состояние
            // по плейлисту (см. `Renderer::set_vinyl_tracks`).
            has_tracks: true,
            // Прибор стартует обесточенным: приложение подтягивает питание
            // главного окна при открытии окна и после анимации питания.
            power_on: false,
            title: String::new(),
            scratch_held: false,
        }
    }

    /// Целевой угол тонарма при текущем состоянии транспорта.
    ///
    /// На пластинке — пока играет музыка; на паузе и при остановке рука
    /// уезжает на штатное место. Запрошенный запуск (`tonearm_cue`) тоже
    /// ведёт тонарм на пластинку: игле нужно время на ход, и звук ждёт её.
    pub(crate) fn arm_target(&self, playback: PlaybackState) -> f32 {
        let on_record = self.power_on && (playback == PlaybackState::Playing || self.tonearm_cue);
        if on_record {
            VINYL_TONEARM_ON_ANGLE
        } else {
            0.0
        }
    }

    /// Крутит ли мотор пластинку: питание подано, а транспорт играет или
    /// стоит на паузе; запрошенный запуск разгоняет диск заранее — у
    /// настоящего проигрывателя мотор выходит на скорость до касания иглы.
    pub(crate) fn motor_running(&self, playback: PlaybackState) -> bool {
        self.power_on
            && (matches!(playback, PlaybackState::Playing | PlaybackState::Paused)
                || self.tonearm_cue)
    }

    /// Множитель скорости по положению ручки строуба.
    pub(crate) fn pitch_factor(&self) -> f32 {
        vinyl_pitch_factor(self.pitch_level)
    }

    /// Угол поворота спрайта ручки строуба.
    pub(crate) fn pitch_angle(&self) -> f32 {
        vinyl_pitch_angle(self.pitch_level)
    }

    /// Продвигает защёлку и тонарм к цели `target` на `dt` секунд.
    ///
    /// При движении на пластинку сначала открывается защёлка, затем после
    /// [`VINYL_FIXATOR_OPEN_DELAY`] начинает двигаться тонарм. На обратном
    /// пути тонарм доходит до штатного места, и только после этого защёлка
    /// закрывается. Возвращает `true`, если что-то изменилось.
    pub(crate) fn advance_arm(&mut self, target: f32, dt: f32) -> bool {
        let dt = dt.max(0.0);
        let mut moved = false;
        if target > 0.0 && !self.fixator_open {
            self.fixator_open = true;
            self.fixator_delay = VINYL_FIXATOR_OPEN_DELAY;
            moved = true;
        }
        let mut arm_dt = dt;
        if target > 0.0 && self.fixator_delay > 0.0 {
            let wait = self.fixator_delay.min(arm_dt);
            self.fixator_delay -= wait;
            arm_dt -= wait;
        }
        if arm_dt > 0.0 {
            let diff = target - self.arm_angle;
            if diff.abs() > 0.002 {
                self.arm_angle += diff * (1.0 - (-arm_dt * 5.0).exp());
                moved = true;
            } else if self.arm_angle != target {
                self.arm_angle = target;
                moved = true;
            }
        }
        if target == 0.0 && self.arm_angle == 0.0 && self.fixator_open {
            self.fixator_open = false;
            self.fixator_delay = 0.0;
            moved = true;
        }
        moved
    }
}

/// Захваченная левой клавишей ручка строуба.
#[derive(Clone, Copy)]
pub(crate) struct VinylPitchGrab {
    /// Design-Y курсора в момент захвата.
    pub(crate) start_y: f32,
    /// Положение ручки в момент захвата: от него и считается смещение.
    pub(crate) start_level: f32,
}

/// Целевая угловая скорость пластинки (рад/с).
///
/// Удержание NEXT/PREV (`seek_dir`: `+1`/`-1` при поданном питании) гонит
/// диск до [`VINYL_SEEK_SPEED_FACTOR`] штатных скоростей в направление
/// перемотки; мотор — до штатных 33⅓; иначе цель нулевая и диск выбегает по
/// инерции. Перемотка ведёт диск даже при остановленном транспорте: позиция
/// движется — и пластинка движется вместе с ней.
pub(crate) fn vinyl_target_speed(motor: bool, seek_dir: i8, power_on: bool) -> f32 {
    if !power_on {
        return 0.0;
    }
    if seek_dir != 0 {
        seek_dir as f32 * VINYL_DISK_SPEED * VINYL_SEEK_SPEED_FACTOR
    } else if motor {
        VINYL_DISK_SPEED
    } else {
        0.0
    }
}

/// Один шаг инерции пластинки: угловая скорость `spin` экспоненциально
/// стремится к `target` с показателем `rate`. Когда мотор выключен и
/// скорость упала ниже [`VINYL_SPIN_EPS`] (по модулю — диск может выбегать
/// и в обратную сторону), пластинка считается остановленной.
pub(crate) fn vinyl_spin_step(spin: f32, target: f32, rate: f32, motor: bool, dt: f32) -> f32 {
    let next = spin + (target - spin) * (1.0 - (-dt * rate).exp());
    if !motor && next.abs() < VINYL_SPIN_EPS {
        0.0
    } else {
        next
    }
}
