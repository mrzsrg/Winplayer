//! Создание рендерера: конвейеры, буферы и начальные текстуры.

use super::*;

impl Renderer {
    pub fn new(
        gpu: &GpuContext,
        window: Arc<Window>,
        kind: WindowKind,
        background_path: &Path,
        sprite_dir: &Path,
        size: PhysicalSize<u32>,
    ) -> Result<Self> {
        log::info!("Renderer::new({}) starting...", kind.title());
        let surface = gpu
            .instance
            .create_surface(window)
            .context("create wgpu surface")?;
        log::info!("Renderer::new({}) surface created", kind.title());
        log::info!("Renderer::new({}) adapter obtained", kind.title());

        let device = gpu.device.clone();
        let queue = gpu.queue.clone();

        log::info!("Renderer::new({}) capabilities obtained", kind.title());
        let capabilities = surface.get_capabilities(&gpu.adapter);
        let surface_format = capabilities
            .formats
            .iter()
            .copied()
            .find(wgpu::TextureFormat::is_srgb)
            .unwrap_or(capabilities.formats[0]);
        let present_mode = if capabilities
            .present_modes
            .contains(&wgpu::PresentMode::Fifo)
        {
            wgpu::PresentMode::Fifo
        } else {
            capabilities.present_modes[0]
        };
        // Шейдер фона уже переводит цвет в premultiplied alpha
        // (color.rgb *= color.a), поэтому поверхность должна использовать
        // Premultiplied, иначе прозрачные пиксели compositing'атся неверно.
        let alpha_mode = if capabilities
            .alpha_modes
            .contains(&wgpu::CompositeAlphaMode::PreMultiplied)
        {
            wgpu::CompositeAlphaMode::PreMultiplied
        } else if capabilities
            .alpha_modes
            .contains(&wgpu::CompositeAlphaMode::Opaque)
        {
            // DX12/GL/WARP рекламируют только Opaque: альфа-канал поверхности
            // игнорируется, и прозрачные уголки фона стали бы чёрными.
            // Форму окна в этом случае задаёт оконный регион (см.
            // [`Renderer::window_shape`]).
            wgpu::CompositeAlphaMode::Opaque
        } else {
            capabilities.alpha_modes[0]
        };
        let mut alpha_premultiplied = alpha_mode == wgpu::CompositeAlphaMode::PreMultiplied;
        log::info!(
            "window {} surface alpha_mode: {:?} (available: {:?})",
            kind.title(),
            alpha_mode,
            capabilities.alpha_modes
        );
        if !alpha_premultiplied {
            log::warn!(
                "window {}: поверхность не поддерживает premultiplied alpha — \
                 форма окна будет задана оконным регионом, иначе прозрачные \
                 уголки фона выводятся чёрным прямоугольником",
                kind.title()
            );
        }
        // «Ноте» оконного региона недостаточно: у катушек прозрачные окна
        // ВНУТРИ внешнего контура, а регион умеет обрезать только контур.
        // Поэтому без premultiplied alpha её кадр выводится слоистым окном:
        // рисуется в текстуру, копируется в память и отдаётся системе через
        // `UpdateLayeredWindow` — она компонует его с рабочим столом
        // попиксельно, как если бы поверхность умела альфу.
        let layered_output = kind == WindowKind::Nota && !alpha_premultiplied;
        // DIB-секция для `UpdateLayeredWindow` — это BGRA, поэтому и цель
        // рендера берём BGRA (sRGB, как у поверхности окна на других ПК).
        let format = if layered_output {
            wgpu::TextureFormat::Bgra8UnormSrgb
        } else {
            surface_format
        };
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode,
            alpha_mode,
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        let layered = if layered_output {
            // Альфу кадра компонует система, значит регион окна не нужен:
            // `window_shape` вернёт `None`, и силуэт не будет обрезать окна
            // катушек чёрным.
            alpha_premultiplied = true;
            log::info!(
                "window {}: premultiplied alpha недоступен — кадр выводится \
                 слоистым окном (UpdateLayeredWindow)",
                kind.title()
            );
            Some(LayeredTarget::new(&device, format, size))
        } else {
            None
        };
        let surface = if layered.is_some() {
            // Swapchain не создаём: содержимое окна задаёт слоистый кадр.
            None
        } else {
            surface.configure(&device, &config);
            Some(surface)
        };
        log::info!(
            "Renderer::new({}) surface configured, loading background",
            kind.title()
        );

        // У кассеты нет общего фона: оболочка рисуется спрайтом поверх
        // катушек, поэтому фон делаем прозрачным.
        let mut image = if kind == WindowKind::Kassette {
            image::RgbaImage::from_pixel(1, 1, image::Rgba([0, 0, 0, 0]))
        } else {
            image::open(background_path)
                .with_context(|| format!("open background {}", background_path.display()))?
                .to_rgba8()
        };
        bleed_edge_rgb(&mut image, EDGE_BLEED_PASSES);
        // Силуэт окна нужен только фолбэку без premultiplied alpha. У «Ноты»
        // их два: с катушками и без них — катушки и плёнка рисуются только
        // при непустом плейлисте (см. `Renderer::set_nota_tracks`).
        let mut background_shape = None;
        let mut plain_shape = None;
        if kind != WindowKind::Kassette && !alpha_premultiplied {
            if kind == WindowKind::Nota {
                let masks = nota_shape_masks(&image, sprite_dir);
                background_shape = Some(masks.with_reels);
                plain_shape = Some(masks.plain);
            } else {
                background_shape = Some(ShapeMask::from_image(
                    &image,
                    if kind.is_list() {
                        ShapeLayout::List
                    } else {
                        ShapeLayout::Direct
                    },
                    kind.design_size()[1],
                ));
            }
        }
        let (width, height) = image.dimensions();
        let mips = build_mip_chain(image);
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("main background"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: mips.len() as u32,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        for (level, mip) in mips.iter().enumerate() {
            let mip_width = mip.width();
            let mip_height = mip.height();
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &texture,
                    mip_level: level as u32,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                mip,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(4 * mip_width),
                    rows_per_image: Some(mip_height),
                },
                wgpu::Extent3d {
                    width: mip_width,
                    height: mip_height,
                    depth_or_array_layers: 1,
                },
            );
        }
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("background sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("background bind group layout"),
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
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("background bind group"),
            layout: &bind_group_layout,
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
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("background pipeline layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("background shader"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("background pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    // Фон рисуется поверх подложки счётчика «Ноты»: в его
                    // альфа-канале прорезано окно. Premultiplied-блендинг
                    // оставляет подложку там, где альфа фона = 0, а на
                    // непрозрачном корпусе полностью заменяет её (как и
                    // прежний `blend: None` на пустом кадре).
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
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

        log::info!(
            "Renderer::new({}) background shader & pipeline created",
            kind.title()
        );
        let ticker_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ticker shader"),
            source: wgpu::ShaderSource::Wgsl(TICKER_SHADER.into()),
        });
        let ticker_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("ticker pipeline"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &ticker_shader,
                entry_point: Some("vs_dot"),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: 8,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &[wgpu::VertexAttribute {
                        offset: 0,
                        shader_location: 0,
                        format: wgpu::VertexFormat::Float32x2,
                    }],
                })],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &ticker_shader,
                entry_point: Some("fs_dot"),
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
        let sprite_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("sprite sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });
        let sprite_bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("sprite bind group layout"),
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
        let sprite_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("sprite pipeline layout"),
                bind_group_layouts: &[Some(&sprite_bind_group_layout)],
                immediate_size: 0,
            });
        let sprite_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("sprite shader"),
            source: wgpu::ShaderSource::Wgsl(SPRITE_SHADER.into()),
        });
        let sprite_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("sprite pipeline"),
            layout: Some(&sprite_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &sprite_shader,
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
                module: &sprite_shader,
                entry_point: Some("fs_sprite"),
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
        let sprite_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("sprite vertices"),
            size: (MAX_SPRITE_VERTICES * 16) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let text_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("text pipeline"),
            layout: Some(&sprite_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &sprite_shader,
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
                module: &sprite_shader,
                entry_point: Some("fs_sprite"),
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
        let text_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("text quad"),
            size: 6 * 16,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let video_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("video quad"),
            size: 6 * 16,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&text_buffer, 0, &text_quad_bytes([1.0, 1.0]));
        let font = load_ui_font();
        log::info!("Renderer::new({}) UI font loaded", kind.title());
        let italic_font = load_italic_font();
        log::info!("Renderer::new({}) italic font loaded", kind.title());
        let text_layer = create_text_layer(
            &device,
            &sprite_bind_group_layout,
            &sprite_sampler,
            size.width,
            size.height,
        );
        log::info!(
            "Renderer::new({}) text layer created, loading sprites",
            kind.title()
        );
        let mut sprites = HashMap::new();
        if kind.is_list() {
            // Фон плейлиста рисуем через sprite-пайплайн тремя вертикальными
            // срезами, чтобы растягивать только область со списком треков.
            let background_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("playlist background sprite bind group"),
                layout: &sprite_bind_group_layout,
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
            let bg_size = [texture.width(), texture.height()];
            sprites.insert(
                "pl_background".to_owned(),
                SpriteTexture {
                    _texture: texture,
                    bind_group: background_bind_group,
                    size: bg_size,
                    // Фон плейлиста непрозрачный и растягивается срезами —
                    // его видимая часть совпадает с полотном.
                    content: [0.0, 0.0, bg_size[0] as f32, bg_size[1] as f32],
                },
            );
        }
        let sprite_names: &[&str] = match kind {
            WindowKind::Main => &[
                "main_digit_0",
                "main_digit_1",
                "main_digit_2",
                "main_digit_3",
                "main_digit_4",
                "main_digit_5",
                "main_digit_6",
                "main_digit_7",
                "main_digit_8",
                "main_digit_9",
                "kbps_digit_0",
                "kbps_digit_1",
                "kbps_digit_2",
                "kbps_digit_3",
                "kbps_digit_4",
                "kbps_digit_5",
                "kbps_digit_6",
                "kbps_digit_7",
                "kbps_digit_8",
                "kbps_digit_9",
                "kHz_digit_0",
                "kHz_digit_1",
                "kHz_digit_2",
                "kHz_digit_3",
                "kHz_digit_4",
                "kHz_digit_5",
                "kHz_digit_6",
                "kHz_digit_7",
                "kHz_digit_8",
                "kHz_digit_9",
                "main_spec_cell_lit",
                "vu_dial_left_channel",
                "vu_needle_left_channel",
                "vu_mechanism_left_channel",
                "vu_dial_right_channel",
                "vu_needle_right_channel",
                "vu_mechanism_right_channel",
                "main_ind_play",
                "main_ind_pause",
                "main_time_sep_1",
                "main_time_sep_2",
                "main_mono",
                "main_stereo",
                "backlighting_on",
                "balance_lvl",
                "video_window",
                "vol_digit_0",
                "vol_digit_1",
                "vol_digit_2",
                "vol_digit_3",
                "vol_digit_4",
                "vol_digit_5",
                "vol_digit_6",
                "vol_digit_7",
                "vol_digit_8",
                "vol_digit_9",
                "vu_dial_left_channel_off",
                "vu_dial_right_channel_off",
                "vu_mechanism_left_channel_off",
                "vu_mechanism_right_channel_off",
                "VOL",
                "KBPS",
                "KHZ",
                "L",
                "R",
                "BALANCE",
            ],
            WindowKind::Playlist | WindowKind::Library => &[
                "pl_scroll_thumb",
                "pl_scroll_handle",
                "pl_time_panel",
                "backlighting_on",
            ],
            WindowKind::Kassette => &[],
            WindowKind::Vinyl => &[
                "backlighting_on",
                "vinyl_platter",
                "speed_control_light_off",
                "speed_control_light_on",
                "vinyl_strobe_knob",
                "vinyl_strobe_knob_glint",
                "vinyl_disk",
                "vinyl_disk_glint",
                "vinyl_track_title",
                "vinyl_spindle",
                "vinyl_mechanism",
                "vinyl_tonarm",
                "vinyl_under_tonarm",
                "vinyl_fixator_open",
                "vinyl_fixator_closed",
                "vinyl_volume_thumb",
            ],
            WindowKind::VinylDj => &[
                "backlighting_on",
                "vinyl_platter",
                "speed_control_light_off",
                "speed_control_light_on",
                "vinyl_strobe_knob",
                "vinyl_strobe_knob_glint",
                "vinyl_disk",
                "vinyl_disk_glint",
                "vinyl_spindle",
                "vinyl_mechanism",
                "vinyl_tonarm",
                "vinyl_tonarm_on",
                "vinyl_under_tonarm",
                "vinyl_fixator_open",
                "vinyl_fixator_closed",
                "vinyl_volume_thumb",
            ],
            WindowKind::Nota => &[
                "nota_counter_frame",
                "nota_counter_1",
                "nota_counter_2",
                "nota_counter_3",
                "nota_reel_left",
                "nota_reel_right",
                "nota_tape_left",
                "nota_tape_right",
                "nota_spool_left",
                "nota_spool_right",
                "nota_spool_axis_left",
                "nota_spool_axis_right",
                "nota_vu_dial_left",
                "nota_vu_dial_right",
                "nota_needle_left",
                "nota_needle_right",
                "nota_mechanism_left",
                "nota_mechanism_right",
                "nota_on_effect",
                "nota_on_effect_mechanism",
                "nota_on_mechanism",
                "nota_light_on",
                "nota_play_one_chanal",
                "nota_play_two_chanal",
                "nota_record_one_chanal",
                "nota_record_two_chanal",
                // Пятая ручка панели — глубина СШП. Кнопка СШП грузится вместе
                // с остальными кнопками (см. `NOTA_BUTTONS`).
                "nota_noise_reg",
                // Блик света на диске каждой ручки: один спрайт на пять
                // положений, рисуется поверх ручки и не вращается.
                "nota_reg_glare",
            ],
        };
        for name in sprite_names {
            let path = sprite_dir.join(format!("{name}.png"));
            log::info!("Renderer::new({}) loading sprite {}", kind.title(), name);
            let texture = load_sprite_texture(
                &device,
                &queue,
                &sprite_bind_group_layout,
                &sprite_sampler,
                &path,
            )?;
            sprites.insert((*name).to_owned(), texture);
            log::info!("Renderer::new({}) sprite {} loaded", kind.title(), name);
        }
        log::info!(
            "Renderer::new({}) sprite names loaded, loading button sprites",
            kind.title()
        );
        for button in button_specs(kind) {
            for name in [button.normal, button.hover, button.pressed] {
                if sprites.contains_key(name) {
                    continue;
                }
                let path = sprite_dir.join(format!("{name}.png"));
                if !path.exists() {
                    continue;
                }
                log::info!(
                    "Renderer::new({}) loading button sprite {}",
                    kind.title(),
                    name
                );
                let texture = load_sprite_texture(
                    &device,
                    &queue,
                    &sprite_bind_group_layout,
                    &sprite_sampler,
                    &path,
                )?;
                log::info!(
                    "Renderer::new({}) button sprite {} loaded",
                    kind.title(),
                    name
                );
                sprites.insert(name.to_owned(), texture);
            }
        }
        log::info!(
            "Renderer::new({}) button sprites loaded, kassette={}",
            kind.title(),
            kind == WindowKind::Kassette
        );

        // Все скины кассет загружаются заранее, чтобы смена трека (и скина)
        // не вызывала подвисание на декодировании больших PNG.
        log::info!("Renderer::new({}) discovering kassettes", kind.title());
        let kassette = if kind == WindowKind::Kassette {
            let specs = discover_kassettes(sprite_dir)?;
            for spec in &specs {
                let mut load = |name: &str, path: &Path| -> Result<()> {
                    let texture = load_sprite_texture(
                        &device,
                        &queue,
                        &sprite_bind_group_layout,
                        &sprite_sampler,
                        path,
                    )?;
                    sprites.insert(name.to_owned(), texture);
                    Ok(())
                };
                load(&spec.shell, &spec.shell_path)?;
                load(&spec.wheel_1, &spec.wheel_1_path)?;
                load(&spec.wheel_2, &spec.wheel_2_path)?;
                if let Some(title) = &spec.title {
                    load(&title.texture, &title.path)?;
                }
            }
            KassetteState::new(specs)
        } else {
            None
        };
        // У кассеты силуэт задаёт PNG оболочки, у остальных окон — фон.
        let shape_mask = if kind == WindowKind::Kassette {
            kassette
                .as_ref()
                .and_then(|state| state.current_spec())
                .and_then(kassette_shape_mask)
        } else {
            background_shape
        };

        log::info!(
            "Renderer::new({}) about to create ticker_buffer",
            kind.title()
        );
        let ticker_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ticker vertices"),
            size: (MAX_TICKER_VERTICES * 8) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        log::info!("Renderer::new({}) ticker_buffer created", kind.title());
        let ticker = if kind == WindowKind::Main {
            Some(Ticker::new("", 3))
        } else {
            None
        };
        log::info!("Renderer::new({}) ticker variable set", kind.title());

        log::info!(
            "renderer ready: adapter={:?}, format={:?}, surface={}x{}",
            gpu.adapter.get_info().name,
            format,
            config.width,
            config.height
        );

        let mut renderer = Self {
            kind,
            buttons: button_specs(kind),
            pressed_button: None,
            hovered_button: None,
            drag: None,
            scroll_grab: 0.0,
            playback: PlaybackState::Stopped,
            surface,
            device,
            queue,
            config,
            layered,
            pipeline,
            bind_group,
            size,
            design_size: kassette
                .as_ref()
                .and_then(|state| state.current_spec().map(|spec| spec.canvas))
                .unwrap_or_else(|| kind.design_size()),
            alpha_premultiplied,
            shape_mask,
            shape_mask_plain: plain_shape,
            sprite_pipeline,
            sprite_buffer,
            sprite_sampler,
            sprites,
            sprite_draws: Vec::new(),
            sprite_vertices: 0,
            sprite_underlay_draws: 0,
            stem_preparing: false,
            display: DisplayState::new(),
            video_active: false,
            video_suppressed: false,
            video_notice: None,
            video_texture: None,
            video_bind_group: None,
            video_buffer,
            video_vertices: 0,
            video_seq: 0,
            video_dims: (0, 0),
            ticker_pipeline,
            ticker_buffer,
            ticker_vertices: 0,
            ticker,
            font,
            italic_font,
            text_pipeline,
            text_buffer,
            text_vertices: 6,
            text_layout: sprite_bind_group_layout,
            text_layer,
            text_dirty: true,
            text_quad_natural: false,
            text_list_layout: None,
            playlist_rows: Vec::new(),
            playlist_scroll: 0,
            playlist_selected: Vec::new(),
            playlist_current: None,
            playlist_total_secs: 0.0,
            playlist_current_secs: 0.0,
            library_status: String::new(),
            library_scanning: false,
            library_detail: None,
            row_activation: None,
            playlist_drop: None,
            row_move: None,
            seek_dirty: false,
            kassette,
            nota: (kind == WindowKind::Nota).then(NotaState::new),
            nota_grab: None,
            vinyl: is_vinyl_kind(kind).then(VinylState::new),
            vinyl_volume_drag: false,
            vinyl_pitch_grab: None,
            shuffle: false,
            playlist_visible: false,
            kassette_mode: false,
            // Прибор стартует выключенным: сначала нужно нажать кнопку питания.
            power: PowerState::Off,
            power_t: 0.0,
            power_vu: 0.0,
            power_lcd_on: false,
            lcd_blink_t: 0.0,
        };
        renderer.refresh_design_size();
        renderer.clamp_playlist_scroll();
        renderer.rebuild_ticker();
        renderer.rebuild_sprites();
        renderer.rebuild_text();
        Ok(renderer)
    }
}
