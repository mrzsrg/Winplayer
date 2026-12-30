use super::*;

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
        ("nota_on_effect_mechanism", NOTA_ON_EFFECT_MECHANISM),
        ("nota_on_mechanism", NOTA_ON_MECHANISM),
        ("nota_light_on", NOTA_LIGHT_ON),
        ("nota_counter_frame", NOTA_COUNTER_FRAME),
    ];
    for (name, rect, _) in NOTA_COUNTER_STRIPS {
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
    // Блик один на все ручки: его полотно совпадает с первым положением.
    checked.push(("nota_reg_glare", NOTA_KNOBS[0].glare));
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
fn nota_knob_angle_starts_at_the_psd_zero_and_is_symmetric_about_the_apex() {
    // «0» в PSD — нулевой поворот: спрайт рисуется ровно как в макете.
    assert_eq!(nota_knob_angle(0.0), 0.0);
    // Полный ход симметричен верху дуги: минимум (~126°) и максимум (~28.5°)
    // равноотстоят от верха (~257°) по обе стороны.
    assert!((nota_knob_angle(1.0) - NOTA_KNOB_SWEEP).abs() < 1e-6);
    assert!((nota_knob_angle(0.5) - NOTA_KNOB_SWEEP * 0.5).abs() < 1e-6);
    assert!(nota_knob_angle(0.25) < nota_knob_angle(0.75));
    // Уровень вне диапазона не выводит метку за шкалу.
    assert_eq!(nota_knob_angle(-1.0), 0.0);
    assert_eq!(nota_knob_angle(2.0), NOTA_KNOB_SWEEP);
    // 262.5° = 2 × (верх дуги 257° − положение метки в PSD 126°): точка
    // максимума опущена симметрично минимуму, ниже последней цифры шкалы.
    let sweep_deg = NOTA_KNOB_SWEEP.to_degrees();
    assert!((sweep_deg - 262.5).abs() < 1e-3, "sweep = {sweep_deg}");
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
            knob.rect[0] + knob.rect[2] <= design[0] && knob.rect[1] + knob.rect[3] <= design[1],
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
fn nota_knob_glare_sits_on_its_knob() {
    // Блик лежит на диске своей ручки и не выходит за её край: он рисется
    // поверх ручки без поворота, поэтому смещение от полотна ручки
    // постоянное и малое.
    for knob in &NOTA_KNOBS {
        let (glare, rect) = (knob.glare, knob.rect);
        assert!(
            glare[0] >= rect[0]
                && glare[1] >= rect[1]
                && glare[0] + glare[2] <= rect[0] + rect[2]
                && glare[1] + glare[3] <= rect[1] + rect[3],
            "{}: блик {glare:?} вне ручки {rect:?}",
            knob.sprite
        );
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
    // Индекс 4 — регулятор глубины СШП: он не трогает уровни каналов.
    assert_eq!(nota.knob_level(4), 1.0);
    nota.set_knob_level(4, 0.4);
    assert_eq!(nota.noise_level, 0.4);
    assert_eq!(nota.play_levels, [0.25, 0.5]);
    assert_eq!(nota.record_levels, [0.75, 1.0]);
    // Уровень зажат в 0..1.
    nota.set_knob_level(2, -2.0);
    assert_eq!(nota.play_levels[0], 0.0);
    nota.set_knob_level(2, 5.0);
    assert_eq!(nota.play_levels[0], 1.0);
}

#[test]
fn nota_logo_hit_area_covers_the_badge_only() {
    // Внутри таблички «НОТА».
    assert!(point_in_rect(NOTA_LOGO_RECT, [1200.0, 1620.0]));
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

    // Stop без активных клавиш щёлкает тихим звуком «маленькой клавиши»
    // (on_powered_btn.mp3): останавливать нечего.
    let idle_stop = nota_apply(&mut nota, ButtonAction::NotaStop);
    assert!(idle_stop.on_powered && !idle_stop.stop && !idle_stop.changed);
}

#[test]
fn nota_record_is_independent_and_stop_releases_it() {
    let mut nota = NotaState::new();
    nota.power_on = true;
    let record = nota_apply(&mut nota, ButtonAction::NotaRecord);
    assert!(record.status.record && record.pressed);

    // Запись не мешает транспорту и не снимается его переключением.
    let play = nota_apply(&mut nota, ButtonAction::NotaPlay);
    assert_eq!(play.status.transport, NotaTransport::Play);
    assert!(play.status.record);

    let stop = nota_apply(&mut nota, ButtonAction::NotaStop);
    assert!(!stop.status.record && stop.status.transport == NotaTransport::None);
    assert!(stop.stop);

    // Запись — тоже занятый механизм: Stop при защёлкнутой только записи
    // щёлкает stop.mp3, а не тихим звуком свободного клавиш.
    let mut record_only = NotaState::new();
    record_only.power_on = true;
    nota_apply(&mut record_only, ButtonAction::NotaRecord);
    let release = nota_apply(&mut record_only, ButtonAction::NotaStop);
    assert!(!record_only.recording);
    assert!(release.stop && !release.on_powered && release.changed);

    // Обесточенный магнитофон запись не запускает и молчит.
    let mut off = NotaState::new();
    let denied = nota_apply(&mut off, ButtonAction::NotaRecord);
    assert!(!off.recording && !denied.changed && !denied.pressed);
}

#[test]
fn nota_play_releases_pause_and_starts_the_motor() {
    let mut nota = NotaState::new();
    nota.power_on = true;
    nota.has_tracks = false;
    nota.transport = NotaTransport::Play;
    nota.paused = true;

    // Повторное нажатие Play снимает паузу и запускает ведущую ось —
    // без ленты это правая (принимающая) шайба на оборотах Play.
    let resumed = nota_apply(&mut nota, ButtonAction::NotaPlay);
    assert!(!nota.paused);
    assert!(resumed.changed && !resumed.stop);
    assert!(nota_advance_reels(&mut nota, 0.1));
    assert_eq!(nota.spin_left, 0.0, "подающая шайба стоит без плёнки");
    assert!(nota.spin_right < 0.0, "ведущая ось идёт против часовой");
    assert!((nota.spin_right.abs() - NOTA_REEL_SPEED_19 * 2.0).abs() < 1e-6);

    // Свободный Play тоже снимает паузу, оставшуюся от прошлого трека.
    let mut fresh = NotaState::new();
    fresh.power_on = true;
    fresh.paused = true;
    let press = nota_apply(&mut fresh, ButtonAction::NotaPlay);
    assert!(!fresh.paused);
    assert_eq!(fresh.transport, NotaTransport::Play);
    assert!(press.pressed && press.changed);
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
        NotaKey::ZeroZero,
        NotaKey::One,
        NotaKey::Two,
        NotaKey::Three,
        NotaKey::Four,
    ] {
        let press = nota_apply(&mut nota, ButtonAction::NotaKey(key));
        assert!(
            press.on_powered,
            "{key:?}: должен щёлкать on_powered_btn.mp3"
        );
        assert!(
            !press.pressed && !press.stop && !press.off_powered,
            "{key:?}: лишний звук"
        );
        assert!(!press.changed, "{key:?}: защёлки не должны меняться");
        assert_eq!(press.status, before, "{key:?}: состояние изменилось");
    }
}

#[test]
fn nota_stem_keys_latch_mutually_exclusive() {
    let mut nota = NotaState::new();
    nota_apply(&mut nota, ButtonAction::NotaPlay);

    // «1-4» защёлкивает вокал.
    let vocals = nota_apply(&mut nota, ButtonAction::NotaKey(NotaKey::OneFour));
    assert_eq!(vocals.status.stem, NotaStem::Vocals);
    assert!(vocals.on_powered && !vocals.pressed && !vocals.stop && vocals.changed);

    // «3-2» сразу перещёлкивает на инструментал.
    let inst = nota_apply(&mut nota, ButtonAction::NotaKey(NotaKey::ThreeTwo));
    assert_eq!(inst.status.stem, NotaStem::Instrumental);
    assert!(inst.on_powered && inst.changed);

    // Повторное нажатие активной клавиши отжимает её — возврат к миксу.
    let mix = nota_apply(&mut nota, ButtonAction::NotaKey(NotaKey::ThreeTwo));
    assert_eq!(mix.status.stem, NotaStem::Mix);
    assert!(mix.on_powered && mix.changed);

    // Свободная клавиша снова включает вокал, а чужая маленькая клавиша
    // защёлку не трогает.
    let back = nota_apply(&mut nota, ButtonAction::NotaKey(NotaKey::OneFour));
    assert_eq!(back.status.stem, NotaStem::Vocals);
    let other = nota_apply(&mut nota, ButtonAction::NotaKey(NotaKey::Two));
    assert_eq!(other.status.stem, NotaStem::Vocals);
    assert!(other.on_powered && !other.changed);

    // Транспорт и питание защёлку стема не сбрасывают.
    nota_apply(&mut nota, ButtonAction::NotaStop);
    assert_eq!(nota.status().stem, NotaStem::Vocals);
}

#[test]
fn nota_power_off_keeps_mechanics_clicking() {
    let mut nota = NotaState::new();
    // Прибор включён: дальше сеть выключается клавишей «СЕТЬ».
    nota.power_on = true;
    nota_apply(&mut nota, ButtonAction::NotaPlay);

    let off = nota_apply(&mut nota, ButtonAction::NotaPower);
    assert!(off.off_powered && !off.on_powered && off.changed && !off.status.power_on);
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
    assert!(!record.pressed && !record.changed);
    assert!(!record.status.record);

    // Включение питания ничего не сбрасывает: защёлки остаются как есть,
    // а запись снова доступна.
    let on = nota_apply(&mut nota, ButtonAction::NotaPower);
    assert!(on.on_powered && !on.off_powered && on.changed && on.status.power_on);
    assert_eq!(on.status.transport, NotaTransport::Next);
    assert!(!on.status.record && on.status.paused && !on.status.speed_19);
}

#[test]
fn nota_power_off_releases_record_latch() {
    let mut nota = NotaState::new();
    nota.power_on = true;
    let record = nota_apply(&mut nota, ButtonAction::NotaRecord);
    assert!(record.status.record);

    let off = nota_apply(&mut nota, ButtonAction::NotaPower);
    assert!(off.off_powered && off.changed && !off.status.record);
    assert!(!nota.recording);
}

#[test]
fn nota_panel_sprite_switches_between_three_power_states() {
    // Сеть выключена, механизм поднят: только узел, без подсветки.
    assert_eq!(
        nota_panel_sprite(false, true).map(|(name, _)| name),
        Some("nota_on_mechanism")
    );
    // Сеть включена, механизм опущен: только подсветка.
    assert_eq!(
        nota_panel_sprite(true, false).map(|(name, _)| name),
        Some("nota_on_effect")
    );
    // Сеть включена, механизм поднят: готовый слой с обоими элементами.
    assert_eq!(
        nota_panel_sprite(true, true).map(|(name, _)| name),
        Some("nota_on_effect_mechanism")
    );
    // Сеть выключена, механизм опущен: на панели ничего нет.
    assert_eq!(nota_panel_sprite(false, false), None);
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
fn nota_record_reels_run_forward_from_stopped_transport() {
    let mut nota = NotaState::new();
    nota.power_on = true;
    let record = nota_apply(&mut nota, ButtonAction::NotaRecord);
    assert!(record.status.record);
    assert_eq!(nota.transport, NotaTransport::None);
    assert!(nota_mechanism_lifted(&nota), "REC поднимает головки");
    assert!(nota_mechanism_moving(&nota), "катушки записи крутятся");

    assert!(nota_advance_reels(&mut nota, 0.1));
    assert!(nota.angle_left < 0.0 && nota.angle_right < 0.0);
    assert!((nota.spin_right.abs() - NOTA_REEL_SPEED_19 * 2.0).abs() < 1e-6);
    assert!((nota.angle_right.abs() - nota.angle_left.abs() * 4.0).abs() < 1e-4);
    assert!(nota.counter > 0.0);

    // 9,53 см/с вдвое медленнее и тоже только вперёд.
    nota_apply(&mut nota, ButtonAction::NotaSpeed9);
    let left_before = nota.angle_left;
    let counter_before = nota.counter;
    assert!(nota_advance_reels(&mut nota, 0.1));
    let half_turn = TAU / 2.0;
    let delta = (nota.angle_left - left_before + half_turn).rem_euclid(TAU) - half_turn;
    assert!(delta < 0.0, "запись всегда идёт вперёд");
    assert!(nota.spin_left > -NOTA_REEL_SPEED_19);
    assert!(nota.counter > counter_before);

    // Пауза и перемотка не останавливают и не разворачивают ленту записи.
    nota_apply(&mut nota, ButtonAction::NotaPause);
    nota_apply(&mut nota, ButtonAction::NotaPrev);
    let angle_before = nota.angle_left;
    assert!(nota_advance_reels(&mut nota, 0.1));
    let delta = (nota.angle_left - angle_before + half_turn).rem_euclid(TAU) - half_turn;
    assert!(delta < 0.0);
    assert!(nota.spin_right < 0.0);

    // Stop отпускает REC, и катушки доигрывают инерционный кивок.
    nota_apply(&mut nota, ButtonAction::NotaStop);
    assert!(!nota.recording);
    assert!(!nota_mechanism_lifted(&nota));
    assert!(nota_advance_reels(&mut nota, NOTA_WOBBLE_PERIOD));
    assert!(!nota_advance_reels(&mut nota, NOTA_WOBBLE_PERIOD));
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
    let mid_wrap = -((NOTA_COUNTER_DIGIT_Y[9] + NOTA_COUNTER_LOOP + NOTA_COUNTER_DIGIT_Y[0]) * 0.5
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
    assert!(press.on_powered && !press.pressed);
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
fn nota_noise_button_latches_and_releases() {
    // Клавиша СШП — защёлка: первое нажатие включает шумопонижение, второе
    // отжимает. Как у «СЕТИ», включение и отжатие щёлкают разными звуками
    // (`on_powered_btn.mp3` / `off_powered_btn.mp3`), а регулятор глубины
    // механический и от защёлки не зависит.
    let mut nota = NotaState::new();
    assert!(!nota.status().noise);
    let on = nota_apply(&mut nota, ButtonAction::NotaNoise);
    assert!(
        on.on_powered && !on.pressed && !on.off_powered,
        "включение СШП должно щёлкать on_powered_btn.mp3"
    );
    assert!(on.changed);
    assert!(nota.status().noise);
    assert!(nota.noise_on);

    let off = nota_apply(&mut nota, ButtonAction::NotaNoise);
    assert!(
        off.off_powered && !off.pressed && !off.on_powered,
        "отжатие СШП должно щёлкать off_powered_btn.mp3"
    );
    assert!(off.changed);
    assert!(!nota.status().noise);

    // Защёлка — чистая механика: работает и у обесточенного прибора.
    nota.power_on = false;
    nota.transport = NotaTransport::None;
    let again = nota_apply(&mut nota, ButtonAction::NotaNoise);
    assert!(again.status.noise);

    // Положение регулятора переживает нажатия клавиши: пятая ручка панели
    // отвечает только за глубину.
    assert_eq!(NOTA_KNOBS.len(), 5);
    assert_eq!(NOTA_KNOBS[4].sprite, "nota_noise_reg");
    nota.set_knob_level(4, 0.3);
    nota_apply(&mut nota, ButtonAction::NotaNoise);
    assert_eq!(nota.knob_level(4), 0.3);
}

#[test]
fn nota_without_tape_turns_only_the_driving_spindle() {
    // Пустой плейлист — магнитофон без катушек и без плёнки: клавиша Play
    // защёлкивается и поднимает механизм, спрайты катушек и ленты не
    // рисуются, но прижимные шайбы с винтами остаются на приборе. Плёнки
    // нет — оси ничем не связаны, поэтому работает только принимающий
    // узел, а подающая шайба стоит.
    let mut nota = NotaState::new();
    nota.has_tracks = false;
    nota.power_on = true;
    let press = nota_apply(&mut nota, ButtonAction::NotaPlay);
    assert_eq!(press.status.transport, NotaTransport::Play);
    assert!(nota_mechanism_lifted(&nota));
    assert!(nota_mechanism_moving(&nota));

    assert!(nota_advance_reels(&mut nota, 0.1));
    assert_eq!(
        nota.spin_left, 0.0,
        "подающую шайбу крутит плёнка, а её нет"
    );
    assert!(nota.spin_right < 0.0, "приёмная ось идёт против часовой");
    assert_eq!(nota.angle_left, 0.0, "левая ось стоит вхолостую");
    assert_ne!(nota.angle_right, 0.0);
    // Обороты те же, что у принимающей катушки на воспроизведении.
    assert!((nota.spin_right.abs() - NOTA_REEL_SPEED_19 * 2.0).abs() < 1e-6);
    // Ленты нет — счётчик стоит: он считает метраж, а не обороты вала.
    assert_eq!(nota.counter, 0.0);

    // Rewind: ленту тянет назад левый узел, правая шайба стоит.
    nota.angle_left = 0.0;
    nota.angle_right = 0.0;
    nota.transport = NotaTransport::Prev;
    assert!(nota_advance_reels(&mut nota, 0.01));
    assert!(nota.spin_left > 0.0 && nota.spin_right == 0.0);
    assert!(nota.angle_left > 0.0 && nota.angle_right == 0.0);
    let rewind_left = nota.spin_left.abs();

    // FF: работает правая ось, и с той же скоростью, что левая на Rewind:
    // без катушек рулоны не отличаются по диаметру.
    nota.angle_left = 0.0;
    nota.angle_right = 0.0;
    nota.transport = NotaTransport::Next;
    assert!(nota_advance_reels(&mut nota, 0.01));
    assert_eq!(nota.spin_left, 0.0, "на прямом ходе левая ось стоит");
    assert!(nota.angle_left == 0.0 && nota.angle_right != 0.0);
    assert!((nota.spin_right.abs() - rewind_left).abs() < 1e-4);
    // И это именно перемоточные обороты правой катушки: та же скорость,
    // с которой она идёт на перемотке с лентой.
    let wind = NOTA_REEL_SPEED_19 * 2.0 * NOTA_WIND_FACTOR;
    assert!((nota.spin_right.abs() - wind).abs() < 1e-3);

    // Пауза останавливает ось так же, как катушки: кивок, потом покой.
    nota.transport = NotaTransport::Play;
    nota.paused = true;
    assert!(nota_advance_reels(&mut nota, 0.1));
    assert_eq!((nota.spin_left, nota.spin_right), (0.0, 0.0));
    assert!(!nota_advance_reels(&mut nota, NOTA_WOBBLE_PERIOD));

    // Трек появился — лента заправлена: пошли обе катушки, счётчик ожил.
    nota.paused = false;
    nota.has_tracks = true;
    assert!(nota_advance_reels(&mut nota, 0.1));
    assert!(nota.spin_left < 0.0 && nota.spin_right < 0.0);
    assert_ne!(nota.counter, 0.0);
}

#[test]
fn nota_recording_on_empty_playlist_shows_reels_immediately() {
    // Пустой плейлист — магнитофон без катушек, но REC заправляет ленту:
    // катушки и плёнка появляются сразу по нажатию «ЗАПИСЬ», обе катушки
    // идут вперёд, а счётчик считает метраж записи.
    let mut nota = NotaState::new();
    nota.has_tracks = false;
    nota.power_on = true;
    assert!(!nota_has_tape(&nota));

    let record = nota_apply(&mut nota, ButtonAction::NotaRecord);
    assert!(record.status.record);
    assert!(nota_has_tape(&nota), "REC должен сразу показать катушки");

    assert!(nota_advance_reels(&mut nota, 0.1));
    assert!(nota.spin_left < 0.0, "подающая катушка идёт вперёд");
    assert!(nota.spin_right < 0.0, "принимающая катушка идёт вперёд");
    assert!((nota.spin_right.abs() - NOTA_REEL_SPEED_19 * 2.0).abs() < 1e-6);
    assert!(nota.counter > 0.0, "счётчик идёт вместе с лентой записи");

    // Stop снимает REC: на пустом плейлисте лента снова исчезает.
    nota_apply(&mut nota, ButtonAction::NotaStop);
    assert!(!nota_has_tape(&nota));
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
fn stem_gate_holds_reels_and_counts_down_to_completion() {
    // Подготовка стемов: катушки стоят, счётчик одометром ведёт обратный
    // отсчёт к остатку в секундах, затем держит «000» `NOTA_STEM_HOLD`
    // секунд и отпускает.
    let mut nota = NotaState::new();
    nota.counter = 312.0;
    nota.stem_preparing = true;
    nota.stem_target = 55.0;
    nota.stem_target_smooth = nota.counter;

    // Первый кадр: катушки заперты, счётчик поехал к 55 (обратный отсчёт).
    assert!(!nota_stem_gate(&mut nota, 0.1));
    assert!(nota.counter < 312.0 && nota.counter > 55.0);
    for _ in 0..60 {
        nota_stem_gate(&mut nota, 0.1);
    }
    assert!(
        (nota.counter - 55.0).abs() < 0.01,
        "счётчик встал на {}",
        nota.counter
    );

    // Завершение сепарации: «000» держат `NOTA_STEM_HOLD` секунд.
    nota.stem_preparing = false;
    nota.stem_hold = NOTA_STEM_HOLD;
    assert!(!nota_stem_gate(&mut nota, 0.1));
    // 200 кадров по 0.01 с — дольше удержания, но счётчик успевает доехать.
    for _ in 0..200 {
        nota_stem_gate(&mut nota, 0.01);
    }
    assert!(
        nota.counter.abs() < 0.01,
        "удержание не довело до «000»: {}",
        nota.counter
    );

    // Удержание истекло: катушки свободны, гейт счётчик больше не трогает.
    let before = nota.counter;
    assert!(nota_stem_gate(&mut nota, 0.1));
    assert_eq!(nota.counter, before);
}

#[test]
fn stem_counter_glides_smoothly_and_independent_of_frame_rate() {
    // Счётчик едет к цели пружиной: без скачков за кадр, монотонно, и
    // траектория почти не зависит от частоты кадров (16 мс против 33 мс).
    let simulate = |dt: f32, steps: usize| -> (Vec<f32>, f32, f32) {
        let mut nota = NotaState::new();
        nota.counter = 100.0;
        nota.stem_preparing = true;
        nota.stem_target = 100.0;
        nota.stem_target_smooth = 100.0;
        // Дали счётчику устояться и резко сменили оценку остатка.
        nota.stem_target = 30.0;
        let mut max_step = 0.0f32;
        let mut previous = nota.counter;
        let mut samples = Vec::with_capacity(steps);
        for _ in 0..steps {
            assert!(!nota_stem_gate(&mut nota, dt));
            let step = (nota.counter - previous).abs();
            max_step = max_step.max(step);
            // Назад (вверх) счётчик не откатывается: цель всё время ниже.
            assert!(nota.counter <= previous + 1e-5);
            previous = nota.counter;
            samples.push(nota.counter);
        }
        (samples, max_step, nota.stem_velocity)
    };
    let (fast, fast_step, _) = simulate(1.0 / 60.0, 240);
    let (slow, slow_step, _) = simulate(1.0 / 30.0, 120);
    // За один 16-мс кадр счётчик сдвигается плавно, не прыгает на десятки.
    assert!(
        fast_step < 4.0,
        "слишком большой шаг счётчика за кадр: {fast_step}"
    );
    assert!(slow_step < 8.0);
    // Через четыре секунды оба режима пришли к одной точке.
    let fast_end = *fast.last().unwrap();
    let slow_end = *slow.last().unwrap();
    assert!(
        (fast_end - 30.0).abs() < 0.01 && (slow_end - 30.0).abs() < 0.01,
        "не доехали до цели: {fast_end} / {slow_end}"
    );
    // Промежуточные точки тоже близки (разница не больше доли цифры).
    for (i, slow_value) in slow.iter().enumerate() {
        // Один кадр 30 Гц — ровно два кадра 60 Гц.
        let fast_value = fast[i * 2 + 1];
        assert!(
            (fast_value - slow_value).abs() < 0.1,
            "кадры {i}: 60 Гц {fast_value}, 30 Гц {slow_value}"
        );
    }
}

#[test]
fn stem_counter_damps_staircase_target_without_reversing() {
    // Прогресс приходит ступеньками: оценка остатка то подрастает, то
    // падает, но сглаженная цель и пружина ведут счётчик плавно, без
    // рывков скорости на каждой ступеньке.
    let mut nota = NotaState::new();
    nota.counter = 80.0;
    nota.stem_preparing = true;
    nota.stem_target = 80.0;
    nota.stem_target_smooth = 80.0;
    let mut previous = nota.counter;
    let mut previous_step = 0.0f32;
    let mut reversals = 0;
    for frame in 0..180 {
        // Каждые ~0.4 с оценка скачет вниз на 4 с, между скачками чуть растёт.
        if frame % 24 == 0 {
            nota.stem_target -= 4.0;
        } else {
            nota.stem_target += 0.05;
        }
        assert!(!nota_stem_gate(&mut nota, 1.0 / 60.0));
        let step = nota.counter - previous;
        // Ускорение ограничено: разница шагов соседних кадров мала.
        assert!(
            (step - previous_step).abs() < 1.0,
            "рывок скорости на кадре {frame}: {previous_step} → {step}"
        );
        if step > 1e-4 {
            reversals += 1;
        }
        previous_step = step;
        previous = nota.counter;
    }
    assert!(reversals <= 1, "счётчик дёргался назад {reversals} раз");
}

#[test]
fn nota_mechanism_moves_while_stem_counter_counts() {
    // Пока идёт подготовка стемов (и удержание «000»), окно «Ноты» должно
    // просыпаться на кадр счётчика, даже если транспорт стоит на паузе.
    let mut nota = NotaState::new();
    nota.power_on = true;
    nota.has_tracks = true;
    nota.transport = NotaTransport::Play;
    nota.paused = true;
    assert!(!nota_mechanism_moving(&nota));
    nota.stem_preparing = true;
    assert!(nota_mechanism_moving(&nota));
    nota.stem_preparing = false;
    nota.stem_hold = NOTA_STEM_HOLD;
    assert!(nota_mechanism_moving(&nota));
    nota.stem_hold = 0.0;
    assert!(!nota_mechanism_moving(&nota));
}
