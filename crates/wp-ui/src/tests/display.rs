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
