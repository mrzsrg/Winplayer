//! Сборка вершин спрайтов, текста и шкал.

use super::*;

pub(crate) fn push_quad(out: &mut Vec<[f32; 2]>, x: f32, y: f32, design: [f32; 2]) {
    let x0 = x / design[0] * 2.0 - 1.0;
    let x1 = (x + TICKER_DOT_W) / design[0] * 2.0 - 1.0;
    let y0 = 1.0 - (y + TICKER_DOT_H) / design[1] * 2.0;
    let y1 = 1.0 - y / design[1] * 2.0;
    out.extend_from_slice(&[[x0, y0], [x1, y0], [x0, y1], [x1, y0], [x1, y1], [x0, y1]]);
}

pub(crate) fn push_sprite_quad_uv(
    out: &mut Vec<[f32; 4]>,
    rect: [f32; 4],
    uv: [f32; 4],
    design: [f32; 2],
) {
    let x0 = rect[0] / design[0] * 2.0 - 1.0;
    let x1 = (rect[0] + rect[2]) / design[0] * 2.0 - 1.0;
    let y0 = 1.0 - rect[1] / design[1] * 2.0;
    let y1 = 1.0 - (rect[1] + rect[3]) / design[1] * 2.0;
    let u0 = uv[0];
    let v0 = uv[1];
    let u1 = uv[2];
    let v1 = uv[3];
    out.extend_from_slice(&[
        [x0, y0, u0, v0],
        [x1, y0, u1, v0],
        [x0, y1, u0, v1],
        [x1, y0, u1, v0],
        [x1, y1, u1, v1],
        [x0, y1, u0, v1],
    ]);
}

/// Квад оверлея: position, uv и общая альфа анимации.
pub(crate) fn push_overlay_quad(
    out: &mut Vec<[f32; 5]>,
    rect: [f32; 4],
    uv: [f32; 4],
    design: [f32; 2],
    alpha: f32,
) {
    let x0 = rect[0] / design[0] * 2.0 - 1.0;
    let x1 = (rect[0] + rect[2]) / design[0] * 2.0 - 1.0;
    let y0 = 1.0 - rect[1] / design[1] * 2.0;
    let y1 = 1.0 - (rect[1] + rect[3]) / design[1] * 2.0;
    let u0 = uv[0];
    let v0 = uv[1];
    let u1 = uv[2];
    let v1 = uv[3];
    out.extend_from_slice(&[
        [x0, y0, u0, v0, alpha],
        [x1, y0, u1, v0, alpha],
        [x0, y1, u0, v1, alpha],
        [x1, y0, u1, v0, alpha],
        [x1, y1, u1, v1, alpha],
        [x0, y1, u0, v1, alpha],
    ]);
}

pub(crate) fn inflate_rect(rect: [f32; 4], amount: f32) -> [f32; 4] {
    [
        rect[0] - amount,
        rect[1] - amount,
        rect[2] + amount * 2.0,
        rect[3] + amount * 2.0,
    ]
}

pub(crate) fn push_sprite_quad_rotated_uv(
    out: &mut Vec<[f32; 4]>,
    rect: [f32; 4],
    uv: [f32; 4],
    design: [f32; 2],
    pivot: [f32; 2],
    angle: f32,
) {
    let (sin, cos) = angle.sin_cos();
    let corners = [
        (rect[0], rect[1], uv[0], uv[1]),
        (rect[0] + rect[2], rect[1], uv[2], uv[1]),
        (rect[0], rect[1] + rect[3], uv[0], uv[3]),
        (rect[0] + rect[2], rect[1] + rect[3], uv[2], uv[3]),
    ];
    let mut points = [[0.0f32; 4]; 4];
    for (index, (x, y, u, v)) in corners.iter().enumerate() {
        let dx = *x - pivot[0];
        let dy = *y - pivot[1];
        let rx = pivot[0] + dx * cos - dy * sin;
        let ry = pivot[1] + dx * sin + dy * cos;
        points[index] = [
            rx / design[0] * 2.0 - 1.0,
            1.0 - ry / design[1] * 2.0,
            *u,
            *v,
        ];
    }
    out.extend_from_slice(&[
        points[0], points[1], points[2], points[1], points[3], points[2],
    ]);
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn push_sprite_rotated(
    draws: &mut Vec<SpriteDraw>,
    vertices: &mut Vec<[f32; 4]>,
    sprites: &HashMap<String, SpriteTexture>,
    design: [f32; 2],
    name: String,
    rect: [f32; 4],
    pivot: [f32; 2],
    angle: f32,
) {
    if !sprites.contains_key(&name) {
        return;
    }
    let start = vertices.len() as u32;
    push_sprite_quad_rotated_uv(vertices, rect, [0.0, 0.0, 1.0, 1.0], design, pivot, angle);
    draws.push(SpriteDraw {
        name,
        start,
        count: 6,
    });
}

pub(crate) fn push_vu(
    draws: &mut Vec<SpriteDraw>,
    vertices: &mut Vec<[f32; 4]>,
    sprites: &HashMap<String, SpriteTexture>,
    design: [f32; 2],
    spec: &VuSpec,
    value: f32,
    lit: bool,
) {
    // Погашенные шкала и механизм лежат в отдельных спрайтах: пока
    // подсветка не разгорелась, прибор выглядит тёмным.
    let (dial, dial_rect) = if lit {
        (spec.dial_name, spec.dial)
    } else {
        (spec.dial_off_name, spec.dial_off)
    };
    let (mechanism, mechanism_rect) = if lit {
        (spec.mechanism_name, spec.mechanism)
    } else {
        (spec.mechanism_off_name, spec.mechanism_off)
    };
    push_sprite_alpha(draws, vertices, sprites, design, dial.to_owned(), dial_rect);
    push_sprite_alpha_rotated(
        draws,
        vertices,
        sprites,
        design,
        spec.needle_name.to_owned(),
        spec.needle,
        spec.pivot,
        // value ∈ [0..1], прибавляем VU_REST, чтобы при отсутствии
        // сигнала стрелка держалась чуть ниже «20».
        (value + VU_REST).clamp(0.0, 1.0) * VU_SWEEP_RADIANS,
    );
    push_sprite_alpha(
        draws,
        vertices,
        sprites,
        design,
        mechanism.to_owned(),
        mechanism_rect,
    );
}

pub(crate) fn push_sprite_uv(
    draws: &mut Vec<SpriteDraw>,
    vertices: &mut Vec<[f32; 4]>,
    sprites: &HashMap<String, SpriteTexture>,
    design: [f32; 2],
    name: String,
    rect: [f32; 4],
    uv: [f32; 4],
) {
    if !sprites.contains_key(&name) {
        return;
    }
    let start = vertices.len() as u32;
    push_sprite_quad_uv(vertices, rect, uv, design);
    draws.push(SpriteDraw {
        name,
        start,
        count: 6,
    });
}

pub(crate) fn push_sprite(
    draws: &mut Vec<SpriteDraw>,
    vertices: &mut Vec<[f32; 4]>,
    sprites: &HashMap<String, SpriteTexture>,
    design: [f32; 2],
    name: String,
    rect: [f32; 4],
) {
    push_sprite_uv(
        draws,
        vertices,
        sprites,
        design,
        name,
        rect,
        [0.0, 0.0, 1.0, 1.0],
    );
}

/// Рисует спрайт «по альфа-каналу»: видимая часть встаёт 1:1 со сдвигом на
/// прозрачное поле полотна (см. [`content_quad`]).
///
/// Так рисуются все спрайты главного окна: они живут в design-пикселях и
/// обязаны попадать в макет без растяжения. Прозрачные поля PNG при этом
/// свободны — «нажатая» копия кнопки обведена полем, слой из PSD может быть
/// подрезан по-разному, а на экране ничего не поедет.
pub(crate) fn push_sprite_alpha(
    draws: &mut Vec<SpriteDraw>,
    vertices: &mut Vec<[f32; 4]>,
    sprites: &HashMap<String, SpriteTexture>,
    design: [f32; 2],
    name: String,
    rect: [f32; 4],
) {
    let Some(texture) = sprites.get(&name) else {
        return;
    };
    let Some((quad, uv)) = content_quad(rect, texture.size, texture.content) else {
        return;
    };
    let start = vertices.len() as u32;
    push_sprite_quad_uv(vertices, quad, uv, design);
    draws.push(SpriteDraw {
        name,
        start,
        count: 6,
    });
}

/// То же, что [`push_sprite_alpha`], но с поворотом вокруг `pivot`:
/// стрелки VU качаются вокруг оси прибора, а не вокруг полотна PNG.
#[allow(clippy::too_many_arguments)]
pub(crate) fn push_sprite_alpha_rotated(
    draws: &mut Vec<SpriteDraw>,
    vertices: &mut Vec<[f32; 4]>,
    sprites: &HashMap<String, SpriteTexture>,
    design: [f32; 2],
    name: String,
    rect: [f32; 4],
    pivot: [f32; 2],
    angle: f32,
) {
    let Some(texture) = sprites.get(&name) else {
        return;
    };
    let Some((quad, uv)) = content_quad(rect, texture.size, texture.content) else {
        return;
    };
    let start = vertices.len() as u32;
    push_sprite_quad_rotated_uv(vertices, quad, uv, design, pivot, angle);
    draws.push(SpriteDraw {
        name,
        start,
        count: 6,
    });
}

/// Рисует спрайт вертикальными срезами: `cap` design-единиц сверху и снизу
/// берутся из текстуры 1:1, середина растягивается.
///
/// Нужно для «капсульных» элементов (бегунок скролла): при простом растяжении
/// скругления превращались бы в эллипсы и ползунок «плыл» при длинном списке.
/// Если элемент ниже двух кромок, спрайт рисуется целиком.
pub(crate) fn push_sprite_vslice(
    draws: &mut Vec<SpriteDraw>,
    vertices: &mut Vec<[f32; 4]>,
    sprites: &HashMap<String, SpriteTexture>,
    design: [f32; 2],
    name: String,
    rect: [f32; 4],
    cap: f32,
) {
    let Some(texture) = sprites.get(&name) else {
        return;
    };
    let tex_height = texture.size[1].max(1) as f32;
    let cap = cap.max(0.0).min(tex_height * 0.5);
    if cap <= 0.0 || rect[3] <= cap * 2.0 {
        push_sprite(draws, vertices, sprites, design, name, rect);
        return;
    }
    let v = cap / tex_height;
    push_sprite_uv(
        draws,
        vertices,
        sprites,
        design,
        name.clone(),
        [rect[0], rect[1], rect[2], cap],
        [0.0, 0.0, 1.0, v],
    );
    push_sprite_uv(
        draws,
        vertices,
        sprites,
        design,
        name.clone(),
        [rect[0], rect[1] + cap, rect[2], rect[3] - cap * 2.0],
        [0.0, v, 1.0, 1.0 - v],
    );
    push_sprite_uv(
        draws,
        vertices,
        sprites,
        design,
        name,
        [rect[0], rect[1] + rect[3] - cap, rect[2], cap],
        [0.0, 1.0 - v, 1.0, 1.0],
    );
}
