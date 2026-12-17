//! Питание: анимация, стрелки VU, ЖК и спектр.

use super::*;

impl Renderer {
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
        // Механика «винила» — такой же источник кадров: пластинка крутится
        // под музыку и на паузе, тонарм плавно идёт к цели, диск выбегает по
        // инерции после остановки — окно нужно будить 33 раза в секунду,
        // иначе вращение выглядит дёрганым.
        let vinyl_still = match self.vinyl.as_ref() {
            Some(vinyl) => {
                // Удержание NEXT/PREV крутит диск на скорости перемотки —
                // это такой же источник кадров, как мотор.
                let motor =
                    vinyl.motor_running(self.playback) || (vinyl.seek_dir != 0 && vinyl.power_on);
                let target = vinyl.arm_target(self.playback);
                !motor
                    && vinyl.spin.abs() <= VINYL_SPIN_EPS
                    && (vinyl.arm_angle - target).abs() <= 0.002
            }
            None => true,
        };
        self.display.spectrum.iter().all(|value| *value == 0.0)
            && still(self.display.vu_left)
            && still(self.display.vu_right)
            && mechanism_still
            && vinyl_still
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
    pub(crate) fn refresh_power(&mut self) {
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
    pub(crate) fn power_level(&self) -> f32 {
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
    pub(crate) fn power_is_on(&self) -> bool {
        self.kind != WindowKind::Main
            || self.power_level() >= POWER_LAMP_LEVEL
            || self.power == PowerState::Booting
    }

    /// Показывать ли ЖК-надписи и цифры. При выключении дисплей гаснет по уровню
    /// питания, при включении загорается с первого кадра — табло не должно
    /// «проявляться» постепенно.
    pub(crate) fn lcd_lit(&self) -> bool {
        self.kind != WindowKind::Main
            || self.power_level() >= POWER_LCD_LEVEL
            || self.power == PowerState::Booting
    }

    /// Текущее показание стрелок: полусумма левого и правого каналов.
    pub(crate) fn vu_level(&self) -> f32 {
        (self.display.vu_left + self.display.vu_right) * 0.5
    }

    /// Доля времени текущей анимации питания (0..1). Вне переходов — 0.
    pub(crate) fn power_phase(&self) -> f32 {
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
    pub(crate) fn power_slam_needle(&self) -> f32 {
        power_slam_needle(self.power_phase(), self.power_vu)
    }

    /// Положение стрелок, навязанное анимацией питания: при включении — бросок
    /// в максимум из покоя, при выключении — бросок в максимум из текущего
    /// положения; в обоих случаях затем общий спад к покою. `None` — стрелки
    /// показывают реальный сигнал.
    pub(crate) fn vu_override(&self) -> Option<f32> {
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
    pub(crate) fn power_spectrum_base(&self) -> Option<f32> {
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
    pub(crate) fn spectrum_rows_visible(&self) -> usize {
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
}
