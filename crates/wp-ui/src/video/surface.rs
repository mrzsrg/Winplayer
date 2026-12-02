//! Поверхность полноэкранного видео и работа с кадрами.

use super::controls::VideoControls;
use super::*;

/// Отдельная поверхность для полноэкранного видео.
///
/// Это не полноценный [`Renderer`]: рисовать нужно только кадр, поэтому нет
/// ни спрайтов, ни текста, ни фона. Пайплайн тот же, что у спрайтов, но без
/// альфа-смешивания: кадр непрозрачный, а поля вокруг него закрывает чёрный
/// клир. Окно открывается двойным левым кликом по видеополю.
pub struct VideoSurface {
    pub(crate) surface: wgpu::Surface<'static>,
    pub(crate) device: wgpu::Device,
    pub(crate) queue: wgpu::Queue,
    pub(crate) config: wgpu::SurfaceConfiguration,
    pub(crate) pipeline: wgpu::RenderPipeline,
    pub(crate) buffer: wgpu::Buffer,
    pub(crate) layout: wgpu::BindGroupLayout,
    pub(crate) sampler: wgpu::Sampler,
    pub(crate) bind_group: Option<wgpu::BindGroup>,
    pub(crate) texture: Option<wgpu::Texture>,
    pub(crate) dims: (u32, u32),
    pub(crate) seq: u64,
    pub(crate) vertices: u32,
    pub(crate) size: PhysicalSize<u32>,
    /// Всплывающее управление. `None` — спрайты не нашлись, видео всё равно
    /// работает (просто без оверлея).
    pub(crate) controls: Option<VideoControls>,
}

impl VideoSurface {
    /// `controls_dir` — папка PNG оверлея (`assets/sprites/video_control`).
    pub fn new(gpu: &GpuContext, window: Arc<Window>, controls_dir: &Path) -> Result<Self> {
        let size = window.inner_size();
        let surface = gpu
            .instance
            .create_surface(window)
            .context("create video surface")?;
        let capabilities = surface.get_capabilities(&gpu.adapter);
        let format = capabilities
            .formats
            .iter()
            .copied()
            .find(wgpu::TextureFormat::is_srgb)
            .or_else(|| capabilities.formats.first().copied())
            .unwrap_or(wgpu::TextureFormat::Bgra8UnormSrgb);
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::Fifo,
            color_space: wgpu::SurfaceColorSpace::Auto,
            desired_maximum_frame_latency: 2,
            alpha_mode: capabilities
                .alpha_modes
                .first()
                .copied()
                .unwrap_or(wgpu::CompositeAlphaMode::Opaque),
            view_formats: vec![],
        };
        surface.configure(&gpu.device, &config);

        let layout = gpu
            .device
            .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("video surface bind group layout"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                ],
            });
        let pipeline_layout = gpu
            .device
            .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("video surface pipeline layout"),
                bind_group_layouts: &[Some(&layout)],
                immediate_size: 0,
            });
        let shader = gpu
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("video surface shader"),
                source: wgpu::ShaderSource::Wgsl(SPRITE_SHADER.into()),
            });
        let pipeline = gpu
            .device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("video surface pipeline"),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs_sprite"),
                    buffers: &[Some(wgpu::VertexBufferLayout {
                        array_stride: 16,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &[
                            wgpu::VertexAttribute {
                                offset: 0,
                                shader_location: 0,
                                format: wgpu::VertexFormat::Float32x2,
                            },
                            wgpu::VertexAttribute {
                                offset: 8,
                                shader_location: 1,
                                format: wgpu::VertexFormat::Float32x2,
                            },
                        ],
                    })],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some("fs_sprite"),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: Default::default(),
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            });
        let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("video surface quad"),
            size: 6 * 16,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let sampler = gpu.device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("video surface sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let controls = match VideoControls::new(&gpu.device, &gpu.queue, format, controls_dir, size)
        {
            Ok(controls) => Some(controls),
            Err(error) => {
                log::warn!("video controls: {error:#}");
                None
            }
        };

        Ok(Self {
            surface,
            device: gpu.device.clone(),
            queue: gpu.queue.clone(),
            config,
            pipeline,
            buffer,
            layout,
            sampler,
            bind_group: None,
            texture: None,
            dims: (0, 0),
            seq: 0,
            vertices: 0,
            size,
            controls,
        })
    }

    /// Новый размер окна (полноэкранное окно могут перетащить на другой монитор).
    pub fn resize(&mut self, size: PhysicalSize<u32>) {
        if size.width == 0 || size.height == 0 || size == self.size {
            return;
        }
        self.size = size;
        self.config.width = size.width;
        self.config.height = size.height;
        self.surface.configure(&self.device, &self.config);
        if let Some(controls) = self.controls.as_mut() {
            controls.resize(size);
        }
        self.rebuild_quad();
    }

    /// В окне есть кадр (квад кадра нарисован).
    ///
    /// `false` — полноэкранное окно открылось раньше, чем декодер выдал
    /// первый кадр (конец файла, только что сделанная перемотка): приложение
    /// подставляет последний показанный кадр, чтобы окно не было чёрным.
    pub fn has_frame(&self) -> bool {
        self.vertices > 0
    }

    /// Обновляет состояние оверлея: play/pause, позиция, длительность,
    /// громкость и название.
    pub fn set_controls(
        &mut self,
        playing: bool,
        position: f64,
        duration: f64,
        volume: f32,
        title: &str,
    ) {
        if let Some(controls) = self.controls.as_mut() {
            controls.set_state(playing, position, duration, volume, title);
        }
    }

    /// Показывать (`true`) или прятать (`false`) управление.
    pub fn set_controls_visible(&mut self, visible: bool) {
        if let Some(controls) = self.controls.as_mut() {
            controls.set_visible(visible);
        }
    }

    /// Продвигает анимацию всплывания/скрытия. `true` — нужен новый кадр.
    pub fn advance_controls(&mut self, dt: f32) -> bool {
        self.controls
            .as_mut()
            .is_some_and(|controls| controls.advance(dt))
    }

    /// Текущая прозрачность оверлея (0 — скрыт, 1 — виден).
    pub fn controls_alpha(&self) -> f32 {
        self.controls
            .as_ref()
            .map_or(0.0, |controls| controls.alpha)
    }

    /// Обновляет подсветку под курсором. `true` — что-то изменилось.
    pub fn set_controls_hover(&mut self, cursor: PhysicalPosition<f64>) -> bool {
        self.controls
            .as_mut()
            .is_some_and(|controls| controls.set_hover(cursor))
    }

    /// Включает/выключает «захват» ползунка.
    pub fn set_controls_dragging(&mut self, dragging: bool) -> bool {
        self.controls
            .as_mut()
            .is_some_and(|controls| controls.set_dragging(dragging))
    }

    /// Включает/выключает «захват» ползунка громкости.
    pub fn set_controls_volume_dragging(&mut self, dragging: bool) -> bool {
        self.controls
            .as_mut()
            .is_some_and(|controls| controls.set_volume_dragging(dragging))
    }

    /// Что находится под курсором в оверлее.
    pub fn controls_hit(&self, cursor: PhysicalPosition<f64>) -> Option<VideoControlHit> {
        self.controls
            .as_ref()
            .and_then(|controls| controls.hit_test(cursor))
    }

    /// Доля длительности по X-координате курсора на шкале.
    pub fn controls_seek_fraction(&self, x: f64) -> f32 {
        self.controls
            .as_ref()
            .map_or(0.0, |controls| controls.seek_fraction(x))
    }

    /// Значение громкости (0…1) по X-координате курсора на её шкале.
    pub fn controls_volume_fraction(&self, x: f64) -> f32 {
        self.controls
            .as_ref()
            .map_or(0.0, |controls| controls.volume_fraction(x))
    }

    /// Загружает кадр (BGRA, сверху вниз). Повторный `seq` игнорируется.
    pub fn set_frame(&mut self, width: u32, height: u32, seq: u64, pixels: &[u8]) {
        let row = width as usize * 4;
        if width == 0 || height == 0 || pixels.len() < row * height as usize {
            return;
        }
        if seq == self.seq {
            return;
        }
        if self.dims != (width, height) || self.bind_group.is_none() {
            let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("video surface frame"),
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
                label: Some("video surface bind group"),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                ],
            });
            self.texture = Some(texture);
            self.bind_group = Some(bind_group);
            self.dims = (width, height);
        }
        let Some(texture) = self.texture.as_ref() else {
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
        self.seq = seq;
        self.rebuild_quad();
    }

    /// Пересчитывает letterbox-квад под текущий размер окна и кадра.
    pub(crate) fn rebuild_quad(&mut self) {
        let (width, height) = self.dims;
        if width == 0 || height == 0 || self.size.width == 0 || self.size.height == 0 {
            self.vertices = 0;
            return;
        }
        let window_aspect = self.size.width as f32 / self.size.height as f32;
        let video_aspect = width as f32 / height as f32;
        let (x, y, w, h) = if video_aspect > window_aspect {
            let height = self.size.width as f32 / video_aspect;
            (
                0.0,
                (self.size.height as f32 - height) * 0.5,
                self.size.width as f32,
                height,
            )
        } else {
            let width = self.size.height as f32 * video_aspect;
            (
                (self.size.width as f32 - width) * 0.5,
                0.0,
                width,
                self.size.height as f32,
            )
        };
        let design = [self.size.width as f32, self.size.height as f32];
        let mut vertices: Vec<[f32; 4]> = Vec::with_capacity(6);
        push_sprite_quad_uv(&mut vertices, [x, y, w, h], [0.0, 0.0, 1.0, 1.0], design);
        let mut bytes = Vec::with_capacity(6 * 16);
        for vertex in &vertices {
            for value in vertex {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
        }
        self.queue.write_buffer(&self.buffer, 0, &bytes);
        self.vertices = 6;
    }

    pub fn render(&mut self) -> Result<(), RenderError> {
        let output = match self.surface.get_current_texture() {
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
                label: Some("video frame encoder"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("video pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            if self.vertices > 0
                && let Some(bind_group) = self.bind_group.as_ref()
            {
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, bind_group, &[]);
                pass.set_vertex_buffer(0, self.buffer.slice(..));
                pass.draw(0..self.vertices, 0..1);
            }
            if let Some(controls) = self.controls.as_mut() {
                controls.render(&mut pass, &self.queue);
            }
        }
        self.queue.submit(Some(encoder.finish()));
        self.queue.present(output);
        Ok(())
    }
}
