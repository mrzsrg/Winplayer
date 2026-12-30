//! Состояние и этикетка кассеты.

use super::*;

impl Renderer {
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

    /// Катушки «кассеты» замирают на время подготовки стемов (см.
    /// [`Renderer::set_nota_stem_preparing`]): рендерер перестаёт грузить
    /// GPU кадрами катушек ровно тогда, когда их отбирает сепарация.
    /// Возвращает `true`, если состояние изменилось.
    pub fn set_stem_preparing(&mut self, preparing: bool) -> bool {
        if self.stem_preparing != preparing {
            self.stem_preparing = preparing;
            true
        } else {
            false
        }
    }

    /// Прокручивает катушки (только во время воспроизведения).
    ///
    /// Возвращает `true`, если катушки действительно повернулись и окно нужно
    /// перерисовать.
    pub fn advance_kassette(&mut self, dt_secs: f32, spinning: bool) -> bool {
        let Some(state) = self.kassette.as_mut() else {
            return false;
        };
        if !spinning || self.stem_preparing || state.specs.is_empty() {
            return false;
        }
        state.angle_1 = (state.angle_1 + dt_secs * KASSETTE_LEFT_WHEEL_SPEED) % TAU;
        state.angle_2 = (state.angle_2 + dt_secs * KASSETTE_RIGHT_WHEEL_SPEED) % TAU;
        self.rebuild_sprites();
        true
    }
}
