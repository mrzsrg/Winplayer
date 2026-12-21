//! Поверхность окна: размер, ресайз и силуэт.

use super::*;

impl Renderer {
    /// Пересоздаёт цель кадра под новый размер окна: поверхность swapchain
    /// переконфигурируется, а слоистому окну нужна новая текстура с буфером.
    pub(crate) fn resize_target(&mut self, size: PhysicalSize<u32>) {
        self.config.width = size.width;
        self.config.height = size.height;
        if let Some(surface) = self.surface.as_ref() {
            surface.configure(&self.device, &self.config);
        } else if self.layered.is_some() {
            let format = self.config.format;
            self.layered = Some(LayeredTarget::new(&self.device, format, size));
        }
    }

    /// Догоняет цель кадра до текущего размера окна.
    ///
    /// Во время перетаскивания [`Renderer::resize_live`] меняет только
    /// геометрию: пересоздание swapchain'а (или буфера слоистого окна) на
    /// каждый шаг мыши стоит дороже самого шага и задерживает очередь событий.
    /// Цель обновляется перед кадром, поэтому содержимое всегда рисуется в
    /// актуальном размере окна, а промежуточные шаги система показывает,
    /// растягивая последний кадр.
    pub(crate) fn sync_target(&mut self) {
        let width = self.size.width.max(1);
        let height = self.size.height.max(1);
        if self.config.width == width && self.config.height == height {
            return;
        }
        self.resize_target(PhysicalSize::new(width, height));
    }

    pub fn resize(&mut self, size: PhysicalSize<u32>) {
        if size.width == 0 || size.height == 0 || size == self.size {
            return;
        }
        self.size = size;
        self.refresh_design_size();
        self.clamp_playlist_scroll();
        self.resize_target(size);
        self.text_layer = create_text_layer(
            &self.device,
            &self.text_layout,
            &self.sprite_sampler,
            size.width,
            size.height,
        );
        self.reset_text_quad();
        self.rebuild_ticker();
        self.rebuild_sprites();
        self.rebuild_text();
    }

    /// Контур окна в физических пикселях: `(y, x0, x1)` на каждую строку.
    ///
    /// `None` — поверхность умеет premultiplied alpha: форму задаёт сам
    /// альфа-канал фона, и оконный регион не нужен. Иначе приложение обязано
    /// применить контур к окну (`SetWindowRgn` на Windows), иначе прозрачные
    /// уголки фона дорисуются чёрным прямоугольником (так ведёт себя DX12:
    /// у него единственный режим поверхности — `Opaque`).
    pub fn window_shape(&self) -> Option<Vec<(u32, u32, u32)>> {
        if self.alpha_premultiplied {
            return None;
        }
        // Без ленты катушки не рисуются, значит и в регион не входят: иначе у
        // окна остались бы невидимые «уши» за кромкой корпуса. Во время записи
        // лента заправлена, поэтому регион снова включает катушки.
        let mask = match self.shape_mask_plain.as_ref() {
            Some(plain) if !self.nota_has_tape() => plain,
            _ => self.shape_mask.as_ref()?,
        };
        Some(shape_to_window(
            mask,
            self.design_size,
            self.playlist_footer_top(),
            self.size,
        ))
    }

    /// Заправлена ли лента: в плейлисте есть треки или идёт запись.
    ///
    /// У остальных окон (и если окно ещё не создано) — `true`: катушки есть
    /// только у «Ноты», и отсутствие ленты их не касается.
    pub(crate) fn nota_has_tape(&self) -> bool {
        self.nota.as_ref().is_none_or(|nota| nota_has_tape(nota))
    }
}
