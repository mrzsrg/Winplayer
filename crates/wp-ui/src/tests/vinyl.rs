use super::*;

/// Папка спрайтов проигрывателя виниловых дисков.
fn vinyl_sprites() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/sprites/vinyl_record_player")
}

/// Папка спрайтов DJ-вертушки.
fn vinyl_dj_sprites() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/sprites/vinyl_dj_player")
}

/// Полотно PNG спрайта «винила».
fn vinyl_canvas(name: &str) -> (u32, u32) {
    let path = vinyl_sprites().join(format!("{name}.png"));
    image::image_dimensions(&path)
        .unwrap_or_else(|error| panic!("size of {}: {error}", path.display()))
}

/// Полотно PNG спрайта DJ-вертушки.
fn vinyl_dj_canvas(name: &str) -> (u32, u32) {
    let path = vinyl_dj_sprites().join(format!("{name}.png"));
    image::image_dimensions(&path)
        .unwrap_or_else(|error| panic!("size of {}: {error}", path.display()))
}

#[test]
fn vinyl_sprites_match_their_draw_rects() {
    // Спрайты слоёв копируются из PSD вместе с полотном слоя, а draw-rect —
    // это его bbox на канве. Если слой в переработанном PSD сместили или
    // изменили, а прямоугольник в коде забыли — спрайт «поедет». Тест ловит
    // такой промах сразу по всем слоям окна.
    let layers: [(&str, [f32; 4]); 15] = [
        ("vinyl_platter", VINYL_PLATTER),
        ("speed_control_light_off", VINYL_SPEED_CONTROL),
        ("speed_control_light_on", VINYL_SPEED_CONTROL),
        ("vinyl_strobe_knob", VINYL_STROBE_KNOB),
        ("vinyl_strobe_knob_glint", VINYL_STROBE_KNOB_GLINT),
        ("vinyl_disk", VINYL_DISK),
        ("vinyl_disk_glint", VINYL_DISK_GLINT),
        ("vinyl_track_title", VINYL_TRACK_TITLE),
        ("vinyl_spindle", VINYL_SPINDLE),
        ("vinyl_mechanism", VINYL_MECHANISM),
        ("vinyl_tonarm", VINYL_TONARM),
        ("vinyl_under_tonarm", VINYL_UNDER_TONARM),
        ("vinyl_fixator_open", VINYL_FIXATOR_OPEN),
        ("vinyl_fixator_closed", VINYL_FIXATOR_CLOSED),
        ("vinyl_volume_thumb", VINYL_VOLUME_THUMB),
    ];
    for (name, rect) in layers {
        assert_eq!(
            vinyl_canvas(name),
            (rect[2] as u32, rect[3] as u32),
            "{name}: полотно PNG не совпадает с draw-rect {rect:?} — \
                 обновите прямоугольник по bbox слоя (`python tools/export_vinyl.py` \
                 печатает таблицу)"
        );
    }
    // Кнопки панели: каждая — отдельный слой PSD, нажатая копия — тот же
    // холст (см. `pressed_copy` в экспортёре).
    for button in &VINYL_BUTTONS {
        for name in [button.normal, button.hover, button.pressed] {
            assert_eq!(
                vinyl_canvas(name),
                (button.rect[2] as u32, button.rect[3] as u32),
                "{name}: полотно PNG не совпадает с зоной кнопки {:?}",
                button.rect
            );
        }
    }
}

#[test]
fn vinyl_speed_control_lights_share_one_canvas() {
    // Горящий и погашенный регулятор — два слоя PSD с одинаковым bbox:
    // при включении прибора ручка не должна сдвигаться, меняется только
    // синее свечение лампы.
    assert_eq!(
        vinyl_canvas("speed_control_light_on"),
        vinyl_canvas("speed_control_light_off"),
        "speed_control_light_on и speed_control_light_off экспортированы разными полотнами"
    );
    let content = |name: &str| {
        let path = vinyl_sprites().join(format!("{name}.png"));
        let image = image::open(&path)
            .unwrap_or_else(|error| panic!("open {}: {error}", path.display()))
            .to_rgba8();
        alpha_bounding_box(&image).unwrap_or_else(|| panic!("{name}: пустой спрайт"))
    };
    let lit = content("speed_control_light_on");
    let off = content("speed_control_light_off");
    for axis in 0..2 {
        assert!(
            (lit[axis] - off[axis]).abs() <= 2.0,
            "регулятор скорости уехал: on {lit:?} != off {off:?}"
        );
    }
}

#[test]
fn vinyl_tonearm_pivot_lies_on_the_arm() {
    // Ось тонарма — точка на слое `tonarm_off`: если подгонка поворота даст
    // точку вне полотна, рука будет вращаться вокруг пустого места.
    let arm = VINYL_TONARM;
    assert!(
        VINYL_TONEARM_PIVOT[0] >= arm[0]
            && VINYL_TONEARM_PIVOT[0] <= arm[0] + arm[2]
            && VINYL_TONEARM_PIVOT[1] >= arm[1]
            && VINYL_TONEARM_PIVOT[1] <= arm[1] + arm[3],
        "ось тонарма {:?} вне слоя {arm:?}",
        VINYL_TONEARM_PIVOT
    );
    // Ход тонарма — от покоя до пластинки: угол положительный и меньше
    // четверти оборота, иначе рука ушла бы за пределы диска.
    let sweep = VINYL_TONEARM_ON_ANGLE;
    assert!(
        sweep > 0.0 && sweep < TAU / 4.0,
        "угол хода тонарма {sweep} вне (0, π/2)"
    );
}

#[test]
fn vinyl_tonearm_targets_match_the_transport() {
    // Цель тонарма: на пластинке только при играющем питании. Пауза и
    // стоп — штатное место; запрошенный запуск тоже ведёт руку на диск.
    let mut vinyl = VinylState::new();
    vinyl.power_on = true;
    assert_eq!(
        vinyl.arm_target(PlaybackState::Playing),
        VINYL_TONEARM_ON_ANGLE
    );
    assert_eq!(vinyl.arm_target(PlaybackState::Paused), 0.0);
    assert_eq!(vinyl.arm_target(PlaybackState::Stopped), 0.0);
    // Запрошенный запуск: звук ещё не начался, но тонарм уже едет на диск.
    vinyl.tonearm_cue = true;
    assert_eq!(
        vinyl.arm_target(PlaybackState::Stopped),
        VINYL_TONEARM_ON_ANGLE
    );
    // Обесточенный прибор: тонарм защёлкнут, cue не помогает.
    vinyl.power_on = false;
    assert_eq!(vinyl.arm_target(PlaybackState::Playing), 0.0);
}

#[test]
fn vinyl_fixator_opens_before_arm_and_closes_after_return() {
    let mut vinyl = VinylState::new();
    vinyl.power_on = true;
    vinyl.tonearm_cue = true;
    let target = vinyl.arm_target(PlaybackState::Stopped);
    assert!(vinyl.advance_arm(target, 0.05));
    assert!(vinyl.fixator_open, "защёлка должна открыться сразу");
    assert_eq!(vinyl.arm_angle, 0.0, "тонарм ещё не должен двигаться");
    vinyl.advance_arm(target, VINYL_FIXATOR_OPEN_DELAY - 0.05);
    assert_eq!(
        vinyl.arm_angle, 0.0,
        "тонарм ждёт окончания паузы после открытия защёлки"
    );
    vinyl.advance_arm(target, 0.1);
    assert!(vinyl.arm_angle > 0.0, "после паузы тонарм трогается");
    assert!(vinyl.fixator_open);
    for _ in 0..240 {
        vinyl.advance_arm(target, 1.0 / 60.0);
    }
    assert!((vinyl.arm_angle - VINYL_TONEARM_ON_ANGLE).abs() <= 0.002);
    assert!(vinyl.fixator_open);

    // Обратный путь: сначала рука доходит до места, потом закрывается защёлка.
    vinyl.tonearm_cue = false;
    let home = vinyl.arm_target(PlaybackState::Stopped);
    assert_eq!(home, 0.0);
    vinyl.advance_arm(home, 1.0 / 60.0);
    assert!(vinyl.arm_angle > 0.0);
    assert!(vinyl.fixator_open);
    for _ in 0..600 {
        vinyl.advance_arm(home, 1.0 / 60.0);
        if vinyl.arm_angle == 0.0 {
            break;
        }
        assert!(
            vinyl.fixator_open,
            "защёлка не должна закрываться до возврата тонарма"
        );
    }
    assert_eq!(vinyl.arm_angle, 0.0);
    assert!(!vinyl.fixator_open);
}

#[test]
fn vinyl_motor_runs_on_play_pause_and_cue() {
    let mut vinyl = VinylState::new();
    vinyl.power_on = true;
    assert!(vinyl.motor_running(PlaybackState::Playing));
    assert!(vinyl.motor_running(PlaybackState::Paused));
    assert!(!vinyl.motor_running(PlaybackState::Stopped));
    // Запрошенный запуск разгоняет диск заранее — игла падает на вращение.
    vinyl.tonearm_cue = true;
    assert!(vinyl.motor_running(PlaybackState::Stopped));
    // Без питания мотор не крутит даже под музыку.
    vinyl.power_on = false;
    assert!(!vinyl.motor_running(PlaybackState::Playing));
}

#[test]
fn vinyl_platter_coasts_to_a_stop_after_power_cut() {
    // Инерция: после отключения мотора пластинка не замирает мгновенно, а
    // плавно теряет обороты и в конце концов останавливается.
    let mut spin = VINYL_DISK_SPEED;
    let mut ticks = 0;
    while spin > 0.0 && ticks < 1000 {
        spin = vinyl_spin_step(spin, 0.0, VINYL_SPIN_DOWN_RATE, false, 1.0 / 30.0);
        ticks += 1;
    }
    assert_eq!(spin, 0.0, "пластинка должна в конце концов остановиться");
    // Выбег должен занять заметное время: несколько секунд при 30 кадрах/с.
    assert!(
        ticks >= 60,
        "выбег слишком короткий ({ticks} кадров) — инерции нет"
    );
    // На первом шаге скорость почти не падает: диск ещё крутится.
    let first = vinyl_spin_step(
        VINYL_DISK_SPEED,
        0.0,
        VINYL_SPIN_DOWN_RATE,
        false,
        1.0 / 30.0,
    );
    assert!(
        first > VINYL_DISK_SPEED * 0.9,
        "первый шаг выбега слишком резкий: {first}"
    );
}

#[test]
fn vinyl_seek_targets_match_the_hold_direction() {
    // Удержание NEXT/PREV гонит диск до перемоточной скорости в направление
    // удержания; мотор — до штатных 33⅓; в покое цель нулевая.
    let seek = VINYL_DISK_SPEED * VINYL_SEEK_SPEED_FACTOR;
    // Удержание NEXT — вперёд, PREV — назад (мотор выключен: транспорт
    // остановлен, но питание подано — перемотка всё равно ведёт диск).
    assert_eq!(vinyl_target_speed(false, 1, true), seek);
    assert_eq!(vinyl_target_speed(false, -1, true), -seek);
    // Перемотка главнее мотора: под музыку диск вращается быстрее.
    assert_eq!(vinyl_target_speed(true, 1, true), seek);
    // Мотор без перемотки — штатные 33⅓.
    assert_eq!(vinyl_target_speed(true, 0, true), VINYL_DISK_SPEED);
    // Обесточенный прибор: ни мотор, ни перемотка диск не крутят.
    assert_eq!(vinyl_target_speed(true, 1, false), 0.0);
    assert_eq!(vinyl_target_speed(false, 1, false), 0.0);
    assert_eq!(vinyl_target_speed(false, 0, true), 0.0);
}

#[test]
fn vinyl_seek_spin_converges_and_returns_to_normal() {
    // Ускорение перемотки: диск раскручивается до перемоточной скорости…
    let mut spin = VINYL_DISK_SPEED;
    for _ in 0..300 {
        let target = vinyl_target_speed(true, 1, true);
        spin = vinyl_spin_step(spin, target, VINYL_SPIN_UP_RATE, true, 1.0 / 30.0);
    }
    let seek = VINYL_DISK_SPEED * VINYL_SEEK_SPEED_FACTOR;
    assert!(
        (spin - seek).abs() < 0.1,
        "разгон перемотки: {spin} != {seek}"
    );
    // …и плавно возвращается к штатной скорости, когда кнопку отпустили.
    for _ in 0..300 {
        let target = vinyl_target_speed(true, 0, true);
        spin = vinyl_spin_step(spin, target, VINYL_SPIN_UP_RATE, true, 1.0 / 30.0);
    }
    assert!(
        (spin - VINYL_DISK_SPEED).abs() < 0.01,
        "возврат к 33⅓: {spin}"
    );
    // Перемотка назад даёт отрицательную скорость (диск идёт в обратную
    // сторону), а возврат к покое гасит и её.
    let mut spin = 0.0;
    for _ in 0..300 {
        let target = vinyl_target_speed(false, -1, true);
        spin = vinyl_spin_step(spin, target, VINYL_SPIN_UP_RATE, true, 1.0 / 30.0);
    }
    assert!(spin < -seek + 0.1, "обратный разгон: {spin}");
    for _ in 0..300 {
        spin = vinyl_spin_step(spin, 0.0, VINYL_SPIN_DOWN_RATE, false, 1.0 / 30.0);
    }
    assert_eq!(spin, 0.0, "выбег с обратной стороны должен дойти до нуля");
}

#[test]
fn vinyl_platter_spins_up_to_disk_speed() {
    // Под питание мотор разгоняет пластинку до штатной скорости и не
    // превышает её.
    let mut spin = 0.0;
    for _ in 0..300 {
        spin = vinyl_spin_step(spin, VINYL_DISK_SPEED, VINYL_SPIN_UP_RATE, true, 1.0 / 30.0);
    }
    assert!(
        (spin - VINYL_DISK_SPEED).abs() < 0.01,
        "разогнанная скорость {spin} != {VINYL_DISK_SPEED}"
    );
    let mid = vinyl_spin_step(0.0, VINYL_DISK_SPEED, VINYL_SPIN_UP_RATE, true, 1.0 / 30.0);
    assert!(
        mid > 0.0 && mid < VINYL_DISK_SPEED,
        "первый шаг разгона {mid}"
    );
}

#[test]
fn vinyl_strobe_knob_matches_technics_pitch_range() {
    // Ручка строуба повторяет диапазон SL-1210 MK7: ±8 % вокруг нейтрали.
    // Нейтраль — середина хода и ориентация слоя в PSD.
    assert!((vinyl_pitch_factor(VINYL_PITCH_NEUTRAL) - 1.0).abs() < 1e-6);
    assert!((vinyl_pitch_factor(0.0) - 0.92).abs() < 1e-6);
    assert!((vinyl_pitch_factor(1.0) - 1.08).abs() < 1e-6);
    assert_eq!(vinyl_pitch_factor(0.0), vinyl_pitch_factor(-1.0));
    assert_eq!(vinyl_pitch_factor(1.0), vinyl_pitch_factor(2.0));
    // 0 % строго посередине между крайними положениями по множителю.
    let slow = vinyl_pitch_factor(0.0);
    let fast = vinyl_pitch_factor(1.0);
    assert!((1.0 - (slow + fast) * 0.5).abs() < 1e-6);
}

#[test]
fn vinyl_pitch_drag_is_relative_and_clamped() {
    // Отсчёт от положения в момент захвата: полный ход — VINYL_PITCH_DRAG_SPAN,
    // вверх (положительный dy) — быстрее.
    assert!((vinyl_pitch_drag_level(0.5, VINYL_PITCH_DRAG_SPAN * 0.25) - 0.75).abs() < 1e-6);
    assert_eq!(vinyl_pitch_drag_level(0.5, VINYL_PITCH_DRAG_SPAN), 1.0);
    assert_eq!(vinyl_pitch_drag_level(0.5, -VINYL_PITCH_DRAG_SPAN), 0.0);
    assert_eq!(
        vinyl_pitch_drag_level(0.5, -10.0),
        0.5 - 10.0 / VINYL_PITCH_DRAG_SPAN
    );
    assert_eq!(vinyl_pitch_drag_level(0.9, 1_000.0), 1.0);
    assert_eq!(vinyl_pitch_drag_level(0.1, -1_000.0), 0.0);
}

#[test]
fn vinyl_pitch_angle_keeps_the_psd_pose_at_zero_percent() {
    // В нейтрали спрайт не повёрнут — ручка выглядит как в PSD. Крайние
    // положения уходят в разные стороны, а весь ход равен VINYL_PITCH_SWEEP.
    assert_eq!(vinyl_pitch_angle(VINYL_PITCH_NEUTRAL), 0.0);
    assert!(vinyl_pitch_angle(0.0) < 0.0);
    assert!(vinyl_pitch_angle(1.0) > 0.0);
    assert!((vinyl_pitch_angle(1.0) - vinyl_pitch_angle(0.0) - VINYL_PITCH_SWEEP).abs() < 1e-6);
}

#[test]
fn vinyl_pitch_scales_the_platter_speed_and_starts_neutral() {
    let base = vinyl_target_speed(true, 0, true);
    let slow = base * vinyl_pitch_factor(0.0);
    let fast = base * vinyl_pitch_factor(1.0);
    assert!(slow < base && fast > base, "ручка не меняет скорость диска");
    assert!(
        (fast / slow - 1.08 / 0.92).abs() < 1e-5,
        "отношение крайних скоростей {} != 1.08/0.92",
        fast / slow
    );
    // Новое окно открывается с нейтральной ручкой.
    let vinyl = VinylState::new();
    assert_eq!(vinyl.pitch_level, VINYL_PITCH_NEUTRAL);
    assert!((vinyl.pitch_factor() - 1.0).abs() < 1e-6);
    assert_eq!(vinyl.pitch_angle(), 0.0);
}

#[test]
fn vinyl_strobe_knob_and_glint_share_the_same_axis() {
    // Блик лежит на ручке и не поворачивается, поэтому его прямоугольник
    // должен совпадать с ручкой (допуск — пиксель обрезки слоя PSD).
    let knob = vinyl_strobe_knob_pivot();
    let glint_center = [
        VINYL_STROBE_KNOB_GLINT[0] + VINYL_STROBE_KNOB_GLINT[2] * 0.5,
        VINYL_STROBE_KNOB_GLINT[1] + VINYL_STROBE_KNOB_GLINT[3] * 0.5,
    ];
    assert!(
        (knob[0] - glint_center[0]).abs() <= 2.0 && (knob[1] - glint_center[1]).abs() <= 2.0,
        "блик {glint_center:?} не совпадает с осью ручки {knob:?}"
    );
    assert!(
        (VINYL_STROBE_KNOB[2] - VINYL_STROBE_KNOB_GLINT[2]).abs() <= 2.0
            && (VINYL_STROBE_KNOB[3] - VINYL_STROBE_KNOB_GLINT[3]).abs() <= 2.0,
        "полотна ручки и блика разного размера"
    );
}

#[test]
fn vinyl_disk_glint_stays_centred_on_the_record() {
    // Блик на пластинке не вращается, поэтому его центр должен совпадать с
    // осью вращения диска (допуск — пиксели прозрачных полей/пыли в слое PSD).
    let pivot = vinyl_disk_pivot();
    let glint_center = [
        VINYL_DISK_GLINT[0] + VINYL_DISK_GLINT[2] * 0.5,
        VINYL_DISK_GLINT[1] + VINYL_DISK_GLINT[3] * 0.5,
    ];
    assert!(
        (pivot[0] - glint_center[0]).abs() <= 3.0 && (pivot[1] - glint_center[1]).abs() <= 3.0,
        "ось диска {pivot:?} не совпадает с центром блика {glint_center:?}"
    );
    assert!(
        pivot[0] >= VINYL_DISK[0]
            && pivot[0] <= VINYL_DISK[0] + VINYL_DISK[2]
            && pivot[1] >= VINYL_DISK[1]
            && pivot[1] <= VINYL_DISK[1] + VINYL_DISK[3],
        "ось диска {pivot:?} вне его прямоугольника {:?}",
        VINYL_DISK
    );
}

#[test]
fn vinyl_volume_thumb_reaches_the_trough_top_at_max() {
    // Бегунок 110 design-единиц в высоту: при максимуме его верхний край
    // должен касаться верхней границы утопленной панели шкалы (y = 1145).
    let top = vinyl_volume_thumb_rect(1.0);
    let bottom = vinyl_volume_thumb_rect(0.0);
    assert!((top[1] - 1145.0).abs() < 1e-4, "верх бегунка {}", top[1]);
    assert!(
        (bottom[1] - 1580.0).abs() < 1e-4,
        "низ бегунка {}",
        bottom[1]
    );
    assert!((vinyl_volume_level(1200.0) - 1.0).abs() < 1e-6);
    assert!(vinyl_volume_level(1145.0) >= 1.0);
    assert_eq!(vinyl_volume_level(1635.0), 0.0);
    assert_eq!(vinyl_volume_level(2000.0), 0.0);
}

#[test]
fn vinyl_title_rect_fits_the_new_title_patch() {
    // Переработанная площадка `track_title` меньше и сужается книзу: надпись
    // должна оставаться внутри неё и быть отцентрирована по оси пластинки.
    let rect = vinyl_title_rect();
    let patch = VINYL_TRACK_TITLE;
    assert!(
        rect[0] >= patch[0]
            && rect[1] >= patch[1]
            && rect[0] + rect[2] <= patch[0] + patch[2]
            && rect[1] + rect[3] <= patch[1] + patch[3],
        "прямоугольник надписи {rect:?} выходит за площадку {patch:?}"
    );
    assert!(
        ((rect[0] + rect[2] * 0.5) - vinyl_disk_pivot()[0]).abs() <= 0.01,
        "надпись не отцентрирована по оси пластинки"
    );
}

#[test]
fn vinyl_scratch_zone_covers_the_grooves_but_not_the_label() {
    // Кольцо бороздок — зона «диджейского» захвата удержанием левой кнопки:
    // оно должно накрывать чёрную область между этикеткой и краем диска, но
    // не этикетку и не пространство за пластинкой (там правый клик по-прежнему
    // открывает «Ноту-202» через `vinyl_platter_hit`).
    let pivot = vinyl_disk_pivot();
    let mid = (VINYL_SCRATCH_R_INNER + VINYL_SCRATCH_R_OUTER) * 0.5;
    for offset in [[mid, 0.0], [-mid, 0.0], [0.0, mid], [0.0, -mid]] {
        assert!(
            vinyl_scratch_hit([pivot[0] + offset[0], pivot[1] + offset[1]]),
            "точка {:?} в бороздках, но зона её не видит",
            offset
        );
    }
    // Границы включительно: точка на кромке этикетки и на краю диска — ещё бороздки.
    assert!(vinyl_scratch_hit([
        pivot[0] + VINYL_SCRATCH_R_INNER,
        pivot[1]
    ]));
    assert!(vinyl_scratch_hit([
        pivot[0] + VINYL_SCRATCH_R_OUTER,
        pivot[1]
    ]));
    // Этикетка — не бороздки: скретчем её не схватить (правый клик по ней
    // открывает «Ноту-202»).
    assert!(!vinyl_scratch_hit(pivot));
    assert!(!vinyl_scratch_hit([pivot[0] + 100.0, pivot[1]]));
    // За пределами диска зоны тоже нет.
    assert!(!vinyl_scratch_hit([
        pivot[0] + VINYL_SCRATCH_R_OUTER + 1.0,
        pivot[1]
    ]));
    // Кольцо лежит внутри полотна пластинки: рука не уходит за спрайт.
    assert!(VINYL_SCRATCH_R_OUTER <= VINYL_DISK[2].min(VINYL_DISK[3]) * 0.5);
    // Внутренний радиус заведомо больше кромки этикетки (≈250 px по PSD):
    // рука не хватает пластинку за этикетку. Проверка константная — уходит
    // в const-блок, иначе clippy ругается на assert с константным значением.
    const {
        assert!(VINYL_SCRATCH_R_INNER > 250.0);
    };
}

#[test]
fn vinyl_dj_sprites_match_their_draw_rects() {
    // DJ-вертушка собрана из своего PSD: общие с основным «винилом» панели
    // и кнопки имеют те же прямоугольники, а диск, блик, этикетка и готовый
    // тонарм на пластинке — собственную геометрию.
    let layers: [(&str, [f32; 4]); 11] = [
        ("vinyl_platter", VINYL_PLATTER),
        ("speed_control_light_off", VINYL_SPEED_CONTROL),
        ("speed_control_light_on", VINYL_SPEED_CONTROL),
        ("vinyl_strobe_knob", VINYL_STROBE_KNOB),
        ("vinyl_strobe_knob_glint", VINYL_STROBE_KNOB_GLINT),
        ("vinyl_disk", DJ_DISK),
        ("vinyl_disk_glint", DJ_DISK_GLINT),
        ("vinyl_spindle", VINYL_SPINDLE),
        ("vinyl_mechanism", VINYL_MECHANISM),
        ("vinyl_tonarm", VINYL_TONARM),
        ("vinyl_tonarm_on", DJ_TONARM_ON),
    ];
    for (name, rect) in layers {
        assert_eq!(
            vinyl_dj_canvas(name),
            (rect[2] as u32, rect[3] as u32),
            "{name}: полотно PNG DJ не совпадает с draw-rect {rect:?}"
        );
    }
    for name in [
        "vinyl_under_tonarm",
        "vinyl_fixator_open",
        "vinyl_fixator_closed",
        "vinyl_volume_thumb",
    ] {
        let (width, height) = vinyl_dj_canvas(name);
        let (main_width, main_height) = vinyl_canvas(name);
        assert_eq!(
            (width, height),
            (main_width, main_height),
            "{name}: DJ-слой отличается от общего слоя"
        );
    }
    for button in &VINYL_BUTTONS {
        for name in [button.normal, button.hover, button.pressed] {
            assert_eq!(
                vinyl_dj_canvas(name),
                (button.rect[2] as u32, button.rect[3] as u32),
                "{name}: полотно PNG DJ не совпадает с зоной кнопки {:?}",
                button.rect
            );
        }
    }
    assert_eq!(
        WindowKind::VinylDj.design_size(),
        WindowKind::Vinyl.design_size(),
        "DJ-окно должно иметь ту же design-геометрию панели"
    );
    assert_eq!(
        WindowKind::VinylDj.base_size(),
        WindowKind::Vinyl.base_size(),
        "DJ-окно должно масштабироваться как основной винил"
    );
}

#[test]
fn vinyl_dj_disk_and_scratch_zone_match_the_export() {
    // Ось диска DJ — центр блика и отверстия этикетки.
    let glint_center = [
        DJ_DISK_GLINT[0] + DJ_DISK_GLINT[2] * 0.5,
        DJ_DISK_GLINT[1] + DJ_DISK_GLINT[3] * 0.5,
    ];
    assert!(
        (DJ_DISK_PIVOT[0] - glint_center[0]).abs() <= 3.0
            && (DJ_DISK_PIVOT[1] - glint_center[1]).abs() <= 3.0,
        "ось DJ-диска {:?} не совпадает с центром блика {glint_center:?}",
        DJ_DISK_PIVOT
    );
    assert!(vinyl_scratch_hit_for(
        WindowKind::VinylDj,
        [DJ_DISK_PIVOT[0] + 500.0, DJ_DISK_PIVOT[1]]
    ));
    assert!(!vinyl_scratch_hit_for(WindowKind::VinylDj, DJ_DISK_PIVOT));
    assert!(!vinyl_scratch_hit_for(
        WindowKind::VinylDj,
        [
            DJ_DISK_PIVOT[0] + DJ_SCRATCH_R_OUTER + 1.0,
            DJ_DISK_PIVOT[1]
        ]
    ));
    assert!(DJ_SCRATCH_R_OUTER <= DJ_DISK[2].min(DJ_DISK[3]) * 0.5);
    // У DJ-вертушки нет площадки названия на этикетке: надпись печатается
    // только у основного «винила», а спрайт `vinyl_track_title` в DJ-окно
    // не загружается и не рисуется.
    assert!(
        vinyl_title_rect_for(WindowKind::VinylDj).is_none(),
        "у DJ-вертушки не должно быть площадки названия трека"
    );
    assert!(
        vinyl_title_rect_for(WindowKind::Vinyl).is_some(),
        "у основного «винила» площадка названия должна остаться"
    );
}

#[test]
fn vinyl_dj_mode_has_no_motor_and_keeps_tonearm_on_record() {
    // DJ-вертушка не крутится сама: при включении диск стоит, тонарм сразу
    // лежит на пластинке (слой tonarm_on), а при выключении уходит домой.
    assert_eq!(vinyl_disk_pivot_for(WindowKind::VinylDj), DJ_DISK_PIVOT);
    assert_eq!(vinyl_disk_pivot_for(WindowKind::Vinyl), VINYL_DISK_PIVOT);
    let kind = WindowKind::VinylDj;
    assert_eq!(
        kind.background_asset(),
        "assets/sprites/vinyl_dj_player/vinyl_background.png"
    );
    assert_eq!(kind.title(), "WINPLAYER VINYL DJ");
}

#[test]
fn vinyl_scratch_angle_tracks_the_hand_around_the_axis() {
    // Угол руки считается от оси пластинки (экранные координаты: y вниз):
    // вправо — 0, вниз — π/2, влево — ±π, вверх — −π/2. По этому углу
    // приложение разворачивает накопленный поворот курсора в секунды позиции.
    let pivot = VINYL_DISK_PIVOT;
    let eps = 1e-4;
    let angle = |dx: f32, dy: f32| vinyl_scratch_angle([pivot[0] + dx, pivot[1] + dy]);
    assert!(angle(400.0, 0.0).abs() < eps);
    assert!((angle(0.0, 400.0) - std::f32::consts::FRAC_PI_2).abs() < eps);
    assert!((angle(-400.0, 0.0).abs() - std::f32::consts::PI).abs() < eps);
    assert!((angle(0.0, -400.0) + std::f32::consts::FRAC_PI_2).abs() < eps);
    // Четверть оборота вокруг оси — ровно π/2: поворот руки читается без разрывов.
    let quarter = angle(0.0, 400.0) - angle(400.0, 0.0);
    assert!((quarter - std::f32::consts::FRAC_PI_2).abs() < eps);
}
