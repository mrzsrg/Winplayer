//! Кадр: swapchain, слоистое окно и запись проходов.

use super::*;

impl Renderer {
    pub fn render(&mut self) -> Result<(), RenderError> {
        if self.text_dirty {
            self.rebuild_text();
        }
        // Поверхность догоняет окно только здесь: живой ресайз меняет размер
        // на каждый шаг мыши, а swapchain пересоздаётся под кадр.
        self.sync_target();
        if self.layered.is_some() {
            self.render_layered();
            return Ok(());
        }
        let Some(surface) = self.surface.as_ref() else {
            return Ok(());
        };
        let output = match surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(texture)
            | wgpu::CurrentSurfaceTexture::Suboptimal(texture) => texture,
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                return Ok(());
            }
            wgpu::CurrentSurfaceTexture::Outdated => return Err(RenderError::Outdated),
            wgpu::CurrentSurfaceTexture::Lost => return Err(RenderError::Lost),
            wgpu::CurrentSurfaceTexture::Validation => return Err(RenderError::Validation),
        };
        let view = output
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("frame encoder"),
            });
        self.record_frame(&mut encoder, &view);
        self.queue.submit(Some(encoder.finish()));
        self.queue.present(output);
        Ok(())
    }

    /// Рисует кадр слоистого окна и копирует пиксели в память.
    ///
    /// Прочитать кадр обратно приходится потому, что `UpdateLayeredWindow`
    /// (единственный способ отдать окну попиксельную альфу на Windows) берёт
    /// пиксели из памяти. Один кадр «Ноты» — это ~1.1 МБ, на слабых машинах
    /// копирование стоит 1-3 мс, зато прозрачность честная.
    pub(crate) fn render_layered(&mut self) {
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("layered frame encoder"),
            });
        {
            let Some(target) = self.layered.as_ref() else {
                return;
            };
            self.record_frame(&mut encoder, &target.view);
            encoder.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo {
                    texture: &target.texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyBufferInfo {
                    buffer: &target.buffer,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(target.padded_row),
                        rows_per_image: Some(target.size.height),
                    },
                },
                wgpu::Extent3d {
                    width: target.size.width,
                    height: target.size.height,
                    depth_or_array_layers: 1,
                },
            );
        }
        self.queue.submit(Some(encoder.finish()));
        let Some(target) = self.layered.as_mut() else {
            return;
        };
        let slice = target.buffer.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        let row_bytes = target.size.width as usize * 4;
        let row_stride = target.padded_row as usize;
        if let Ok(data) = slice.get_mapped_range() {
            for (row, chunk) in data.chunks(row_stride).enumerate() {
                let Some(dst) = target
                    .pixels
                    .get_mut(row * row_bytes..(row + 1) * row_bytes)
                else {
                    break;
                };
                dst.copy_from_slice(&chunk[..row_bytes]);
            }
        }
        target.buffer.unmap();
    }

    /// Кадр слоистого окна: BGRA с premultiplied alpha, строки без выравнивания.
    ///
    /// `None` — окно выводится через swapchain, и кадр отдавать системе не нужно.
    pub fn layered_frame(&self) -> Option<(&[u8], PhysicalSize<u32>)> {
        let target = self.layered.as_ref()?;
        Some((&target.pixels, target.size))
    }

    /// Кадр окна должен попасть в систему через `UpdateLayeredWindow`.
    pub fn is_layered(&self) -> bool {
        self.layered.is_some()
    }

    /// Записывает в `encoder` проход отрисовки всего кадра в `view`.
    pub(crate) fn record_frame(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
    ) {
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("background pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        // Прозрачный старт кадра: там, где у фонового спрайта
                        // альфа = 0 (скругленные уголки), проявится стол/окна за ним.
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.0,
                            g: 0.0,
                            b: 0.0,
                            a: 0.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            // Подложка счётчика «Ноты» рисуется ДО фона. В фоне прорезано
            // окно, и только он может обрезать длинные ленты по кромке.
            // Остальные окна начинают сразу с фона.
            if self.sprite_vertices > 0 && self.sprite_underlay_draws > 0 {
                pass.set_pipeline(&self.sprite_pipeline);
                pass.set_vertex_buffer(0, self.sprite_buffer.slice(..));
                for draw in &self.sprite_draws[..self.sprite_underlay_draws] {
                    if let Some(sprite) = self.sprites.get(&draw.name) {
                        pass.set_bind_group(0, &sprite.bind_group, &[]);
                        pass.draw(draw.start..draw.start + draw.count, 0..1);
                    }
                }
            }
            // У списков (плейлист, библиотека) фон собирается из трёх
            // sprite-срезов (см. rebuild_sprites), поэтому общий полноэкранный
            // фон здесь не рисуем.
            if !self.kind.is_list() {
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, &self.bind_group, &[]);
                pass.draw(0..3, 0..1);
            }
            if self.sprite_vertices > 0 {
                pass.set_pipeline(&self.sprite_pipeline);
                pass.set_vertex_buffer(0, self.sprite_buffer.slice(..));
                for draw in &self.sprite_draws[self.sprite_underlay_draws..] {
                    if let Some(sprite) = self.sprites.get(&draw.name) {
                        pass.set_bind_group(0, &sprite.bind_group, &[]);
                        pass.draw(draw.start..draw.start + draw.count, 0..1);
                    }
                }
            }
            if self.ticker_vertices > 0 {
                pass.set_pipeline(&self.ticker_pipeline);
                pass.set_vertex_buffer(0, self.ticker_buffer.slice(..));
                pass.draw(0..self.ticker_vertices, 0..1);
            }
            if self.text_vertices > 0 && self.font.is_some() {
                pass.set_pipeline(&self.text_pipeline);
                pass.set_bind_group(0, &self.text_layer.bind_group, &[]);
                pass.set_vertex_buffer(0, self.text_buffer.slice(..));
                pass.draw(0..self.text_vertices, 0..1);
            }
            // Видео — последним слоем, поверх спрайтов и надписей. Кадр
            // непрозрачный, поэтому alpha blending ничего не портит. На
            // выключенном приборе кадр не рисуется вовсе: он не должен
            // перекрывать погасание табло.
            if self.power == PowerState::On
                && self.video_vertices > 0
                && !self.video_suppressed
                && let Some(bind_group) = self.video_bind_group.as_ref()
            {
                pass.set_pipeline(&self.sprite_pipeline);
                pass.set_bind_group(0, bind_group, &[]);
                pass.set_vertex_buffer(0, self.video_buffer.slice(..));
                pass.draw(0..self.video_vertices, 0..1);
            }
        }
    }

    pub fn size(&self) -> PhysicalSize<u32> {
        self.size
    }
}
