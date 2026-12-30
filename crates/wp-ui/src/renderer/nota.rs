//! «Нота-202»: транспорт, регуляторы и катушки.

use super::*;

impl Renderer {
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
            // Пока стемы готовятся (и `NOTA_STEM_HOLD` секунд после),
            // катушки стоят, а счётчик одометром докручивается до процента
            // подготовки; движение счётчика — само по себе повод для кадра.
            let counter_before = nota.counter;
            let reels_free = nota_stem_gate(nota, dt_secs);
            if nota.counter != counter_before {
                dirty = true;
            }
            if reels_free && nota_advance_reels(nota, dt_secs) {
                dirty = true;
            }
            let (signal, source) = if nota.power_on && nota.recording {
                (true, (vu_left, vu_right))
            } else {
                (
                    nota.power_on
                        && nota.transport == NotaTransport::Play
                        && !nota.paused
                        && playback == PlaybackState::Playing,
                    (vu_left, vu_right),
                )
            };
            let (target_left, target_right) = if signal {
                (
                    smooth_vu(self.display.vu_left, source.0),
                    smooth_vu(self.display.vu_right, source.1),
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

    /// Снимает защёлки «1-4»/«3-2»: режим «Ноты» и каждый новый трек
    /// начинаются с обычного микса.
    ///
    /// Возвращает `true`, если защёлка была и спрайты пересобраны.
    pub fn nota_reset_stem(&mut self) -> bool {
        if self.kind != WindowKind::Nota {
            return false;
        }
        let Some(nota) = self.nota.as_mut() else {
            return false;
        };
        if nota.stem != NotaStem::Mix {
            nota.stem = NotaStem::Mix;
            self.rebuild_sprites();
            true
        } else {
            false
        }
    }

    /// Синхронизирует состояние фоновой сепарации стемов: катушки «Ноты»
    /// замирают, счётчик ведёт обратный отсчёт до завершения (`target_secs`
    /// — остаток в секундах, оценивается приложением по темпу обработки;
    /// `None` — достоверной оценки ещё нет, счётчик ждёт на месте).
    ///
    /// Вызывается из тика приложения по атомикам `AudioDriver`.
    /// Переход `подготовка → готово` заводит удержание [`NOTA_STEM_HOLD`]:
    /// счётчик доводит обратный отсчёт до «000» и держит его — это зримый
    /// признак завершения, после которого катушки оживают. Возвращает
    /// `true`, если состояние изменилось и окно нужно перерисовать.
    pub fn set_nota_stem_preparing(&mut self, preparing: bool, target_secs: Option<f32>) -> bool {
        if self.kind != WindowKind::Nota {
            return false;
        }
        let Some(nota) = self.nota.as_mut() else {
            return false;
        };
        let mut changed = false;
        if preparing && !nota.stem_preparing {
            nota.stem_preparing = true;
            // До первого реального продвижения сепарации оценка остатка
            // неизвестна: якорим счётчик на текущем показании, чтобы он не
            // летел к «999» и потом не возвращался.
            nota.stem_target = nota.counter;
            nota.stem_target_smooth = nota.counter;
            nota.stem_velocity = 0.0;
            changed = true;
        } else if !preparing && nota.stem_preparing {
            nota.stem_preparing = false;
            nota.stem_hold = NOTA_STEM_HOLD;
            nota.stem_target = 0.0;
            nota.stem_target_smooth = 0.0;
            changed = true;
        }
        if preparing && let Some(target) = target_secs {
            let target = target.clamp(0.0, 999.0);
            if (target - nota.stem_target).abs() >= 1e-3 {
                nota.stem_target = target;
                changed = true;
            }
        }
        changed
    }

    /// Идёт ли сейчас отсчёт счётчика подготовки стемов (или удержание
    /// «000»): окну «Ноты» нужен более частый кадр, чем общий тик
    /// индикаторов, иначе одометр дёргается.
    pub fn nota_stem_counting(&self) -> bool {
        self.kind == WindowKind::Nota
            && self
                .nota
                .as_ref()
                .is_some_and(|nota| nota.stem_preparing || nota.stem_hold > 0.0)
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
            Some(nota) if nota.power_on != on || (!on && nota.recording) => {
                nota.power_on = on;
                if !on {
                    nota.recording = false;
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

    /// Уровни каналов I и II по регуляторам «ЗАПИСЬ» (0..1).
    ///
    /// Приложение передаёт их в аудиодвижок: это усиление входного сигнала
    /// микрофона до записи и VU-метра.
    pub fn nota_record_levels(&self) -> [f32; 2] {
        self.nota
            .as_ref()
            .map(|nota| nota.record_levels)
            .unwrap_or([1.0, 1.0])
    }

    /// Принудительно ставит или снимает защёлку REC (например, при ошибке
    /// запуска записи или остановке записи системой).
    ///
    /// Возвращает `true`, если состояние изменилось.
    pub fn set_nota_recording(&mut self, on: bool) -> bool {
        let Some(nota) = self.nota.as_mut() else {
            return false;
        };
        if nota.recording == on {
            return false;
        }
        nota.recording = on;
        // REC на пустом плейлисте заправляет или убирает ленту с катушками,
        // поэтому спрайты нужно пересобрать сразу, а не ждать следующего тика.
        self.rebuild_sprites();
        true
    }

    /// Состояние СШП: защёлкнута ли клавиша и глубина по регулятору (0..1).
    ///
    /// Приложение передаёт это в аудиодвижок: включённая СШП режет высокие
    /// частоты по кривой декодера Dolby B, а глубина масштабирует ослабление
    /// (0 — прозрачный фильтр, 1 — полная кривая до −10 дБ).
    pub fn nota_noise(&self) -> (bool, f32) {
        self.nota
            .as_ref()
            .map(|nota| (nota.noise_on, nota.noise_level))
            .unwrap_or((false, 0.0))
    }

    /// Тянется ли сейчас регулятор «Ноты».
    ///
    /// Пока регулятор в руке, приложение подтягивает уровни в аудио на каждом
    /// движении мыши, а не только на отпускании.
    pub fn nota_knob_dragging(&self) -> bool {
        self.nota_grab.is_some()
    }

    /// Регулятор «Ноты» под design-точкой (индекс в [`NOTA_KNOBS`]).
    pub(crate) fn nota_knob_at(&self, point: [f32; 2]) -> Option<usize> {
        if self.kind != WindowKind::Nota {
            return None;
        }
        NOTA_KNOBS
            .iter()
            .position(|knob| point_in_rect(knob.rect, point))
    }
}
