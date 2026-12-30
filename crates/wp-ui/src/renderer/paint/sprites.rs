//! Сборка спрайтов: фон, кнопки, кассета, «Нота» и индикаторы.

use super::*;

impl Renderer {
    pub(crate) fn rebuild_sprites(&mut self) {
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
                    // Плёнка лежит над корпусом и под катушками, поэтому её
                    // ветви рисуются здесь: после фона и до катушек. Плёнка
                    // намотана на катушки — на пустом магнитофоне нет ни того,
                    // ни другого (см. [`nota_has_tape`]).
                    if nota_has_tape(nota) {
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
                    // Верхняя панель — три готовых состояния из PSD:
                    //  * сеть выключена, механизм поднят —
                    //    `on_mechanism_without_power_supply`;
                    //  * сеть включена, механизм опущен —
                    //    `on_effect без включения механизма`;
                    //  * сеть включена, механизм поднят —
                    //    `on_effect с включенным механизмом`.
                    // Слой с механизмом уже содержит и узел, и подсветку,
                    // поэтому отдельно `nota_on_mechanism` под ним не нужен.
                    let mechanism = nota_mechanism_lifted(nota);
                    if let Some((name, rect)) = nota_panel_sprite(nota.power_on, mechanism) {
                        push_sprite_alpha(
                            &mut draws,
                            &mut vertices,
                            &self.sprites,
                            self.design_size,
                            name.to_owned(),
                            rect,
                        );
                    }
                    if nota.power_on {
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
                        // Блик света лежит поверх диска и НЕ вращается вместе
                        // с ручкой: отражение на металле зависит от положения
                        // корпуса, а не от поворота метки (как блик строб-ручки
                        // у винилового проигрывателя).
                        push_sprite_alpha(
                            &mut draws,
                            &mut vertices,
                            &self.sprites,
                            self.design_size,
                            "nota_reg_glare".to_owned(),
                            knob.glare,
                        );
                    }
                }
            }
            WindowKind::Vinyl | WindowKind::VinylDj => {
                let dj = self.kind == WindowKind::VinylDj;
                if let Some(vinyl) = self.vinyl.as_ref() {
                    let disk_pivot = vinyl_disk_pivot_for(self.kind);
                    // Опорный диск виден и без пластинки: это вертушка
                    // проигрывателя, её ничего не закрывает. Диск вращается
                    // вместе с пластинкой (тот же угол и ось шпинделя).
                    push_sprite_alpha_rotated(
                        &mut draws,
                        &mut vertices,
                        &self.sprites,
                        self.design_size,
                        "vinyl_platter".to_owned(),
                        VINYL_PLATTER,
                        disk_pivot,
                        vinyl.angle,
                    );
                    // Регулятор скорости (OFF/33/45) стоит на панели рядом с
                    // опорным диском. Пока прибор обесточен, лампа погашена;
                    // при включении загорается синим. Рисуется ДО пластинки:
                    // край диска перекрывает часть свечения, как в PSD.
                    let speed_control = if vinyl.power_on {
                        "speed_control_light_on"
                    } else {
                        "speed_control_light_off"
                    };
                    push_sprite_alpha(
                        &mut draws,
                        &mut vertices,
                        &self.sprites,
                        self.design_size,
                        speed_control.to_owned(),
                        VINYL_SPEED_CONTROL,
                    );
                    // Ручка строуба (pitch): крутится вокруг своего центра,
                    // поэтому напечатанная на ней шкала OFF…ON поворачивается.
                    push_sprite_alpha_rotated(
                        &mut draws,
                        &mut vertices,
                        &self.sprites,
                        self.design_size,
                        "vinyl_strobe_knob".to_owned(),
                        VINYL_STROBE_KNOB,
                        vinyl_strobe_knob_pivot(),
                        vinyl.pitch_angle(),
                    );
                    // Блик — отражение света на металле: он НЕ вращается вместе
                    // с ручкой и всегда лежит в исходном прямоугольнике.
                    push_sprite_alpha(
                        &mut draws,
                        &mut vertices,
                        &self.sprites,
                        self.design_size,
                        "vinyl_strobe_knob_glint".to_owned(),
                        VINYL_STROBE_KNOB_GLINT,
                    );
                    // Пластинка лежит на опорном диске и крутится вокруг
                    // шпинделя; без диска в плейлисте её нет вовсе.
                    if vinyl.has_tracks {
                        push_sprite_alpha_rotated(
                            &mut draws,
                            &mut vertices,
                            &self.sprites,
                            self.design_size,
                            "vinyl_disk".to_owned(),
                            if dj { DJ_DISK } else { VINYL_DISK },
                            disk_pivot,
                            vinyl.angle,
                        );
                        // Блик на пластинке — отражение света: он НЕ вращается
                        // вместе с диском и всегда лежит в исходном
                        // прямоугольнике (слой `блик_disk`). Без пластинки блик
                        // не рисуется, чтобы не висеть над пустым опорным диском.
                        push_sprite_alpha(
                            &mut draws,
                            &mut vertices,
                            &self.sprites,
                            self.design_size,
                            "vinyl_disk_glint".to_owned(),
                            if dj { DJ_DISK_GLINT } else { VINYL_DISK_GLINT },
                        );
                        // Площадка названия — часть этикетки основного
                        // «винила»: надпись написана на пластинке, поэтому
                        // площадка и текст поверх неё крутятся вместе с диском
                        // вокруг шпинделя. У DJ-вертушки этикетка без названия.
                        if !dj {
                            push_sprite_alpha_rotated(
                                &mut draws,
                                &mut vertices,
                                &self.sprites,
                                self.design_size,
                                "vinyl_track_title".to_owned(),
                                VINYL_TRACK_TITLE,
                                disk_pivot,
                                vinyl.angle,
                            );
                        }
                    }
                    // Шпиндель держит пластинку, поэтому лежит поверх диска.
                    push_sprite_alpha(
                        &mut draws,
                        &mut vertices,
                        &self.sprites,
                        self.design_size,
                        "vinyl_spindle".to_owned(),
                        VINYL_SPINDLE,
                    );
                    // Базовые детали тонарма: база, защёлка и сам тонарм.
                    // Пока защёлка закрыта, она лежит ПОВЕРХ тонарма и
                    // накрывает его у стойки. Как только защёлка открывается,
                    // она уходит ПОД тонарм, и рука рисуется поверх неё.
                    push_sprite_alpha(
                        &mut draws,
                        &mut vertices,
                        &self.sprites,
                        self.design_size,
                        "vinyl_mechanism".to_owned(),
                        VINYL_MECHANISM,
                    );
                    if vinyl.fixator_open {
                        push_sprite_alpha(
                            &mut draws,
                            &mut vertices,
                            &self.sprites,
                            self.design_size,
                            "vinyl_fixator_open".to_owned(),
                            VINYL_FIXATOR_OPEN,
                        );
                    }
                    if dj {
                        if vinyl.power_on {
                            // DJ: готовый слой тонарма на пластинке (без
                            // поворота — он уже нарисован в этом положении).
                            push_sprite_alpha(
                                &mut draws,
                                &mut vertices,
                                &self.sprites,
                                self.design_size,
                                "vinyl_tonarm_on".to_owned(),
                                DJ_TONARM_ON,
                            );
                        } else {
                            push_sprite_alpha_rotated(
                                &mut draws,
                                &mut vertices,
                                &self.sprites,
                                self.design_size,
                                "vinyl_tonarm".to_owned(),
                                VINYL_TONARM,
                                VINYL_TONEARM_PIVOT,
                                0.0,
                            );
                        }
                    } else {
                        push_sprite_alpha_rotated(
                            &mut draws,
                            &mut vertices,
                            &self.sprites,
                            self.design_size,
                            "vinyl_tonarm".to_owned(),
                            VINYL_TONARM,
                            VINYL_TONEARM_PIVOT,
                            vinyl.arm_angle,
                        );
                    }
                    push_sprite_alpha(
                        &mut draws,
                        &mut vertices,
                        &self.sprites,
                        self.design_size,
                        "vinyl_under_tonarm".to_owned(),
                        VINYL_UNDER_TONARM,
                    );
                    if !vinyl.fixator_open {
                        push_sprite_alpha(
                            &mut draws,
                            &mut vertices,
                            &self.sprites,
                            self.design_size,
                            "vinyl_fixator_closed".to_owned(),
                            VINYL_FIXATOR_CLOSED,
                        );
                    }
                    // Бегунок громкости едет по шкале VOLUME от текущего
                    // уровня: уровень общий с аудиодвижком.
                    push_sprite_alpha(
                        &mut draws,
                        &mut vertices,
                        &self.sprites,
                        self.design_size,
                        "vinyl_volume_thumb".to_owned(),
                        vinyl_volume_thumb_rect(self.display.volume),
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
        // Главное окно живёт ровно в design-пикселях, поэтому кнопки рисуются
        // по видимой части спрайта: 1:1, без растяжения, поля PNG не мешают.
        // В плейлисте часть кнопок исторически описана зоной шире полотна PNG
        // (`pl_btn_close`: 46×46 в зоне 50×47), поэтому там спрайт подгоняется
        // по пропорциям и центрируется внутри зоны — как и раньше.
        let by_alpha = matches!(
            self.kind,
            WindowKind::Main | WindowKind::Nota | WindowKind::Vinyl | WindowKind::VinylDj
        );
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
}
