//! Текстовый слой: пересборка, живой ресайз и сброс квада.

use super::*;

impl Renderer {
    /// Возвращает текстовый квад в штатный режим: текстура натянута на всё окно.
    ///
    /// Так выглядит кадр после полной пересборки текста — текстура и окно
    /// совпадают пиксель в пиксель.
    pub(crate) fn reset_text_quad(&mut self) {
        self.queue
            .write_buffer(&self.text_buffer, 0, &text_quad_bytes([1.0, 1.0]));
        self.text_quad_natural = false;
    }

    /// Текстовая текстура ещё не пересобрана под текущий размер окна?
    ///
    /// `true` после серии [`Renderer::resize_live`], пока не вызван
    /// [`Renderer::finalize_resize`]. Приложение проверяет флаг в простое: если
    /// отпускание мыши потерялось (потеря фокуса, Alt+Tab посреди ресайза),
    /// пересборка всё равно доделается и надписи не останутся вчерне.
    pub fn needs_text_rebake(&self) -> bool {
        self.text_quad_natural
    }

    /// Лёгкое изменение размера во время перетаскивания угла или нижней грани.
    ///
    /// Обновляются размер поверхности и геометрия спрайтов. У окон со списком
    /// (плейлист, библиотека) текст не «плющится»: ширина при перетаскивании
    /// нижней грани не меняется, поэтому строки остаются на местах, а
    /// перерисовывается только полоса снизу — открывшиеся строки и нижний блок
    /// (см. [`Renderer::relayout_list_text_live`]). Список открывается трек за
    /// треком прямо во время растягивания.
    ///
    /// Если ширина всё-таки изменилась (тянут угол), текстура старого размера
    /// выводится в натуральном масштабе (одинаковом по обеим осям) с привязкой
    /// к левому верхнему углу — пропорции надписей сохраняются, а полная
    /// пересборка выполняется в [`Renderer::finalize_resize`].
    pub fn resize_live(&mut self, size: PhysicalSize<u32>) {
        if size.width == 0 || size.height == 0 || size == self.size {
            return;
        }
        self.size = size;
        self.refresh_design_size();
        self.clamp_playlist_scroll();
        // Цель кадра (swapchain / буфер слоистого окна) здесь не трогаем: её
        // догоняет [`Renderer::sync_target`] перед кадром. Пересоздание
        // поверхности на каждый шаг мыши дороже самого шага, а между кадрами
        // система всё равно растягивает последний кадр под новый размер.
        self.rebuild_ticker();
        self.rebuild_sprites();

        if self.kind.is_list() && size.width == self.text_layer.width {
            // Тянем только нижнюю грань: ширина и масштаб по X прежние.
            if size.height > self.text_layer.height {
                // Окно выросло выше слоя. Добавляем запас по высоте, чтобы не
                // пересоздавать текстуру на каждом шаге мыши.
                let max_height = (PL_MAX_HEIGHT * size.width as f32 / self.design_size[0].max(1.0))
                    .ceil() as u32;
                let height = size
                    .height
                    .saturating_add(LIST_TEXT_HEADROOM)
                    .min(max_height.max(size.height));
                self.text_layer = create_text_layer(
                    &self.device,
                    &self.text_layout,
                    &self.sprite_sampler,
                    size.width,
                    height,
                );
                self.text_list_layout = None;
            }
            if !self.relayout_list_text_live() {
                self.rebuild_text();
            }
            // Текстура может быть выше окна (запас под растягивание). Рисуем
            // её пиксель в пиксель, начиная с верхнего левого угла: квад
            // продолжается ниже окна и обрезается его краем, поэтому шрифт и
            // расстояния между строками не меняются.
            let fit = [
                self.text_layer.width.max(1) as f32 / size.width as f32,
                self.text_layer.height.max(1) as f32 / size.height as f32,
            ];
            self.queue
                .write_buffer(&self.text_buffer, 0, &text_quad_bytes(fit));
            self.text_quad_natural = false;
            return;
        }

        let texture = [self.text_layer.width.max(1), self.text_layer.height.max(1)];
        let scale =
            (size.width as f32 / texture[0] as f32).min(size.height as f32 / texture[1] as f32);
        let fit = [
            texture[0] as f32 * scale / size.width as f32,
            texture[1] as f32 * scale / size.height as f32,
        ];
        self.queue
            .write_buffer(&self.text_buffer, 0, &text_quad_bytes(fit));
        self.text_quad_natural = true;
    }

    /// Завершает серию [`Renderer::resize_live`]: пересоздаёт текстовую
    /// текстуру под итоговый размер окна и заново растеризует надписи.
    pub fn finalize_resize(&mut self) {
        let size = self.size;
        if self.text_layer.width == size.width.max(1)
            && self.text_layer.height == size.height.max(1)
        {
            // Размер текстуры совпадает с окном, но квад мог остаться в режиме
            // натурального масштаба после предыдущего перетаскивания.
            self.reset_text_quad();
            return;
        }
        self.text_layer = create_text_layer(
            &self.device,
            &self.text_layout,
            &self.sprite_sampler,
            size.width,
            size.height,
        );
        self.reset_text_quad();
        self.rebuild_text();
    }

    pub fn set_scale(&mut self, _scale: f64) {
        // Дизайн-координаты не зависят от размера окна: масштаб применяется
        // при преобразовании координат в NDC в push_sprite/push_quad.
        // Умножать design_size на scale нельзя — спрайты сдвигаются
        // (кнопки плейлиста уезжают за пределы окна).
        self.refresh_design_size();
        self.clamp_playlist_scroll();
        self.rebuild_ticker();
        self.rebuild_sprites();
        self.rebuild_text();
    }
}
