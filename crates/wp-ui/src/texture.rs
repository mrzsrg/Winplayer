//! Загрузка спрайтов: текстуры, mip-цепочка и заливка краёв.

use super::*;

pub(crate) fn load_sprite_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    path: &Path,
) -> Result<SpriteTexture> {
    let mut image = image::open(path)
        .with_context(|| format!("open sprite {}", path.display()))?
        .to_rgba8();
    // Границы непрозрачных пикселей считаем до edge bleed: он перекрашивает
    // только RGB под прозрачностью и альфу не трогает.
    let (canvas_width, canvas_height) = image.dimensions();
    let content =
        alpha_bounding_box(&image).unwrap_or([0.0, 0.0, canvas_width as f32, canvas_height as f32]);
    bleed_edge_rgb(&mut image, EDGE_BLEED_PASSES);
    let mips = build_mip_chain(image);
    let (width, height) = mips[0].dimensions();
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("sprite texture"),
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
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("sprite bind group"),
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
    Ok(SpriteTexture {
        _texture: texture,
        bind_group,
        size: [width, height],
        content,
    })
}

/// Заполняет RGB под полностью прозрачными пикселями цветом соседей (edge bleed).
///
/// PNG, сохранённые из PSD, держат в прозрачных пикселях белый цвет
/// (255,255,255,0). При построении мип-уровней (Lanczos3) и при билинейной
/// фильтрации этот белый «втекает» в кромку спрайта, и по границе
/// диагональных срезов/скруглений появляется светлая полоса. Предзаполнение
/// цвета под прозрачностью цветом соседних пикселей убирает ореол: усреднение
/// идёт между цветами содержимого, а не между «корпусом» и белым.
///
/// Альфа не меняется — прозрачность остаётся прозрачностью.
pub(crate) fn bleed_edge_rgb(image: &mut image::RgbaImage, iterations: u32) {
    let (width, height) = image.dimensions();
    if width < 3 || height < 3 {
        return;
    }
    let mut filled: Vec<bool> = image.pixels().map(|p| p.0[3] > 0).collect();
    if filled.iter().all(|f| *f) {
        return;
    }
    let stride = width as usize;
    for pass in 0..iterations {
        // Чётные проходы идут слева-направо/сверху-вниз, нечётные — наоборот,
        // чтобы цвет распространялся равномерно во все стороны.
        let forward = pass % 2 == 0;
        let mut changed = false;
        for row in 0..height {
            let y = if forward { row } else { height - 1 - row };
            for col in 0..width {
                let x = if forward { col } else { width - 1 - col };
                let index = y as usize * stride + x as usize;
                if filled[index] {
                    continue;
                }
                let mut sum = [0u32; 3];
                let mut count = 0u32;
                for (dx, dy) in [(-1i32, 0i32), (1, 0), (0, -1), (0, 1)] {
                    let nx = x as i32 + dx;
                    let ny = y as i32 + dy;
                    if nx < 0 || ny < 0 || nx >= width as i32 || ny >= height as i32 {
                        continue;
                    }
                    let neighbour = ny as usize * stride + nx as usize;
                    if !filled[neighbour] {
                        continue;
                    }
                    let pixel = image.get_pixel(nx as u32, ny as u32).0;
                    sum[0] += pixel[0] as u32;
                    sum[1] += pixel[1] as u32;
                    sum[2] += pixel[2] as u32;
                    count += 1;
                }
                if count == 0 {
                    continue;
                }
                let pixel = image.get_pixel_mut(x, y);
                pixel.0[0] = (sum[0] / count) as u8;
                pixel.0[1] = (sum[1] / count) as u8;
                pixel.0[2] = (sum[2] / count) as u8;
                pixel.0[3] = 0;
                filled[index] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
}

pub(crate) fn build_mip_chain(mut image: image::RgbaImage) -> Vec<image::RgbaImage> {
    let mut mips = vec![image.clone()];
    loop {
        let (width, height) = image.dimensions();
        if width == 1 && height == 1 {
            break;
        }
        let next_width = (width / 2).max(1);
        let next_height = (height / 2).max(1);
        image = image::imageops::resize(
            &image,
            next_width,
            next_height,
            image::imageops::FilterType::Lanczos3,
        );
        mips.push(image.clone());
    }
    mips
}
