//! Состояние и параметры всплывающих элементов управления видео.

use super::*;

/// Текстура оверлея: PNG-слой PSD, натянутый на свой bbox.
pub(crate) struct OverlayTexture {
    pub(crate) _texture: wgpu::Texture,
    pub(crate) bind_group: wgpu::BindGroup,
}

/// Всплывающее управление полноэкранного видео.
///
/// Рисуется поверх кадра: шкала с заливкой и ползунком, кнопки
/// prev/play-pause/next, громкость с процентом, прошедшее/оставшееся время и
/// название трека. Появляется при движении курсора к нижней части окна,
/// плавно прячется после паузы — как в Windows Media Player. Спрайты
/// экспортируются `tools/export_video_controls.py`.
pub(crate) struct VideoControls {
    pub(crate) device: wgpu::Device,
    pub(crate) layout: wgpu::BindGroupLayout,
    pub(crate) sampler: wgpu::Sampler,
    pub(crate) pipeline: wgpu::RenderPipeline,
    pub(crate) vertex_buffer: wgpu::Buffer,
    pub(crate) sprites: HashMap<String, OverlayTexture>,
    pub(crate) text_layer: TextLayer,
    pub(crate) font: Option<Font>,
    pub(crate) size: PhysicalSize<u32>,
    /// Целевое состояние: true — управление должно быть видно.
    pub(crate) visible: bool,
    /// Текущая прозрачность анимации (0…1).
    pub(crate) alpha: f32,
    pub(crate) playing: bool,
    pub(crate) position: f64,
    pub(crate) duration: f64,
    /// Громкость (0…1) для шкалы и процента справа.
    pub(crate) volume: f32,
    pub(crate) title: String,
    pub(crate) elapsed_text: String,
    pub(crate) remaining_text: String,
    pub(crate) volume_text: String,
    pub(crate) text_dirty: bool,
    pub(crate) hover_play: bool,
    pub(crate) hover_prev: bool,
    pub(crate) hover_next: bool,
    pub(crate) hover_seek: bool,
    pub(crate) hover_volume: bool,
    pub(crate) dragging: bool,
    pub(crate) volume_dragging: bool,
}

impl VideoControls {
    pub(crate) fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        format: wgpu::TextureFormat,
        sprite_dir: &Path,
        size: PhysicalSize<u32>,
    ) -> Result<Self> {
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("video controls sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("video controls bind group layout"),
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
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("video controls pipeline layout"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("video controls shader"),
            source: wgpu::ShaderSource::Wgsl(VIDEO_OVERLAY_SHADER.into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("video controls pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_overlay"),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: 20,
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
                        wgpu::VertexAttribute {
                            offset: 16,
                            shader_location: 2,
                            format: wgpu::VertexFormat::Float32,
                        },
                    ],
                })],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_overlay"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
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
        let vertex_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("video controls vertices"),
            size: (MAX_VIDEO_CONTROLS_VERTICES * 20) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let mut sprites = HashMap::new();
        for name in [
            "video_track",
            "video_fill",
            "video_handle",
            "video_handle_core",
            "video_handle_hover",
            "video_prev",
            "video_play",
            "video_pause",
            "video_next",
            "video_volume_icon",
            "video_volume_track",
            "video_volume_fill",
            "video_volume_handle",
            "video_volume_handle_core",
            "video_volume_handle_hover",
        ] {
            let path = sprite_dir.join(format!("{name}.png"));
            let image = image::open(&path)
                .with_context(|| format!("open video control sprite {}", path.display()))?
                .to_rgba8();
            let (width, height) = image.dimensions();
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("video control sprite"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8UnormSrgb,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                image.as_raw(),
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
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("video control sprite bind group"),
                layout: &layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&sampler),
                    },
                ],
            });
            sprites.insert(
                name.to_owned(),
                OverlayTexture {
                    _texture: texture,
                    bind_group,
                },
            );
        }

        let strip_height = strip_height_for(size);
        let text_layer = create_text_layer(device, &layout, &sampler, size.width, strip_height);
        let font = load_ui_font();
        if font.is_none() {
            log::warn!("video controls: no UI font — timers and title will be hidden");
        }

        Ok(Self {
            device: device.clone(),
            layout,
            sampler,
            pipeline,
            vertex_buffer,
            sprites,
            text_layer,
            font,
            size,
            visible: false,
            alpha: 0.0,
            playing: false,
            position: 0.0,
            duration: 0.0,
            volume: 1.0,
            title: String::new(),
            elapsed_text: String::new(),
            remaining_text: String::new(),
            volume_text: String::new(),
            text_dirty: true,
            hover_play: false,
            hover_prev: false,
            hover_next: false,
            hover_seek: false,
            hover_volume: false,
            dragging: false,
            volume_dragging: false,
        })
    }

    pub(crate) fn resize(&mut self, size: PhysicalSize<u32>) {
        if size == self.size {
            return;
        }
        self.size = size;
        self.text_layer = create_text_layer(
            &self.device,
            &self.layout,
            &self.sampler,
            size.width,
            self.strip_height(),
        );
        self.text_dirty = true;
    }

    pub(crate) fn set_state(
        &mut self,
        playing: bool,
        position: f64,
        duration: f64,
        volume: f32,
        title: &str,
    ) {
        self.playing = playing;
        self.position = position;
        self.duration = duration;
        self.volume = volume.clamp(0.0, 1.0);
        let elapsed = format_control_time(position);
        let remaining = format_control_time((duration - position).max(0.0));
        let volume_text = format!("{:.0} %", self.volume * 100.0);
        if self.elapsed_text != elapsed
            || self.remaining_text != remaining
            || self.volume_text != volume_text
            || self.title != title
        {
            self.elapsed_text = elapsed;
            self.remaining_text = remaining;
            self.volume_text = volume_text;
            self.title.clear();
            self.title.push_str(title);
            self.text_dirty = true;
        }
    }

    pub(crate) fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
    }

    pub(crate) fn advance(&mut self, dt: f32) -> bool {
        let target = if self.visible { 1.0 } else { 0.0 };
        let step = (dt.max(0.0) / VIDEO_CONTROLS_FADE_SECS).min(1.0);
        let next = if self.alpha < target {
            (self.alpha + step).min(target)
        } else {
            (self.alpha - step).max(target)
        };
        if (next - self.alpha).abs() > f32::EPSILON {
            self.alpha = next;
            true
        } else {
            self.alpha = target;
            false
        }
    }

    pub(crate) fn interactive(&self) -> bool {
        self.visible || self.alpha > 0.05
    }

    pub(crate) fn progress(&self) -> f32 {
        if self.duration > 0.0 {
            (self.position / self.duration).clamp(0.0, 1.0) as f32
        } else {
            0.0
        }
    }
}
