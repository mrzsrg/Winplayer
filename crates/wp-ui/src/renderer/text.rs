//! Текстовый слой: пересборка, живой ресайз и сброс квада.

use super::*;

impl Renderer {
    /// Возвращает текстовый квад в штатный режим: текстура натянута на всё окно.
    ///
    /// Так выглядит кадр после полной пересборки текста — текстура и окно
    /// совпадают пиксель в пиксель.
    pub(crate) fn reset_text_quad(&mut self) {
        let bytes = self
            .vinyl_text_quad()
            .unwrap_or_else(|| text_quad_bytes([1.0, 1.0]));
        self.queue.write_buffer(&self.text_buffer, 0, &bytes);
        self.text_quad_natural = false;
    }

    /// Текстовый квад основного окна «винил»: надпись написана на пластинке,
    /// поэтому квад поворачивается вокруг шпинделя вместе с диском.
    ///
    /// Текстовый слой растеризован на всё окно, но в нём есть только название
    /// трека, поэтому вместо растяжки всей текстуры на окно выдаётся только
    /// повёрнутая область прямоугольника надписи: текст крутится жёстко, как
    /// напечатанный на этикетке. Область берётся с запасом в пару пикселей,
    /// чтобы сглаживание по краям глифов не обрезалось границей квада.
    /// У DJ-вертушки названия нет — квад не нужен.
    pub(super) fn vinyl_text_quad(&self) -> Option<Vec<u8>> {
        let vinyl = self.vinyl.as_ref()?;
        let rect = vinyl_title_rect_for(self.kind)?;
        let fx = self.size.width as f32 / self.design_size[0].max(1.0);
        let fy = self.size.height as f32 / self.design_size[1].max(1.0);
        // Прямоугольник надписи в пикселях окна, с запасом под сглаживание.
        let margin = 2.0;
        let x0 = rect[0] * fx - margin;
        let y0 = rect[1] * fy - margin;
        let x1 = (rect[0] + rect[2]) * fx + margin;
        let y1 = (rect[1] + rect[3]) * fy + margin;
        // Поворот вокруг центра пластинки в пиксельном пространстве:
        // отображение дизайн→пиксели анизотропно, если окно растянуто не по
        // пропорциям дизайна, и поворот именно в пикселях совпадает с поворотом
        // спрайтов диска на экране.
        let pivot = vinyl_disk_pivot_for(self.kind);
        let pv = [pivot[0] * fx, pivot[1] * fy];
        let (sin, cos) = vinyl.angle.sin_cos();
        let rotate = |x: f32, y: f32| -> [f32; 2] {
            let dx = x - pv[0];
            let dy = y - pv[1];
            [pv[0] + dx * cos - dy * sin, pv[1] + dx * sin + dy * cos]
        };
        let [tl, tr, br, bl] = [
            rotate(x0, y0),
            rotate(x1, y0),
            rotate(x1, y1),
            rotate(x0, y1),
        ];
        // UV-координаты области внутри текстовой текстуры.
        let tw = self.text_layer.width.max(1) as f32;
        let th = self.text_layer.height.max(1) as f32;
        let u0 = (x0 / tw).clamp(0.0, 1.0);
        let v0 = (y0 / th).clamp(0.0, 1.0);
        let u1 = (x1 / tw).clamp(0.0, 1.0);
        let v1 = (y1 / th).clamp(0.0, 1.0);
        let to_ndc = |p: [f32; 2]| -> [f32; 2] {
            [
                2.0 * p[0] / self.size.width.max(1) as f32 - 1.0,
                1.0 - 2.0 * p[1] / self.size.height.max(1) as f32,
            ]
        };
        let [tl, tr, br, bl] = [tl, tr, br, bl].map(to_ndc);
        // Порядок вершин как у [`text_quad_vertices`]: два треугольника.
        let vertices = [
            [tl[0], tl[1], u0, v0],
            [tr[0], tr[1], u1, v0],
            [bl[0], bl[1], u0, v1],
            [tr[0], tr[1], u1, v0],
            [br[0], br[1], u1, v1],
            [bl[0], bl[1], u0, v1],
        ];
        let mut data = Vec::with_capacity(vertices.len() * 16);
        for vertex in vertices {
            for value in vertex {
                data.extend_from_slice(&value.to_le_bytes());
            }
        }
        Some(data)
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
        let bytes = self
            .vinyl_text_quad()
            .unwrap_or_else(|| text_quad_bytes(fit));
        self.queue.write_buffer(&self.text_buffer, 0, &bytes);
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
