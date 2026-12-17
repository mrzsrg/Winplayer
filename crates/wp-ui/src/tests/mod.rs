use super::*;

/// Папка спрайтов главного окна.
fn main_window_sprites() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/sprites/main_window")
}

/// Куда попадёт видимая часть PNG, если нарисовать спрайт в `rect`.
///
/// Повторяет ровно ту геометрию, которой пользуется рендер
/// ([`content_quad`]): видимая часть встаёт 1:1 со сдвигом на прозрачное
/// поле полотна. Размер полотна PNG на результат не влияет.
fn landed_content(rect: [f32; 4], name: &str) -> [f32; 4] {
    let path = main_window_sprites().join(format!("{name}.png"));
    let image = image::open(&path)
        .unwrap_or_else(|error| panic!("open {}: {error}", path.display()))
        .to_rgba8();
    let content = alpha_bounding_box(&image)
        .unwrap_or_else(|| panic!("{name}: спрайт без непрозрачных пикселей"));
    let (quad, _) = content_quad(rect, [image.width(), image.height()], content)
        .unwrap_or_else(|| panic!("{name}: пустая видимая часть"));
    quad
}

/// Все части обоих VU-приборов: (роль, draw-rect, имя спрайта).
fn vu_parts(vu: &VuSpec) -> [(&'static str, [f32; 4], &'static str); 5] {
    [
        ("dial", vu.dial, vu.dial_name),
        ("dial_off", vu.dial_off, vu.dial_off_name),
        ("needle", vu.needle, vu.needle_name),
        ("mechanism", vu.mechanism, vu.mechanism_name),
        ("mechanism_off", vu.mechanism_off, vu.mechanism_off_name),
    ]
}

/// Размер полотна PNG спрайта главного окна.
fn sprite_canvas(name: &str) -> (u32, u32) {
    let path = main_window_sprites().join(format!("{name}.png"));
    image::image_dimensions(&path)
        .unwrap_or_else(|error| panic!("size of {}: {error}", path.display()))
}

/// Папка спрайтов «Ноты-203».
fn nota_sprites() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/sprites/nota_203")
}

mod display;
mod layout;
mod nota;
mod sprites;
mod video;
mod vinyl;
