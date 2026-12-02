//! Кадр видео: текстура, квад и хит-тест поля.

use super::*;

impl Renderer {
    /// Включает/выключает вывод видео в видеополе главного окна.
    ///
    /// Пока видео активно, [`VIDEO_RECT`] закрывается чёрной подложкой
    /// `video_window`, а сегменты и надписи ЖК-дисплея, индикаторы и бегущая
    /// строка внутри поля не рисуются: кадр не должен просвечивать сквозь них.
    /// Подложка живёт вместе с кадром, поэтому при подавлении (см.
    /// [`Self::set_video_suppressed`]) поле выглядит как обычный ЖК-дисплей.
    pub fn set_video_active(&mut self, active: bool) {
        if self.video_active == active {
            return;
        }
        self.video_active = active;
        if !active {
            self.video_suppressed = false;
            self.clear_video();
        }
        self.rebuild_sprites();
        self.rebuild_text();
        self.rebuild_ticker();
    }

    /// Видео занимает поле прямо сейчас (кадр виден и показания скрыты).
    pub(crate) fn video_covers(&self) -> bool {
        self.video_active && !self.video_suppressed
    }

    /// Показывает или убирает пояснение в видеополе.
    ///
    /// Пояснение занимает верхнюю полосу [`VIDEO_RECT`] и не закрывает цифры
    /// времени. Пока оно видно, бегущая строка не рисуется: она лежит в той же
    /// полосе, и две надписи наложились бы друг на друга.
    pub fn set_video_notice(&mut self, notice: Option<VideoNotice>) {
        if self.video_notice == notice {
            return;
        }
        self.video_notice = notice;
        self.text_dirty = true;
        self.rebuild_text();
        self.rebuild_ticker();
    }

    /// Временно прячет кадр видео, не выбрасывая его текстуру.
    /// Пока кадр скрыт, вместе с ним исчезает и чёрная подложка `video_window`,
    /// поэтому сегменты, цифры, спектр и бегущая строка рисуются поверх
    /// обычного ЖК-дисплея — по нему видно, как меняются громкость и баланс.
    /// Через секунду приложение снимает флаг, и последний кадр (он всё это
    /// время обновлялся в текстуре) возвращается на место.
    pub fn set_video_suppressed(&mut self, suppressed: bool) {
        if self.video_suppressed == suppressed {
            return;
        }
        self.video_suppressed = suppressed;
        self.rebuild_sprites();
        self.rebuild_text();
        self.rebuild_ticker();
    }

    /// Загружает очередной кадр видео и вписывает его в [`VIDEO_RECT`]
    /// с сохранением пропорций (поля letterbox закрывает подложка
    /// `video_window`).
    ///
    /// `pixels` — BGRA сверху вниз, `width * height * 4` байт. Одинаковый
    /// `seq` повторно не загружается: UI может звать метод каждый тик.
    pub fn set_video_frame(&mut self, width: u32, height: u32, seq: u64, pixels: &[u8]) {
        let row = width as usize * 4;
        if width == 0 || height == 0 || pixels.len() < row * height as usize {
            return;
        }
        if seq == self.video_seq {
            return;
        }

        if self.video_dims != (width, height) || self.video_bind_group.is_none() {
            let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("video frame"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Bgra8UnormSrgb,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("video bind group"),
                layout: &self.text_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.sprite_sampler),
                    },
                ],
            });
            self.video_texture = Some(texture);
            self.video_bind_group = Some(bind_group);
            self.video_dims = (width, height);
        }
        let Some(texture) = self.video_texture.as_ref() else {
            return;
        };
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: Some(height),
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );

        // Вписываем кадр в поле по меньшей стороне: 16:9 в поле 2.15:1
        // получит поля слева и справа, вертикальное — сверху и снизу.
        let field_aspect = VIDEO_RECT[2] / VIDEO_RECT[3];
        let video_aspect = width as f32 / height as f32;
        let (x, y, w, h) = if video_aspect > field_aspect {
            let height = VIDEO_RECT[2] / video_aspect;
            (
                VIDEO_RECT[0],
                VIDEO_RECT[1] + (VIDEO_RECT[3] - height) * 0.5,
                VIDEO_RECT[2],
                height,
            )
        } else {
            let width = VIDEO_RECT[3] * video_aspect;
            (
                VIDEO_RECT[0] + (VIDEO_RECT[2] - width) * 0.5,
                VIDEO_RECT[1],
                width,
                VIDEO_RECT[3],
            )
        };
        let mut vertices: Vec<[f32; 4]> = Vec::with_capacity(6);
        push_sprite_quad_uv(
            &mut vertices,
            [x, y, w, h],
            [0.0, 0.0, 1.0, 1.0],
            self.design_size,
        );
        let mut bytes = Vec::with_capacity(6 * 16);
        for vertex in &vertices {
            for value in vertex {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
        }
        self.queue.write_buffer(&self.video_buffer, 0, &bytes);
        self.video_vertices = 6;
        self.video_seq = seq;
    }

    /// Убирает кадр видео с экрана (файл без видеопотока, остановка).
    pub fn clear_video(&mut self) {
        self.video_vertices = 0;
        self.video_seq = 0;
        self.video_texture = None;
        self.video_bind_group = None;
        self.video_dims = (0, 0);
    }

    /// В видеополе сейчас есть кадр (квад кадра нарисован).
    ///
    /// Приложение проверяет это как страховку: если поле активно, а кадра
    /// нет (поверхность пересоздана, кадр очищен при смене трека), последний
    /// показанный кадр возвращается, и поле не остаётся чёрным.
    pub fn has_video_frame(&self) -> bool {
        self.video_vertices > 0
    }

    /// Состояние видеополя: (активно, временно скрыто, кадр нарисован).
    pub fn video_state(&self) -> (bool, bool, bool) {
        (
            self.video_active,
            self.video_suppressed,
            self.video_vertices > 0,
        )
    }

    /// Лежит ли точка (в физических пикселях окна) в видеополе главного окна.
    ///
    /// Хит-тест двойного клика: по нему приложение отличает клик по кадру
    /// (вход в полноэкранный режим) от клика по остальному интерфейсу.
    pub fn video_at(&self, position: PhysicalPosition<f64>) -> bool {
        if self.kind != WindowKind::Main {
            return false;
        }
        let point = self.design_point(position);
        point[0] >= VIDEO_RECT[0]
            && point[0] < VIDEO_RECT[0] + VIDEO_RECT[2]
            && point[1] >= VIDEO_RECT[1]
            && point[1] < VIDEO_RECT[1] + VIDEO_RECT[3]
    }
}
