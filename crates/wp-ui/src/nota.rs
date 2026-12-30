//! «Нота-202»: состояние механизма, кнопки, катушки и регуляторы.

use super::*;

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
/// «1-4» и «3-2» — взаимоисключающие защёлки выбора стема (вокал или
/// инструментал), как переключатели дорожек на оригинальном магнитофоне.
/// «00» — клавиша сохранения обработанных стемов в «Загрузки» (побочное
/// действие выполняет приложение, самой защёлки у неё нет). Остальные
/// клавиши — чистая механика: только щёлкают (`on_powered_btn.mp3`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotaKey {
    /// «1-4» — дорожки 1–4: только вокал.
    OneFour,
    /// «3-2» — дорожки 3–2: только инструментал.
    ThreeTwo,
    /// «00» (слой `oo`) — сохранить обработанные стемы в «Загрузки».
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

/// Защёлка клавиш дорожек: только вокал («1-4»), только инструментал
/// («3-2») или полный микс, когда обе клавиши отжаты.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NotaStem {
    #[default]
    Mix,
    Vocals,
    Instrumental,
}

/// Снимок механических защёлок «Ноты» для приложения.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotaStatus {
    pub power_on: bool,
    pub record: bool,
    pub transport: NotaTransport,
    pub paused: bool,
    pub speed_19: bool,
    /// Защёлкнута клавиша СШП: шумопонижение включено.
    pub noise: bool,
    /// Выбранная дорожка: микс, только вокал или только инструментал.
    pub stem: NotaStem,
}

impl Default for NotaStatus {
    fn default() -> Self {
        Self {
            power_on: false,
            record: false,
            transport: NotaTransport::None,
            paused: false,
            speed_19: true,
            noise: false,
            stem: NotaStem::Mix,
        }
    }
}

/// Что произошло после нажатия клавиши «Ноты».
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NotaPress {
    /// Щёлкнуть `pressed.mp3` (большие клавиши, кроме Stop, «СЕТИ» и СШП).
    pub pressed: bool,
    /// Щёлкнуть `stop.mp3` (остановка занятого механизма или переключение
    /// транспорта).
    pub stop: bool,
    /// Щёлкнуть `on_powered_btn.mp3` (включение «СЕТИ», включение СШП,
    /// сброс счётчика, маленькие клавиши и Stop при свободном механизме).
    pub on_powered: bool,
    /// Щёлкнуть `off_powered_btn.mp3` (выключение «СЕТИ», отжатие СШП).
    pub off_powered: bool,
    /// Состояние защёлок после нажатия.
    pub status: NotaStatus,
    /// Изменилось ли состояние (нужен пересинхрон аудио).
    pub changed: bool,
}

/// Состояние мини-окна «Нота-203».
pub(crate) struct NotaState {
    pub(crate) angle_left: f32,
    pub(crate) angle_right: f32,
    /// Угловые скорости катушек на последнем кадре вращения. По ним мотор
    /// «отпускают»: катушка получает инерционный кивок в свою сторону.
    pub(crate) spin_left: f32,
    pub(crate) spin_right: f32,
    /// Подписанная амплитуда инерционного кивка каждой катушки.
    ///
    /// Знак задаёт первый выброс (против хода ленты), поэтому амплитуды
    /// хранятся отдельно от углов: [`nota_advance_reels`] прибавляет к углу
    /// только приращение кивка и не путает его с накопленным оборотом.
    pub(crate) wobble_left: f32,
    pub(crate) wobble_right: f32,
    /// Время с момента остановки. `>= NOTA_WOBBLE_PERIOD` — кивок доигран.
    pub(crate) wobble_time: f32,
    /// Положение регуляторов «СПРОИЗВЕДЕНИЕ» каналов I и II (0..1).
    ///
    /// Это уровни каналов поверх общей громкости плеера, поэтому по умолчанию
    /// они полные: аудиодвижок один на все окна, и нулевой уровень в мини-режиме
    /// заглушил бы и главное окно.
    pub(crate) play_levels: [f32; 2],
    /// Положение регуляторов «ЗАПИСЬ» каналов I и II (0..1).
    ///
    /// Усиление входного сигнала микрофона до записи и VU-метра: ручки
    /// действуют в реальном времени, не трогая воспроизведение.
    pub(crate) record_levels: [f32; 2],
    /// Выбранная дорожка: защёлка «1-4» (вокал) или «3-2» (инструментал).
    pub(crate) stem: NotaStem,
    /// Клавиша СШП защёлкнута: шумопонижение включено.
    pub(crate) noise_on: bool,
    /// Глубина СШП по регулятору «СШП» (0..1). 1.0 — полная кривая декодера
    /// Dolby B (до −10 дБ на высоких), 0.0 — фильтр прозрачен.
    pub(crate) noise_level: f32,
    /// Лента заправлена: в плейлисте есть хотя бы один трек.
    ///
    /// Пустой магнитофон — это прибор без катушек и без плёнки: их спрайты не
    /// рисуются, мотору нечего крутить, а счётчик стоит. Состояние ведёт
    /// приложение по плейлисту (см. `Renderer::set_nota_tracks`). Исключение —
    /// идущая запись: REC сразу заправляет ленту, даже если плейлист пуст
    /// (см. [`nota_has_tape`]).
    pub(crate) has_tracks: bool,
    /// Локальное питание окна: лампа, шкалы и катушки.
    pub(crate) power_on: bool,
    /// Выбрана скорость 19,05 см/с (иначе 9,53).
    pub(crate) speed_19: bool,
    /// Кнопка «запись» зафиксирована.
    pub(crate) recording: bool,
    /// Защёлка транспорта Prev/Play/Next.
    pub(crate) transport: NotaTransport,
    /// Пауза-защёлка: Play при этом остаётся нажатым.
    pub(crate) paused: bool,
    /// Показание ленточного счётчика в цифрах (0..1000).
    ///
    /// Дробная часть — это текущий угол поворота лент: целая часть задаёт
    /// цифру, дробная — насколько она сдвинута к следующей. Счётчик идёт от
    /// правой (принимающей) катушки: вперёд — вверх, при Rewind — назад.
    pub(crate) counter: f32,
    /// Фоновая сепарация стемов готовит трек («1-4»/«3-2»): катушки «Ноты»
    /// стоят, а счётчик ведёт обратный отсчёт до завершения сепарации.
    /// Состояние синхронизирует приложение из атомиков AudioDriver.
    pub(crate) stem_preparing: bool,
    /// Целевое значение обратного отсчёта — остаток в секундах (0..999),
    /// к которому одометром докручивается счётчик ([`nota_stem_gate`]).
    pub(crate) stem_target: f32,
    /// Сглаженная цель одометра: к ней тянется пружина счётчика. Сырая
    /// оценка остатка меняется ступеньками на границах чанков, сглаживание
    /// убирает рывки скорости.
    pub(crate) stem_target_smooth: f32,
    /// Скорость одометра при подготовке стемов (цифр в секунду): вместе с
    /// `counter` образует состояние критически демпфированной пружины, чтобы
    /// счётчик плавно разгонялся и тормозил без рывков.
    pub(crate) stem_velocity: f32,
    /// Секунды удержания «000» после завершения сепарации: пока не истекли,
    /// катушки продолжают стоять, а счётчик держит «000».
    pub(crate) stem_hold: f32,
}

impl NotaState {
    pub(crate) fn new() -> Self {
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
            stem: NotaStem::Mix,
            // СШП выключена: клавиша отжата, но регулятор уже стоит на полной
            // глубине, чтобы включение сразу давало стандартную кривую.
            noise_on: false,
            noise_level: 1.0,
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
            stem_preparing: false,
            stem_target: 0.0,
            stem_target_smooth: 0.0,
            stem_velocity: 0.0,
            stem_hold: 0.0,
        }
    }

    pub(crate) fn status(&self) -> NotaStatus {
        NotaStatus {
            power_on: self.power_on,
            record: self.recording,
            transport: self.transport,
            paused: self.paused,
            speed_19: self.speed_19,
            noise: self.noise_on,
            stem: self.stem,
        }
    }

    /// Положение регулятора `index` из [`NOTA_KNOBS`] (0..1).
    pub(crate) fn knob_level(&self, index: usize) -> f32 {
        let Some(spec) = NOTA_KNOBS.get(index) else {
            return 0.0;
        };
        match spec.target {
            NotaKnobTarget::Record(channel) => self.record_levels[channel],
            NotaKnobTarget::Play(channel) => self.play_levels[channel],
            NotaKnobTarget::Noise => self.noise_level,
        }
    }

    /// Ставит регулятор `index` из [`NOTA_KNOBS`] в положение 0..1.
    pub(crate) fn set_knob_level(&mut self, index: usize, level: f32) {
        let Some(spec) = NOTA_KNOBS.get(index) else {
            return;
        };
        let level = level.clamp(0.0, 1.0);
        match spec.target {
            NotaKnobTarget::Record(channel) => self.record_levels[channel] = level,
            NotaKnobTarget::Play(channel) => self.play_levels[channel] = level,
            NotaKnobTarget::Noise => self.noise_level = level,
        }
    }
}

/// Механическая логика клавиш «Ноты».
///
/// Вынесена из `Renderer`, чтобы её можно было проверять без GPU. Клавиши —
/// механика: они щёлкают и защёлкиваются независимо от питания. Обесточены
/// только звук и мотор, поэтому вращение катушек проверяет
/// [`nota_advance_reels`], а не эта функция.
pub(crate) fn nota_apply(nota: &mut NotaState, action: ButtonAction) -> NotaPress {
    let before = nota.status();
    let mut press = NotaPress {
        status: before,
        ..NotaPress::default()
    };

    if action == ButtonAction::NotaPower {
        nota.power_on = !nota.power_on;
        // Включение и выключение сети щёлкают разными звуками.
        if nota.power_on {
            press.on_powered = true;
        } else {
            // Обесточенный магнитофон не может продолжать запись: защёлка
            // REC снимается вместе с питанием.
            nota.recording = false;
            press.off_powered = true;
        }
    } else {
        match action {
            ButtonAction::NotaRecord => {
                // Запись возможна только под питанием и только с свободной
                // защёлки: повторное нажатие или нажатие на обесточенном
                // приборе ничего не меняет и не щёлкает.
                if nota.power_on && !nota.recording {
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
                // Play снимает паузу: иначе клавиша защёлкивается, а лента
                // продолжает стоять, и музыки нет (пауза могла остаться от
                // прошлого трека или от Stop). Перемотку это не трогает.
                if action == ButtonAction::NotaPlay {
                    nota.paused = false;
                }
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
                // Останавливать есть что, только если что-то занято:
                // защёлкнута запись или клавиша транспорта (rew/play/next).
                // Когда все свободны, механизму останавливать нечего, и
                // Stop щёлкает тихим звуком «маленькой клавиши».
                let engaged = nota.recording || nota.transport != NotaTransport::None;
                if engaged {
                    press.stop = true;
                } else {
                    press.on_powered = true;
                }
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
            ButtonAction::NotaKey(key) => {
                // «1-4» и «3-2» — взаимоисключающие защёлки выбора дорожки:
                // нажатие активной клавиши отжимает её (возврат к миксу),
                // нажатие другой перещёлкивает на неё. «00» сохраняет
                // обработанные стемы (действие в приложении) и, как
                // остальные маленькие клавиши, только щёлкает здесь.
                match key {
                    NotaKey::OneFour => {
                        nota.stem = if nota.stem == NotaStem::Vocals {
                            NotaStem::Mix
                        } else {
                            NotaStem::Vocals
                        };
                    }
                    NotaKey::ThreeTwo => {
                        nota.stem = if nota.stem == NotaStem::Instrumental {
                            NotaStem::Mix
                        } else {
                            NotaStem::Instrumental
                        };
                    }
                    _ => {}
                }
                press.on_powered = true;
            }
            ButtonAction::NotaCounterReset => {
                // Сброс — механическая кнопка: счётчик возвращается в «000»,
                // а щелчок звучит независимо от того, было ли что сбрасывать.
                nota.counter = 0.0;
                press.on_powered = true;
            }
            ButtonAction::NotaNoise => {
                // СШП — защёлка: нажали — включилась, нажали ещё раз —
                // отжалась. Как у «СЕТИ», включение и отжатие щёлкают
                // разными звуками (`on_powered_btn.mp3` / `off_powered_btn.mp3`).
                nota.noise_on = !nota.noise_on;
                if nota.noise_on {
                    press.on_powered = true;
                } else {
                    press.off_powered = true;
                }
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
/// Слой `on_mechanism_without_power_supply` приводится в движение защёлками
/// Play и REC, а не питанием: прижимной ролик и головки поднимаются механикой,
/// и в оригинале их видно даже с выключенной сетью. Prev/Next механизм не
/// поднимают — при перемотке лента отведена от головок, а пауза клавишу Play
/// не отпускает, поэтому механизм на паузе остаётся поднятым. REC поднимает
/// головки сам, даже если транспорт до этого стоял.
pub(crate) fn nota_mechanism_lifted(nota: &NotaState) -> bool {
    nota.recording || nota.transport == NotaTransport::Play
}

/// Спрайт верхней панели по питанию и защёлке Play.
///
/// В PSD лежат три готовых состояния, и они взаимоисключающие:
/// выключенная сеть с поднятым механизмом, включённая сеть с опущенным
/// механизмом и включённая сеть с поднятым. Слой с механизмом уже содержит
/// подсветку, поэтому два спрайта одновременно не рисуются. Выключенная сеть
/// с опущенным механизмом — это голый фон, спрайта нет.
pub(crate) fn nota_panel_sprite(
    power_on: bool,
    mechanism: bool,
) -> Option<(&'static str, [f32; 4])> {
    match (power_on, mechanism) {
        (true, true) => Some(("nota_on_effect_mechanism", NOTA_ON_EFFECT_MECHANISM)),
        (true, false) => Some(("nota_on_effect", NOTA_ON_EFFECT)),
        (false, true) => Some(("nota_on_mechanism", NOTA_ON_MECHANISM)),
        (false, false) => None,
    }
}

/// Заправлена ли лента на магнитофоне: катушки и плёнка на месте.
///
/// Обычно лента появляется вместе с первым треком плейлиста, но защёлка REC
/// заправляет её сразу: запись идёт на плёнку, поэтому катушки и счётчик
/// должны работать с первого же нажатия «ЗАПИСЬ», даже на пустом плейлисте.
pub(crate) fn nota_has_tape(nota: &NotaState) -> bool {
    nota.has_tracks || nota.recording
}

/// Вращение катушек по текущей защёлке транспорта.
///
/// Положительный угол — по часовой стрелке (ось Y направлена вниз), значит
/// прямой ход — отрицательные углы, против часовой стрелки. Лента идёт от
/// подающей катушки к принимающей, поэтому обе катушки всегда крутятся в одну
/// сторону, а быстрее идёт принимающая: при Play/FF это правая (её рулон
/// тоньше — в четыре раза быстрее левой), при Rewind — левая. Перемотка крутит
/// катушки в двадцать один раз быстрее воспроизведения. Запись (REC) — тоже
/// рабочий ход ленты: даже со свободным транспортом катушки идут вперёд с
/// выбранной скоростью, как при Play. Остановка не обрывает вращение
/// мгновенно: [`nota_settle_reels`] доигрывает инерционный кивок.
///
/// Катушек может и не быть: на пустом плейлисте их спрайты не рисуются, но
/// прижимные шайбы с винтами остаются на приборе. Плёнки нет — оси ничем не
/// связаны, поэтому крутится только тот узел, который ведёт ленту: на Play и
/// FF — правая (принимающая) ось, на Rewind — левая. Скорость у неё та же,
/// что у ведущей катушки с лентой: на Play — обороты приёмного узла, на
/// перемотке — перемоточные. Подающая шайба стоит: её тянет плёнка, а не
/// мотор, и без ленты ей нечего передавать. Счётчик тоже стоит: он считает
/// метраж протянутой ленты, а не обороты вала. Идущая запись — исключение:
/// REC сам заправляет ленту (см. [`nota_has_tape`]), и обе катушки со
/// счётчиком работают как при Play с лентой.
pub(crate) fn nota_advance_reels(nota: &mut NotaState, dt_secs: f32) -> bool {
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
    // REC — это тоже рабочий ход ленты: защёлка записи сама запускает
    // механизм и тянет ленту вперёд с выбранной скоростью, даже если
    // транспорт до этого стоял. Пауза запись не останавливает, а перемотка
    // поверх записи не запускается — поэтому в REC всегда Play.
    let transport = if nota.recording {
        NotaTransport::Play
    } else {
        nota.transport
    };
    let paused = if nota.recording { false } else { nota.paused };
    let has_tape = nota_has_tape(nota);
    // Знак общий для обеих катушек: лента не может наматываться на одну и
    // сматываться с другой при вращении в разные стороны. Без плёнки оси не
    // связаны, и мотор гонит только ведущий узел — принимающий: на прямом
    // ходе это правая ось, на Rewind — левая.
    let spin = match transport {
        // Пауза останавливает только Play; перемотку она не трогает.
        NotaTransport::Play if paused => None,
        NotaTransport::Play | NotaTransport::Next => Some(if has_tape {
            (-base * 0.5, -base * 2.0)
        } else {
            // Пустая правая шайба: обороты те же, что у принимающей катушки
            // на воспроизведении, а на перемотке — те же, что у правой
            // катушки с лентой (множитель перемотки добавится ниже).
            (0.0, -base * 2.0)
        }),
        NotaTransport::Prev => Some(if has_tape {
            (base, base * 0.5)
        } else {
            // Rewind без катушек: ленту тянет назад левый узел, он и
            // работает — с той же скоростью, что правая ось на прямом ходе.
            (base * 2.0, 0.0)
        }),
        NotaTransport::None => None,
    };
    let Some((left, right)) = spin else {
        return nota_settle_reels(nota, dt_secs);
    };
    let wind = if transport == NotaTransport::Play {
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
    if has_tape {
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
pub(crate) fn nota_settle_reels(nota: &mut NotaState, dt_secs: f32) -> bool {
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
pub(crate) fn nota_wobble_amplitude(velocity: f32) -> f32 {
    (velocity.abs() * NOTA_WOBBLE_GAIN).clamp(NOTA_WOBBLE_MIN, NOTA_WOBBLE_MAX)
}

/// Приращение кивка за отрезок `from..to` (затухающая синусоида).
///
/// В начале периода синус уводит катушку против хода ленты, во второй
/// половине — по ходу; в конце периода синус возвращается в ноль, и катушка
/// окончательно встаёт.
pub(crate) fn nota_wobble_offset(amplitude: f32, from: f32, to: f32) -> f32 {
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
pub(crate) fn nota_sync_latches(nota: &mut NotaState, playback: PlaybackState) -> bool {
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
/// Катушки крутятся по защёлке транспорта (Play с паузой не в счёт), в режиме
/// записи или доигрывают инерционный кивок после остановки. Пока это так, окно
/// нужно перерисовывать на каждом тике индикаторов — даже если звука нет вовсе
/// (пустой плейлист, мотор крутит оси вхолостую).
pub(crate) fn nota_mechanism_moving(nota: &NotaState) -> bool {
    if !nota.power_on {
        // Обесточенный мотор не тянет ленту, кивок тоже замирает.
        return false;
    }
    if nota.recording {
        return true;
    }
    // Идёт подготовка стемов: катушки стоят, но счётчик докручивается к
    // остатку — ему нужен тот же кадр, что и вращению (иначе цикл засыпает
    // до часового тика 250 мс и одометр дёргается 4 раза в секунду).
    if nota.stem_preparing || nota.stem_hold > 0.0 {
        return true;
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
pub(crate) const NOTA_BUTTONS: [ButtonSpec; 18] = [
    ButtonSpec {
        rect: [237.0, 1547.0, 135.0, 265.0],
        normal: "nota_recording",
        hover: "nota_recording_pressed",
        pressed: "nota_recording_pressed",
        action: ButtonAction::NotaRecord,
    },
    ButtonSpec {
        rect: [375.0, 1545.0, 150.0, 255.0],
        normal: "nota_prev",
        hover: "nota_prev_pressed",
        pressed: "nota_prev_pressed",
        action: ButtonAction::NotaPrev,
    },
    ButtonSpec {
        rect: [518.0, 1545.0, 130.0, 248.0],
        normal: "nota_play",
        hover: "nota_play_pressed",
        pressed: "nota_play_pressed",
        action: ButtonAction::NotaPlay,
    },
    ButtonSpec {
        rect: [663.0, 1545.0, 125.0, 262.0],
        normal: "nota_next",
        hover: "nota_next_pressed",
        pressed: "nota_next_pressed",
        action: ButtonAction::NotaNext,
    },
    ButtonSpec {
        rect: [1792.0, 1536.0, 119.0, 271.0],
        normal: "nota_pause",
        hover: "nota_pause_pressed",
        pressed: "nota_pause_pressed",
        action: ButtonAction::NotaPause,
    },
    ButtonSpec {
        rect: [1931.0, 1537.0, 129.0, 278.0],
        normal: "nota_speed_9",
        hover: "nota_speed_9_pressed",
        pressed: "nota_speed_9_pressed",
        action: ButtonAction::NotaSpeed9,
    },
    ButtonSpec {
        rect: [2081.0, 1537.0, 126.0, 256.0],
        normal: "nota_speed_19",
        hover: "nota_speed_19_pressed",
        pressed: "nota_speed_19_pressed",
        action: ButtonAction::NotaSpeed19,
    },
    // Маленькие клавиши-переключатели: layout тот же, что у остальных кнопок
    // (общее полотно нормального и нажатого слоёв); «1-4» и «3-2» — защёлки
    // выбора стема (вокал/инструментал), «00» — сохранение стемов в
    // «Загрузки», остальные только щёлкают.
    ButtonSpec {
        rect: [259.0, 2075.0, 91.0, 89.0],
        normal: "nota_key_1_4",
        hover: "nota_key_1_4_pressed",
        pressed: "nota_key_1_4_pressed",
        action: ButtonAction::NotaKey(NotaKey::OneFour),
    },
    ButtonSpec {
        rect: [259.0, 2213.0, 91.0, 89.0],
        normal: "nota_key_3_2",
        hover: "nota_key_3_2_pressed",
        pressed: "nota_key_3_2_pressed",
        action: ButtonAction::NotaKey(NotaKey::ThreeTwo),
    },
    ButtonSpec {
        rect: [259.0, 2350.0, 91.0, 89.0],
        normal: "nota_key_00",
        hover: "nota_key_00_pressed",
        pressed: "nota_key_00_pressed",
        action: ButtonAction::NotaKey(NotaKey::ZeroZero),
    },
    ButtonSpec {
        rect: [1149.0, 2460.0, 72.0, 82.0],
        normal: "nota_key_1",
        hover: "nota_key_1_pressed",
        pressed: "nota_key_1_pressed",
        action: ButtonAction::NotaKey(NotaKey::One),
    },
    ButtonSpec {
        rect: [1290.0, 2460.0, 72.0, 82.0],
        normal: "nota_key_2",
        hover: "nota_key_2_pressed",
        pressed: "nota_key_2_pressed",
        action: ButtonAction::NotaKey(NotaKey::Two),
    },
    ButtonSpec {
        rect: [1428.0, 2461.0, 73.0, 83.0],
        normal: "nota_key_3",
        hover: "nota_key_3_pressed",
        pressed: "nota_key_3_pressed",
        action: ButtonAction::NotaKey(NotaKey::Three),
    },
    ButtonSpec {
        rect: [1566.0, 2461.0, 73.0, 83.0],
        normal: "nota_key_4",
        hover: "nota_key_4_pressed",
        pressed: "nota_key_4_pressed",
        action: ButtonAction::NotaKey(NotaKey::Four),
    },
    // Клавиша СШП: защёлкивается при включении шумопонижения и отжимается при
    // выключении (слой `_pressed` — нажатое состояние). Стоит над регулятором
    // глубины справа от «СПРОИЗВЕДЕНИЕ» II канала.
    ButtonSpec {
        rect: [2229.0, 2079.0, 80.0, 81.0],
        normal: "nota_noise",
        hover: "nota_noise_pressed",
        pressed: "nota_noise_pressed",
        action: ButtonAction::NotaNoise,
    },
    // Новая клавиша Stop над транспортом: снимает Record/Prev/Play/Next.
    ButtonSpec {
        rect: [382.0, 1364.0, 286.0, 101.0],
        normal: "nota_stop",
        hover: "nota_stop_pressed",
        pressed: "nota_stop_pressed",
        action: ButtonAction::NotaStop,
    },
    // «СЕТЬ» — питание мини-окна: зажигает шкалы, лампу и катушки.
    ButtonSpec {
        rect: [2228.0, 1725.0, 86.0, 82.0],
        normal: "nota_power",
        hover: "nota_power_pressed",
        pressed: "nota_power_pressed",
        action: ButtonAction::NotaPower,
    },
    // Сброс ленточного счётчика в «000». Кнопка стоит справа от окна
    // счётчика; нажатый слой лежит внутри того же полотна, поэтому клик её
    // не сдвигает.
    ButtonSpec {
        rect: [1365.0, 1094.0, 46.0, 46.0],
        normal: "nota_counter_reset",
        hover: "nota_counter_reset_pressed",
        pressed: "nota_counter_reset_pressed",
        action: ButtonAction::NotaCounterReset,
    },
];

// ── «Нота-202»: геометрия динамических узлов ───────────────────────────────

/// Катушки: полотно слоя и ось вращения (центр видимого диска).
pub(crate) const NOTA_REEL_LEFT: [f32; 4] = [0.0, 0.0, 1266.0, 1266.0];
pub(crate) const NOTA_REEL_RIGHT: [f32; 4] = [1325.0, 24.0, 1239.0, 1239.0];
pub(crate) const NOTA_REEL_LEFT_PIVOT: [f32; 2] = [633.0, 633.0];
pub(crate) const NOTA_REEL_RIGHT_PIVOT: [f32; 2] = [1942.0, 643.5];
/// Катушки и их оси — для силуэта окна: катушки свисают за корпус, поэтому
/// оконный регион должен включать диски, которые они заметают.
pub(crate) const NOTA_REEL_SHAPE_SPRITES: [(&str, [f32; 4], [f32; 2]); 2] = [
    ("nota_reel_left.png", NOTA_REEL_LEFT, NOTA_REEL_LEFT_PIVOT),
    (
        "nota_reel_right.png",
        NOTA_REEL_RIGHT,
        NOTA_REEL_RIGHT_PIVOT,
    ),
];
/// Запас к силуэту катушки, design-единицы: перекрывает сглаживание кромки
/// спрайта и смещение оси вращения от центра видимого диска.
pub(crate) const NOTA_REEL_SHAPE_MARGIN: f32 = 3.0;
/// Плёнка: две ветви от катушек к головкам — нижняя (от левой катушки) и
/// правая (подъём к правой). В PSD она лежит над корпусом и под катушками,
/// поэтому рисуется после фона и до катушек. Плёнка намотана на катушки:
/// без треков в плейлисте нет ни того, ни другого (см. `NotaState::has_tracks`).
pub(crate) const NOTA_TAPE_LEFT: [f32; 4] = [372.0, 1193.0, 485.0, 137.0];
pub(crate) const NOTA_TAPE_RIGHT: [f32; 4] = [1718.0, 658.0, 452.0, 663.0];
// Фиксаторы катушек (прижимные шайбы) — лежат поверх катушек.
pub(crate) const NOTA_SPOOL_LEFT: [f32; 4] = [490.0, 496.0, 280.0, 280.0];
pub(crate) const NOTA_SPOOL_RIGHT: [f32; 4] = [1803.0, 495.0, 281.0, 281.0];
// Центральные оси (винты) фиксаторов: крутятся вместе с катушками. Ось
// вращения — центр самого винта: в PSD он смещён относительно геометрического
// центра катушки из-за перспективы снимка, и вращение вокруг центра катушки
// заставило бы винт «ездить» по кругу.
pub(crate) const NOTA_SPOOL_AXIS_LEFT: [f32; 4] = [582.0, 595.0, 56.0, 56.0];
pub(crate) const NOTA_SPOOL_AXIS_RIGHT: [f32; 4] = [1932.0, 594.0, 55.0, 55.0];
pub(crate) const NOTA_SPOOL_AXIS_LEFT_PIVOT: [f32; 2] = [610.0, 623.0];
pub(crate) const NOTA_SPOOL_AXIS_RIGHT_PIVOT: [f32; 2] = [1959.5, 621.5];
// VU: шкала, стрелка, нижний механизм.
pub(crate) const NOTA_VU_LEFT: [f32; 4] = [847.0, 1868.0, 516.0, 384.0];
pub(crate) const NOTA_VU_RIGHT: [f32; 4] = [1242.0, 1887.0, 476.0, 342.0];
pub(crate) const NOTA_NEEDLE_LEFT: [f32; 4] = [1010.0, 2058.0, 100.0, 158.0];
pub(crate) const NOTA_NEEDLE_RIGHT: [f32; 4] = [1378.0, 2055.0, 109.0, 153.0];
pub(crate) const NOTA_NEEDLE_LEFT_PIVOT: [f32; 2] = [1099.4, 2204.0];
pub(crate) const NOTA_NEEDLE_RIGHT_PIVOT: [f32; 2] = [1476.8, 2195.8];
pub(crate) const NOTA_MECHANISM_LEFT: [f32; 4] = [937.0, 2114.0, 330.0, 136.0];
pub(crate) const NOTA_MECHANISM_RIGHT: [f32; 4] = [1318.0, 2110.0, 330.0, 140.0];
/// Подсветка кромки панели без механизма (слой `on_effect без включения
/// механизма`): сеть включена, Play не нажат.
pub(crate) const NOTA_ON_EFFECT: [f32; 4] = [880.0, 1455.0, 836.0, 37.0];
/// Подсветка вместе с поднятым механизмом (слой `on_effect с включенным
/// механизмом`): сеть включена и нажат Play. Слой уже содержит сам механизм,
/// поэтому отдельно [`NOTA_ON_MECHANISM`] под ним не рисуется.
pub(crate) const NOTA_ON_EFFECT_MECHANISM: [f32; 4] = [880.0, 1455.0, 836.0, 37.0];
/// Механизм под подсветкой (слой `on_mechanism_without_power_supply`). Виден
/// и при выключенном питании — подсветки в этом состоянии нет.
pub(crate) const NOTA_ON_MECHANISM: [f32; 4] = [880.0, 1457.0, 836.0, 35.0];
/// Красная подсветка лампы «СЕТЬ».
pub(crate) const NOTA_LIGHT_ON: [f32; 4] = [2069.0, 1345.0, 451.0, 439.0];
/// Зона правого клика по логотипу «НОТА» (с запасом вокруг таблички).
pub(crate) const NOTA_LOGO_RECT: [f32; 4] = [990.0, 1536.0, 590.0, 205.0];

// ── «Нота-202»: ленточный счётчик ──────────────────────────────────────────

/// Неподвижный кадр счётчика — тёмная подложка окна (слой `фон_счетчиков`).
///
/// Кадр и ленты рисуются ДО фона: в `main_fon` прорезано окно ровно под них,
/// поэтому фон сам обрезает ленты по кромке окна. Рисовать их после фона
/// нельзя — кадр шире прорези и закрыл бы её металлический борт.
pub(crate) const NOTA_COUNTER_FRAME: [f32; 4] = [1156.0, 1085.0, 191.0, 58.0];
/// Три ленты с цифрами. `place` — степень десяти: 2 — сотни, 1 — десятки,
/// 0 — единицы. Ленты лежат в PSD на своих местах и двигаются только по Y.
pub(crate) const NOTA_COUNTER_STRIPS: [(&str, [f32; 4], u32); 3] = [
    ("nota_counter_3", [1184.0, 1088.0, 32.0, 482.0], 2),
    ("nota_counter_2", [1239.0, 1088.0, 32.0, 482.0], 1),
    ("nota_counter_1", [1296.0, 1088.0, 32.0, 482.0], 0),
];
/// Длина ленты: на ней ровно один цикл цифр 0..9.
pub(crate) const NOTA_COUNTER_LOOP: f32 = 482.0;
/// Показание счётчика зациклено на 000..999, как у механического счётчика.
pub(crate) const NOTA_COUNTER_MODULUS: f32 = 1000.0;
/// Частота критически демпфированной пружины одометра при подготовке стемов,
/// рад/с. Счётчик плавно разгоняется к остатку и так же плавно тормозит у
/// цели, без рывка скорости при каждом новом отчёте прогресса.
pub(crate) const NOTA_STEM_SPRING: f32 = 6.0;
/// Постоянная сглаживания оценки остатка, с. Прогресс приходит ступеньками
/// по завершении чанков; экспонента превращает их в плавную цель пружины.
pub(crate) const NOTA_STEM_TARGET_TAU: f32 = 0.35;
/// Сколько секунд счётчик держит «000» после завершения сепарации, прежде
/// чем катушки снова закрутятся: это зримый признак «обработка окончена».
pub(crate) const NOTA_STEM_HOLD: f32 = 1.2;
/// Центры цифр на ленте (Y внутри полотна 32×482). Шаг неровный: рисунок
/// сканировали с реальной ленты, поэтому цифры стоят не строго через 48,2 px.
/// Интерполяция по этим точкам держит цифру точно в окне без рывков.
pub(crate) const NOTA_COUNTER_DIGIT_Y: [f32; 10] = [
    25.5, 75.0, 123.0, 172.0, 219.5, 267.5, 314.5, 361.5, 407.5, 454.5,
];

/// Смещение ленты по Y для непрерывного положения `position` (в цифрах).
///
/// `position = 0` — в окне цифра «0», ровно как в PSD. Рост положения
/// сдвигает ленту вверх: следующая цифра приходит снизу. За концом цикла
/// цифра «9» переходит в «0» через [`NOTA_COUNTER_LOOP`], поэтому смещение
/// зациклено и не даёт скачка на 9→0.
pub(crate) fn nota_counter_offset(position: f32) -> f32 {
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

/// Шаг критически демпфированной пружины одометра: точное решение за `dt`
/// при постоянной цели. Скорость непрерывна, перелёта через цель нет;
/// у нижней кромки шкалы счётчик не уходит в минус.
fn nota_stem_spring(counter: &mut f32, velocity: &mut f32, target: f32, dt: f32) {
    if dt <= 0.0 {
        return;
    }
    let omega = NOTA_STEM_SPRING;
    let displacement = *counter - target;
    let decay = (-omega * dt).exp();
    let impulse = *velocity + omega * displacement;
    let next_displacement = (displacement + impulse * dt) * decay;
    let next_velocity = (*velocity - omega * impulse * dt) * decay;
    let next = target + next_displacement;
    if next_displacement.abs() < 1e-3 && next_velocity.abs() < 1e-3 {
        *counter = target;
        *velocity = 0.0;
    } else if next <= 0.0 {
        // У нижней кромки шкалы не даём счётчику уйти в минус: одометр
        // встаёт на «000», пружина затем сама подтянет его к цели.
        *counter = 0.0;
        *velocity = 0.0;
    } else {
        // Счётчик не заворачиваем через 1000: одометр едет к цели по прямой
        // шкале, а у самой кромки нуля не должен «перескочить» на 999.
        *counter = next.min(NOTA_COUNTER_MODULUS);
        *velocity = next_velocity;
    }
}

/// Гейт подготовки стемов: пока сепарация идёт (и [`NOTA_STEM_HOLD`] секунд
/// после неё), катушки «Ноты» стоят, а счётчик одометром ведёт **обратный
/// отсчёт**: от [`NotaState::stem_target`] (остаток в секундах) к «000» по
/// мере готовности и выдержку «000» после завершения.
///
/// Счётчик при этом не замораживается, а именно *докручивается*: ленты
/// плавно уезжают к нужным цифрам, как у механического одометра. После
/// удержания катушки оживают, а счётчик продолжает обычный отсчёт от «000».
///
/// Возвращает `true`, если катушки можно крутить (подготовки нет).
pub(crate) fn nota_stem_gate(nota: &mut NotaState, dt_secs: f32) -> bool {
    let holding = nota.stem_preparing || nota.stem_hold > 0.0;
    if nota.stem_hold > 0.0 {
        nota.stem_hold = (nota.stem_hold - dt_secs).max(0.0);
    }
    if !holding {
        return true;
    }
    if !nota.stem_preparing && nota.stem_hold <= 0.0 {
        // Последний кадр удержания: одометр встаёт ровно на «000», и
        // катушки освобождаются со следующего тика (иначе счётчик застывает
        // на 0.1 и дробная цифра так и не доходит до окна).
        nota.counter = 0.0;
        nota.stem_target = 0.0;
        nota.stem_target_smooth = 0.0;
        nota.stem_velocity = 0.0;
        return false;
    }
    let dt = dt_secs.max(0.0);
    if !nota.stem_preparing {
        // Удержание «000»: цель уже на месте, гасим остаток скорости.
        nota.stem_target_smooth = 0.0;
        nota_stem_spring(&mut nota.counter, &mut nota.stem_velocity, 0.0, dt);
        return false;
    }
    // Сглаживаем цель: оценка остатка приходит ступеньками на границах
    // чанков. Интегрируем мелкими подшагами, чтобы траектория не зависела
    // от частоты кадров окна (16 мс против 30 мс и редких подвисаний).
    const SUBSTEP: f32 = 0.004;
    let mut remaining = dt;
    while remaining > 0.0 {
        let step = remaining.min(SUBSTEP);
        remaining -= step;
        let blend = 1.0 - (-step / NOTA_STEM_TARGET_TAU).exp();
        nota.stem_target_smooth += (nota.stem_target - nota.stem_target_smooth) * blend;
        nota_stem_spring(
            &mut nota.counter,
            &mut nota.stem_velocity,
            nota.stem_target_smooth,
            step,
        );
    }
    false
}

/// Цифры счётчика для текущего показания: `[сотни, десятки, единицы]`.
///
/// В отрисовке ленты двигаются непрерывно, поэтому целые цифры нужны только
/// тестам и будущим потребителям состояния.
#[cfg(test)]
pub(crate) fn nota_counter_digits(counter: f32) -> [u8; 3] {
    let value = counter.rem_euclid(NOTA_COUNTER_MODULUS).floor() as u16;
    [
        (value / 100) as u8,
        ((value / 10) % 10) as u8,
        (value % 10) as u8,
    ]
}

/// Скорость вращения катушек в радианах в секунду (19,05 см/с быстрее).
pub(crate) const NOTA_REEL_SPEED_19: f32 = 2.2;
pub(crate) const NOTA_REEL_SPEED_9: f32 = 1.15;
/// Во сколько раз быстрее крутятся катушки при перемотке: в двадцать один раз
/// быстрее воспроизведения (на 30% спокойнее прежних тридцати), у каждой
/// катушки своя кратность к её же скорости Play.
pub(crate) const NOTA_WIND_FACTOR: f32 = 21.0;
/// Во сколько раз ускорен инерционный кивок катушек после остановки.
///
/// Период и затухание делятся на эту величину, поэтому форма кивка (первый
/// выброс против хода ленты, второй — по ходу, примерно вдвое слабее) не
/// меняется, а сам доигрыш после перемотки гаснет в пять раз быстрее:
/// 0,1 с вместо прежних 0,5 с.
pub(crate) const NOTA_WOBBLE_SPEEDUP: f32 = 5.0;
/// Инерционный кивок катушек после остановки: одно полное колебание —
/// сначала чуть против хода ленты, затем чуть по ходу и покой.
pub(crate) const NOTA_WOBBLE_PERIOD: f32 = 0.5 / NOTA_WOBBLE_SPEEDUP;
/// Постоянная затухания кивка: второй выброс примерно вдвое слабее первого,
/// и к концу периода катушка окончательно встаёт.
pub(crate) const NOTA_WOBBLE_DECAY: f32 = 0.28 / NOTA_WOBBLE_SPEEDUP;
/// Амплитуда кивка на единицу угловой скорости и её пределы (радианы).
/// Мельче — не видно на 1266-пиксельной катушке, крупнее — уже не «микро».
pub(crate) const NOTA_WOBBLE_GAIN: f32 = 0.006;
pub(crate) const NOTA_WOBBLE_MAX: f32 = 0.05;
pub(crate) const NOTA_WOBBLE_MIN: f32 = 0.008;
/// Стрелки VU ходят в тех же пределах, что и в главном окне.
pub(crate) const NOTA_VU_SWEEP: f32 = VU_SWEEP_RADIANS;

// ── «Нота-202»: регуляторы уровня каналов ──────────────────────────────────
//
// На панели четыре ручки: «ЗАПИСЬ» (I и II канал, слева) и «СПРОИЗВЕДЕНИЕ»
// (I и II канал, справа). В PSD все они стоят в положении «0»: белая метка
// смотрит вниз-влево. Поэтому поворот спрайта вокруг центра диска и есть
// отклонение от нуля — при `level = 0` спрайт рисуется ровно как в PSD, а
// полный ход — [`NOTA_KNOB_SWEEP`] по часовой стрелке; ход симметричен
// верху напечатанной дуги (см. саму константу).

/// Один регулятор панели: полотно слоя и то, что он регулирует.
#[derive(Clone, Copy)]
pub(crate) struct NotaKnobSpec {
    /// Полотно спрайта (bbox слоя PSD после обрезки полей).
    pub(crate) rect: [f32; 4],
    /// Блик света на диске: спрайт `nota_reg_glare` ставится в этот
    /// прямоугольник и НЕ вращается вместе с ручкой — отражение зависит
    /// только от положения корпуса, а не от поворота метки.
    pub(crate) glare: [f32; 4],
    /// Что регулирует ручка.
    pub(crate) target: NotaKnobTarget,
    /// Имя спрайта без `.png`.
    pub(crate) sprite: &'static str,
}

/// Назначение регулятора «Ноты».
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum NotaKnobTarget {
    /// Уровень «ЗАПИСЬ» канала (0 — I, 1 — II). Записи в плеере нет: ручка
    /// двигается, но звук не трогает.
    Record(usize),
    /// Уровень «СПРОИЗВЕДЕНИЕ» канала: громкость канала поверх общей.
    Play(usize),
    /// Глубина СШП: ослабление высоких частот.
    Noise,
}

pub(crate) const NOTA_KNOBS: [NotaKnobSpec; 5] = [
    NotaKnobSpec {
        rect: [573.0, 2084.0, 138.0, 139.0],
        glare: [575.0, 2092.0, 48.0, 99.0],
        target: NotaKnobTarget::Record(0),
        sprite: "nota_record_one_chanal",
    },
    NotaKnobSpec {
        rect: [573.0, 2364.0, 138.0, 139.0],
        glare: [575.0, 2372.0, 48.0, 99.0],
        target: NotaKnobTarget::Record(1),
        sprite: "nota_record_two_chanal",
    },
    NotaKnobSpec {
        rect: [1878.0, 2076.0, 138.0, 139.0],
        glare: [1879.0, 2087.0, 48.0, 99.0],
        target: NotaKnobTarget::Play(0),
        sprite: "nota_play_one_chanal",
    },
    NotaKnobSpec {
        rect: [1871.0, 2365.0, 138.0, 139.0],
        glare: [1873.0, 2375.0, 48.0, 99.0],
        target: NotaKnobTarget::Play(1),
        sprite: "nota_play_two_chanal",
    },
    // Регулятор СШП стоит справа от «СПРОИЗВЕДЕНИЕ» II канала, под клавишей
    // СШП. Полный ход — та же шкала «0…7», что у уровней каналов.
    NotaKnobSpec {
        rect: [2221.0, 2365.0, 138.0, 139.0],
        glare: [2223.0, 2375.0, 48.0, 99.0],
        target: NotaKnobTarget::Noise,
        sprite: "nota_noise_reg",
    },
];

/// Полный ход регулятора: от метки «0» (положение в PSD) до края шкалы «7».
///
/// Ход симметричен относительно верха напечатанной дуги: по замеру ассета
/// верх дуги стоит на ~257° (ось Y направлена вниз, 0° — вправо, по часовой),
/// а метка спрайта в PSD смотрит на ~126°, то есть минимум отстоит от верха
/// на ~131°. Максимум опущен симметрично — на те же ~131° за верх (итого
/// ~28.5° против «7» на ~340°): точка максимума оказывается ниже последней
/// цифры шкалы, как у оригинала, а не на самом её краю.
/// 220° — старый ход «до края шкалы»; он оставлял асимметричный зазор.
pub(crate) const NOTA_KNOB_SWEEP: f32 = 262.5 * std::f32::consts::PI / 180.0;

/// Сколько design-единиц мыши перекрывают весь ход регулятора.
///
/// Окно «Ноты» показывается в `base_size` = 513×531 px при design-полотне
/// 2564×2656, то есть 400 design-единиц — это около 80 px экрана: полный ход
/// укладывается в одно уверенное движение мыши вверх или вниз.
pub(crate) const NOTA_KNOB_DRAG_SPAN: f32 = 400.0;

/// Угол поворота спрайта регулятора для уровня `level` (0..1).
pub(crate) fn nota_knob_angle(level: f32) -> f32 {
    level.clamp(0.0, 1.0) * NOTA_KNOB_SWEEP
}

/// Уровень после перетаскивания: `dy` — смещение мыши вверх в design-единицах
/// (ось Y в design-пространстве направлена вниз, поэтому вверх — это `+`).
///
/// Считается от уровня в момент захвата, а не шагами: иначе округление
/// накапливалось бы и ручка «уезжала» от курсора.
pub(crate) fn nota_knob_drag_level(start_level: f32, dy: f32) -> f32 {
    (start_level + dy / NOTA_KNOB_DRAG_SPAN).clamp(0.0, 1.0)
}

/// Захваченный левой клавишей регулятор «Ноты».
#[derive(Clone, Copy)]
pub(crate) struct NotaKnobGrab {
    /// Индекс в [`NOTA_KNOBS`].
    pub(crate) index: usize,
    /// Design-Y курсора в момент захвата.
    pub(crate) start_y: f32,
    /// Уровень в момент захвата: от него и считается смещение.
    pub(crate) start_level: f32,
}
