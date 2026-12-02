//! Шрифты и текстовые слои.

use super::*;

pub(crate) fn load_font(candidates: &[&str], label: &str) -> Option<Font> {
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".to_owned());
    for name in candidates {
        let path = Path::new(&windir).join("Fonts").join(name);
        if let Ok(bytes) = std::fs::read(&path)
            && let Ok(font) = Font::from_bytes(bytes, FontSettings::default())
        {
            log::info!("{label} font: {}", path.display());
            return Some(font);
        }
    }
    log::warn!("no {label} TTF font found");
    None
}

pub(crate) fn load_ui_font() -> Option<Font> {
    load_font(
        &[
            "bahnschrift.ttf",
            "segoeui.ttf",
            "arial.ttf",
            "tahoma.ttf",
            "verdana.ttf",
        ],
        "text",
    )
}

/// Курсивный шрифт для названия трека на этикетке кассеты.
pub(crate) fn load_italic_font() -> Option<Font> {
    load_font(
        &["segoeuii.ttf", "ariali.ttf", "calibrii.ttf", "timesi.ttf"],
        "italic",
    )
}

/// Вершины квада текстового слоя (x, y в NDC; u, v — координаты текстуры).
///
/// `fit` — размер квада в долях окна по осям X и Y. `[1.0, 1.0]` — текстура
/// натянута на всё окно пиксель в пиксель: это штатный режим, в котором
/// текстовая текстура совпадает с окном. Любые другие значения выводят
/// текстуру в натуральном масштабе (1 пиксель текстуры = 1 пиксель экрана)
/// с привязкой к левому **верхнему** углу — так надписи не «плющит» по одной
/// оси, пока пересборка текста ещё не выполнена, и они не уезжают вниз вместе
/// с нижней гранью окна.
pub(crate) fn text_quad_vertices(fit: [f32; 2]) -> [[f32; 4]; 6] {
    let right = -1.0 + 2.0 * fit[0];
    let bottom = 1.0 - 2.0 * fit[1];
    [
        [-1.0, 1.0, 0.0, 0.0],
        [right, 1.0, 1.0, 0.0],
        [-1.0, bottom, 0.0, 1.0],
        [right, 1.0, 1.0, 0.0],
        [right, bottom, 1.0, 1.0],
        [-1.0, bottom, 0.0, 1.0],
    ]
}

/// Упакованные в байты вершины квада текстового слоя для `write_buffer`.
pub(crate) fn text_quad_bytes(fit: [f32; 2]) -> Vec<u8> {
    let mut data = Vec::with_capacity(6 * 16);
    for vertex in text_quad_vertices(fit) {
        for value in vertex {
            data.extend_from_slice(&value.to_le_bytes());
        }
    }
    data
}

pub(crate) fn create_text_layer(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    width: u32,
    height: u32,
) -> TextLayer {
    let width = width.max(1);
    let height = height.max(1);
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("text overlay"),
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
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("text bind group"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    });
    TextLayer {
        _texture: texture,
        bind_group,
        width,
        height,
        pixels: vec![0; (width * height * 4) as usize],
    }
}
