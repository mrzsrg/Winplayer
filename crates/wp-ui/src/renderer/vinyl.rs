//! «Винил»: вращение пластинки, ход тонарма и бегунок громкости.

use super::*;

impl Renderer {
    /// Продвигает механику «винила» на `dt_secs`: пластинка крутится,
    /// тонарм плавно идёт к цели.
    ///
    /// Цели задаёт приложение-логика плеера:
    ///  * воспроизведение идёт — тонарм на пластинке, диск вращается;
    ///  * пауза — диск продолжает крутиться, тонарм уезжает на штатное место;
    ///  * остановка и обесточенный прибор — тонарм дома, диск выбегает
    ///    по инерции и плавно теряет обороты;
    ///  * удержание NEXT/PREV — диск ускоряется до скорости перемотки
    ///    (вперёд или назад — по направлению удержания, см.
    ///    [`Self::set_vinyl_seek`]).
    ///
    /// Возвращает `true`, если что-то двинулось и окно нужно перерисовать.
    pub fn advance_vinyl(&mut self, dt_secs: f32) -> bool {
        if self.kind == WindowKind::VinylDj {
            // DJ-вертушка не имеет своего мотора: при включении пластинка
            // стоит, а тонарм сразу лежит на ней (готовый слой `tonarm_on`).
            // Угол диска меняет только рука во время скретча.
            let Some(vinyl) = self.vinyl.as_mut() else {
                return false;
            };
            let mut dirty = false;
            let target = if vinyl.power_on {
                VINYL_TONEARM_ON_ANGLE
            } else {
                0.0
            };
            if (vinyl.arm_angle - target).abs() > f32::EPSILON {
                vinyl.arm_angle = target;
                dirty = true;
            }
            let fixator_open = vinyl.power_on;
            if vinyl.fixator_open != fixator_open {
                vinyl.fixator_open = fixator_open;
                dirty = true;
            }
            vinyl.fixator_delay = 0.0;
            if vinyl.spin != 0.0 {
                vinyl.spin = 0.0;
                dirty = true;
            }
            if dirty {
                self.rebuild_sprites();
                if let Some(bytes) = self.vinyl_text_quad() {
                    self.queue.write_buffer(&self.text_buffer, 0, &bytes);
                }
            }
            return dirty;
        }
        let Some(vinyl) = self.vinyl.as_mut() else {
            return false;
        };
        let dt = dt_secs.max(0.0);
        let mut dirty = false;
        // Опорный диск и пластинка крутятся под музыкой и на паузе: механика
        // проигрывателя не останавливается вместе со звуком. Пластинки может
        // не быть (пустой плейлист) — опорный диск всё равно вращается.
        // Запрошенный запуск разгоняет диск заранее: игла падает на уже
        // вращающуюся пластинку.
        let motor = vinyl.motor_running(self.playback);
        // Удержание NEXT/PREV: диск с пластинкой ускоряется до скорости
        // перемотки — вперёд для NEXT, назад для PREV. Перемотка ведёт диск
        // даже при остановленном транспорте: позиция движется — и пластинка
        // движется вместе с ней.
        let seeking = vinyl.seek_dir != 0 && vinyl.power_on;
        // Инерция: мотор разгоняет пластинку до [`VINYL_DISK_SPEED`], удержание
        // NEXT/PREV — до [`VINYL_SEEK_SPEED_FACTOR`] скоростей, а после отключения
        // диск не замирает мгновенно, а выбегает по [`VINYL_SPIN_DOWN_RATE`] —
        // как настоящий маховик. Ручка строуба масштабирует рабочую скорость:
        // +8 % — быстрее, −8 % — медленнее (см. [`VinylState::pitch_factor`]).
        let target_speed =
            vinyl_target_speed(motor, vinyl.seek_dir, vinyl.power_on) * vinyl.pitch_factor();
        let driving = seeking || motor;
        let rate = if driving {
            VINYL_SPIN_UP_RATE
        } else {
            VINYL_SPIN_DOWN_RATE
        };
        vinyl.spin = vinyl_spin_step(vinyl.spin, target_speed, rate, driving, dt);
        // Скретч: пластинка в руке — мотор продолжает набирать обороты, но
        // угол задаёт рука (`vinyl_scratch_set`), а не инерция. После
        // отпускания диск подхватывается мотором с уже накопленной скорости —
        // как настоящий маховик, который догоняет руку.
        if vinyl.spin != 0.0 && !vinyl.scratch_held {
            // При перемотке назад угол уходит в отрицательные значения:
            // держим его в [0, TAU), чтобы поворот спрайтов оставался
            // однообразным.
            let angle = (vinyl.angle + dt * vinyl.spin) % TAU;
            vinyl.angle = if angle < 0.0 { angle + TAU } else { angle };
            dirty = true;
        }
        // Тонарм идёт к цели с плавным затуханием: без рывков в начале и в
        // конце хода, как у настоящего привода тонарма. Защёлка открывается
        // до начала движения и закрывается после возврата руки.
        let target = vinyl.arm_target(self.playback);
        if vinyl.advance_arm(target, dt) {
            dirty = true;
        }
        if dirty {
            self.rebuild_sprites();
            // Текстовый квад надписи следует за вращением пластинки: вершины
            // перезаписываются каждый кадр изменения угла (буфер маленький,
            // поэтому это дешевле, чем перерастеризовывать текст).
            if let Some(bytes) = self.vinyl_text_quad() {
                self.queue.write_buffer(&self.text_buffer, 0, &bytes);
            }
        }
        dirty
    }

    /// Запрошен запуск: тонарм едет на пластинку, а звук должен начаться
    /// только после касания иглы диска (приложение проверяет
    /// [`Self::vinyl_tonearm_on_record`]). Диск при этом разгоняется.
    ///
    /// Возвращает `true`, если состояние изменилось.
    pub fn cue_vinyl_tonearm(&mut self) -> bool {
        if self.kind != WindowKind::Vinyl {
            return false;
        }
        let Some(vinyl) = self.vinyl.as_mut() else {
            return false;
        };
        if vinyl.tonearm_cue {
            return false;
        }
        vinyl.tonearm_cue = true;
        true
    }

    /// Отменяет запрошенный запуск: тонарм уезжает на штатное место, а звук
    /// не начинается. Возвращает `true`, если состояние изменилось.
    pub fn cancel_vinyl_tonearm(&mut self) -> bool {
        if self.kind != WindowKind::Vinyl {
            return false;
        }
        let Some(vinyl) = self.vinyl.as_mut() else {
            return false;
        };
        if !vinyl.tonearm_cue {
            return false;
        }
        vinyl.tonearm_cue = false;
        true
    }

    /// Направление «перемотки» удержанием NEXT/PREV: `+1` — вперёд,
    /// `-1` — назад, `0` — удержания нет. Пока направление задано, опорный
    /// диск с пластинкой ускоряется до [`VINYL_SEEK_SPEED_FACTOR`] штатной
    /// скорости в это направление; выстановка `0` возвращает пластинку к
    /// штатному вращению или выбегу. Приложение ставит направление, пока
    /// кнопка удерживается (см. `App::sync_vinyl_seek`). Возвращает `true`,
    /// если состояние изменилось.
    pub fn set_vinyl_seek(&mut self, dir: i8) -> bool {
        if self.kind != WindowKind::Vinyl {
            return false;
        }
        let Some(vinyl) = self.vinyl.as_mut() else {
            return false;
        };
        let dir = dir.clamp(-1, 1);
        if vinyl.seek_dir == dir {
            return false;
        }
        vinyl.seek_dir = dir;
        true
    }

    /// Достиг ли тонарм пластинки: приложение начинает звук только с этого
    /// момента (игла уже коснулась диска).
    pub fn vinyl_tonearm_on_record(&self) -> bool {
        self.vinyl.as_ref().is_some_and(|vinyl| {
            vinyl.power_on && (vinyl.arm_angle - VINYL_TONEARM_ON_ANGLE).abs() <= 0.002
        })
    }

    /// Ставит тонарм мгновенно в целевое положение, а пластинку — на
    /// рабочую скорость: нужно при входе в мини-режим, пока музыка уже
    /// играет. Игла и диск должны быть на месте, а не начинать ход из
    /// штатного положения.
    ///
    /// Возвращает `true`, если что-то сдвинулось и окно нужно перерисовать.
    pub fn vinyl_snap_mechanics(&mut self) -> bool {
        if !is_vinyl_kind(self.kind) {
            return false;
        }
        let Some(vinyl) = self.vinyl.as_mut() else {
            return false;
        };
        if self.kind == WindowKind::VinylDj {
            let target = if vinyl.power_on {
                VINYL_TONEARM_ON_ANGLE
            } else {
                0.0
            };
            let mut moved = false;
            if (vinyl.arm_angle - target).abs() > f32::EPSILON {
                vinyl.arm_angle = target;
                moved = true;
            }
            if vinyl.fixator_open != vinyl.power_on {
                vinyl.fixator_open = vinyl.power_on;
                moved = true;
            }
            vinyl.fixator_delay = 0.0;
            vinyl.spin = 0.0;
            if moved {
                self.rebuild_sprites();
            }
            return moved;
        }
        let mut moved = false;
        let target = vinyl.arm_target(self.playback);
        if (vinyl.arm_angle - target).abs() > f32::EPSILON {
            vinyl.arm_angle = target;
            moved = true;
        }
        let fixator_open = target > 0.0;
        if vinyl.fixator_open != fixator_open {
            vinyl.fixator_open = fixator_open;
            moved = true;
        }
        vinyl.fixator_delay = 0.0;
        if vinyl.motor_running(self.playback) {
            let target_spin = VINYL_DISK_SPEED * vinyl.pitch_factor();
            if (vinyl.spin - target_spin).abs() > f32::EPSILON {
                vinyl.spin = target_spin;
                moved = true;
            }
        }
        if moved {
            self.rebuild_sprites();
        }
        moved
    }

    /// Сообщает окну, надет ли диск: в плейлисте есть треки.
    ///
    /// Пустой плейлист — проигрыватель без пластинки: остаётся вращающийся
    /// опорный диск со шпинделем, а этикетка с названием трека исчезает.
    /// Возвращает `true`, если состояние изменилось и спрайты пересобраны.
    pub fn set_vinyl_tracks(&mut self, tracks: bool) -> bool {
        if !is_vinyl_kind(self.kind) {
            return false;
        }
        let changed = match self.vinyl.as_mut() {
            Some(vinyl) if vinyl.has_tracks != tracks => {
                vinyl.has_tracks = tracks;
                true
            }
            _ => false,
        };
        if changed {
            self.rebuild_sprites();
            // Название напечатано на этикетке пластинки: без диска надписи
            // нет, поэтому текстовый слой нужно перерастеризовать.
            self.rebuild_text();
        }
        changed
    }

    /// Питание окна «винил» повторяет питание прибора: лампочка ON/OFF,
    /// вращение диска и положение тонарма. Возвращает `true`, если
    /// состояние изменилось.
    pub fn set_vinyl_power(&mut self, on: bool) -> bool {
        if !is_vinyl_kind(self.kind) {
            return false;
        }
        let dj = self.kind == WindowKind::VinylDj;
        let changed = match self.vinyl.as_mut() {
            Some(vinyl) if vinyl.power_on != on => {
                vinyl.power_on = on;
                if dj {
                    // DJ: при включении тонарм сразу на пластинке, при
                    // выключении — возвращается в штатное положение.
                    vinyl.arm_angle = if on { VINYL_TONEARM_ON_ANGLE } else { 0.0 };
                    vinyl.fixator_open = on;
                    vinyl.fixator_delay = 0.0;
                    vinyl.spin = 0.0;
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

    /// Название трека на площадке `track_title` основного «винила».
    /// У DJ-вертушки названия на этикетке нет: для неё метод ничего не делает.
    /// Возвращает `true`, если текст изменился и слой нужно пересобрать.
    pub fn set_vinyl_title(&mut self, title: &str) -> bool {
        if self.kind != WindowKind::Vinyl {
            return false;
        }
        let Some(vinyl) = self.vinyl.as_mut() else {
            return false;
        };
        if vinyl.title == title {
            return false;
        }
        vinyl.title.clear();
        vinyl.title.push_str(title);
        self.text_dirty = true;
        self.rebuild_text();
        true
    }

    /// Бегунок громкости едет за уровнем из аудиодвижка: значение могут
    /// менять главное окно и клавиатура. Возвращает `true`, если шкала
    /// сдвинулась и окно нужно перерисовать.
    pub fn set_vinyl_volume(&mut self, volume: f64) -> bool {
        if !is_vinyl_kind(self.kind) {
            return false;
        }
        let volume = volume.clamp(0.0, 1.0) as f32;
        if self.display.volume == volume {
            return false;
        }
        self.display.volume = volume;
        self.rebuild_sprites();
        true
    }

    /// Попадает ли правый клик в опорный диск (переход «винил → нота»).
    pub fn vinyl_platter_at(&self, position: PhysicalPosition<f64>) -> bool {
        self.kind == WindowKind::Vinyl && vinyl_platter_hit(self.design_point(position))
    }

    /// Попадает ли курсор в кольцо бороздок пластинки — зону «диджейского»
    /// скретча (удержание левой кнопки). Требуется надетый диск: по пустому
    /// шпинделю пластинку не схватишь.
    pub fn vinyl_scratch_at(&self, position: PhysicalPosition<f64>) -> bool {
        is_vinyl_kind(self.kind)
            && self.vinyl.as_ref().is_some_and(|vinyl| vinyl.has_tracks)
            && vinyl_scratch_hit_for(self.kind, self.design_point(position))
    }

    /// Угол курсора относительно оси пластинки (рад): отсчёт руки во время
    /// скретча. Считается всегда — во время скретча рука может уйти за край
    /// окна (winit держит захват), и угол всё равно должен считаться.
    pub fn vinyl_scratch_angle(&self, position: PhysicalPosition<f64>) -> f32 {
        vinyl_scratch_angle_for(self.kind, self.design_point(position))
    }

    /// Текущий угол пластинки (рад): точка отсчёта руки в момент захвата.
    pub fn vinyl_disk_angle(&self) -> f32 {
        self.vinyl.as_ref().map_or(0.0, |vinyl| vinyl.angle)
    }

    /// Пластинка в руке: левая кнопка удерживается на бороздках. Мотор продолжает
    /// крутить шпиндель, но угол диска задаёт рука. Возвращает `true`, если
    /// состояние изменилось.
    pub fn vinyl_scratch_begin(&mut self) -> bool {
        let Some(vinyl) = self.vinyl.as_mut() else {
            return false;
        };
        if vinyl.scratch_held {
            return false;
        }
        vinyl.scratch_held = true;
        true
    }

    /// Ставит пластинку под углом, заданным рукой: накопленный поворот курсора
    /// прибавляется к углу захвата. Возвращает `true`, если кадр нужно
    /// перерисовать (спрайты и надпись на этикетке поворачиваются с диском).
    pub fn vinyl_scratch_set(&mut self, angle: f32) -> bool {
        let Some(vinyl) = self.vinyl.as_mut() else {
            return false;
        };
        if !vinyl.scratch_held {
            return false;
        }
        // Держим угол в [0, TAU): спрайты поворачиваются на любой угол,
        // но накопленное значение руки иначе ушло бы за пределы круга.
        let mut next = angle % TAU;
        if next < 0.0 {
            next += TAU;
        }
        vinyl.angle = next;
        self.rebuild_sprites();
        // Надпись на этикетке следует за вращением пластинки (как в
        // `advance_vinyl`): вершины перезаписываются на каждое движение руки.
        if let Some(bytes) = self.vinyl_text_quad() {
            self.queue.write_buffer(&self.text_buffer, 0, &bytes);
        }
        true
    }

    /// Отпускает пластинку: мотор снова правит вращением с накопленной
    /// скорости. Возвращает `true`, если состояние изменилось.
    pub fn vinyl_scratch_end(&mut self) -> bool {
        let Some(vinyl) = self.vinyl.as_mut() else {
            return false;
        };
        if !vinyl.scratch_held {
            return false;
        }
        vinyl.scratch_held = false;
        true
    }

    /// Пластинка сейчас в руке (скретч)?
    pub fn vinyl_scratching(&self) -> bool {
        self.vinyl.as_ref().is_some_and(|vinyl| vinyl.scratch_held)
    }

    /// Тянется ли сейчас бегунок громкости: приложение подтягивает уровень
    /// в аудиодвижок на каждом движении мыши.
    pub fn vinyl_volume_dragging(&self) -> bool {
        self.vinyl_volume_drag
    }

    /// Текущий множитель скорости по ручке строуба (1.0 — нейтраль).
    ///
    /// Приложение отправляет его в аудиодвижок тем же темпом, с каким
    /// крутится пластинка: звук и диск замедляются/ускоряются вместе.
    pub fn vinyl_pitch(&self) -> f32 {
        self.vinyl
            .as_ref()
            .map(|vinyl| vinyl.pitch_factor())
            .unwrap_or(1.0)
    }

    /// Тянется ли сейчас ручка строуба: приложение шлёт темп в аудио на
    /// каждом движении мыши, а не только после отпускания.
    pub fn vinyl_pitch_dragging(&self) -> bool {
        self.vinyl_pitch_grab.is_some()
    }

    /// Попадает ли точка в ручку строуба (design-пространство).
    pub(crate) fn vinyl_pitch_at(&self, point: [f32; 2]) -> bool {
        is_vinyl_kind(self.kind) && point_in_rect(VINYL_STROBE_KNOB, point)
    }

    /// Ставит положение ручки строуба (0..1); спрайт повернётся в отрисовке.
    pub(crate) fn vinyl_pitch_to(&mut self, level: f32) {
        if let Some(vinyl) = self.vinyl.as_mut() {
            vinyl.pitch_level = level.clamp(0.0, 1.0);
        }
    }

    /// Текущее положение ручки строуба (0..1).
    pub fn vinyl_pitch_level(&self) -> f32 {
        self.vinyl
            .as_ref()
            .map_or(VINYL_PITCH_NEUTRAL, |vinyl| vinyl.pitch_level)
    }

    /// Синхронно выставляет ручку строуба из другого окна «винила».
    pub fn set_vinyl_pitch_level(&mut self, level: f32) -> bool {
        let level = level.clamp(0.0, 1.0);
        let Some(vinyl) = self.vinyl.as_mut() else {
            return false;
        };
        if (vinyl.pitch_level - level).abs() <= f32::EPSILON {
            return false;
        }
        vinyl.pitch_level = level;
        self.rebuild_sprites();
        true
    }

    /// Перетаскивается ли бегунок громкости в точке design-пространства.
    pub(crate) fn vinyl_volume_at(&self, point: [f32; 2]) -> bool {
        is_vinyl_kind(self.kind) && point_in_rect(VINYL_VOL_ZONE, point)
    }

    /// Ставит громкость по y-координате курсора: бегунок привязан к шкале
    /// абсолютно, без смещения точки захвата.
    pub(crate) fn vinyl_volume_to(&mut self, y: f32) {
        self.display.volume = vinyl_volume_level(y);
    }
}
