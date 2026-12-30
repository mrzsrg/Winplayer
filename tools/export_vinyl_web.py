"""Готовит ассеты «винила» для веб-приложения (mobile/nota).

Источник — те же PNG из PSD `vinyl_record_player.psd`, что у Windows-плеера;
геометрия берётся из констант `crates/wp-ui/src/vinyl.rs`, поэтому раскладка
проигрывателя в браузере совпадает с оригиналом до design-пикселя.

Что делает скрипт:
  * читает константы раскладки из Rust и падает, если чего-то не нашёл;
  * обрезает каждый PNG по альфа-каналу и уменьшает под экран телефона;
  * пишет `src/generated/vinyl-layout.json` (координаты в design-единицах).

Запуск:  python tools/export_vinyl_web.py
"""

from __future__ import annotations

import json
import re
import sys
from pathlib import Path

import numpy as np
from PIL import Image

ROOT = Path(__file__).resolve().parent.parent
RUST = ROOT / "crates" / "wp-ui" / "src" / "vinyl.rs"
SPRITES = ROOT / "assets" / "sprites" / "vinyl_record_player"
DJ_SPRITES = ROOT / "assets" / "sprites" / "vinyl_dj_player"
APP = ROOT / "mobile" / "nota"
OUT_SPRITES = APP / "public" / "sprites"
OUT_LAYOUT = APP / "src" / "generated" / "vinyl-layout.json"
OUT_DJ_LAYOUT = APP / "src" / "generated" / "vinyl-dj-layout.json"

# Ширина полотна в пикселях: как у «Ноты» — 393 pt * 3 = 1179 px у iPhone 15
# Pro; 1400 даёт запас для экранов пошире.
TARGET_WIDTH = 1400
ALPHA_THRESHOLD = 8  # как alpha_bounding_box в Rust

# Полотно PSD «винил» (WindowKind::Vinyl.design_size() в wp-core).
DESIGN = [2338.0, 1940.0]

# Спрайты, которые ставятся на полотно окна по своему rect из vinyl.rs:
# в JSON координата — уже место на полотне (rect слоя плюс alpha-bbox),
# как FIXED_RECTS у «Ноты». Кнопки и бегунок живут внутри своих зон и
# остаются с bbox-смещением.
PLACED_SPRITES = {
    "vinyl_background": [0.0, 0.0, 2338.0, 1940.0],
    "vinyl_platter": "VINYL_PLATTER",
    "vinyl_disk": "VINYL_DISK",
    "vinyl_disk_glint": "VINYL_DISK_GLINT",
    "vinyl_track_title": "VINYL_TRACK_TITLE",
    "vinyl_spindle": "VINYL_SPINDLE",
    "vinyl_mechanism": "VINYL_MECHANISM",
    "vinyl_tonarm": "VINYL_TONARM",
    "vinyl_under_tonarm": "VINYL_UNDER_TONARM",
    "vinyl_fixator_open": "VINYL_FIXATOR_OPEN",
    "vinyl_fixator_closed": "VINYL_FIXATOR_CLOSED",
    "vinyl_strobe_knob": "VINYL_STROBE_KNOB",
    "vinyl_strobe_knob_glint": "VINYL_STROBE_KNOB_GLINT",
    "speed_control_light_off": "VINYL_SPEED_CONTROL",
    "speed_control_light_on": "VINYL_SPEED_CONTROL",
}

# Кнопки панели: rect, слои и действие (как VINYL_BUTTONS в vinyl.rs).
# Действия названы так же, у «Ноты»: питание, предыдущий, play/pause,
# следующий и stop.
BUTTONS = [
    ("vinyl_btn_power", "vinyl_btn_power_pressed", "power", "Сеть"),
    ("vinyl_btn_prew", "vinyl_btn_prew_pressed", "prev", "Предыдущий трек"),
    (
        "vinyl_btn_play_pause",
        "vinyl_btn_play_pause_pressed",
        "play",
        "Воспроизведение/пауза",
    ),
    ("vinyl_btn_next", "vinyl_btn_next_pressed", "next", "Следующий трек"),
    ("vinyl_btn_stop", "vinyl_btn_stop_pressed", "stop", "Стоп"),
]

# Остальные спрайты вне полотна: подсветка кнопок (центр в rect кнопки) и
# бегунок громкости (едет по шкале VOLUME).
LOOSE_SPRITES = ["backlighting_on", "vinyl_volume_thumb"]

# DJ-вертушка: панель, кнопки и ручки совпадают с основным «винилом», а
# диск, блик и готовый тонарм `tonarm_on` — свои. Этикетка у DJ без площадки
# названия (`vinyl_track_title`), поэтому этого спрайта и текста в её
# раскладке нет. Общие слои берут те же webp, что у основного плеера;
# отличительные спрайты экспортируются под отдельными именами, чтобы не
# перезаписывать основные файлы.
DJ_EXPORTS = {
    "vinyl_disk": ("dj_disk", DJ_SPRITES),
    "vinyl_disk_glint": ("dj_disk_glint", DJ_SPRITES),
    "vinyl_tonarm_on": ("vinyl_tonarm_on", SPRITES),
}

PLACED_SPRITES_DJ = {
    **{name: rect for name, rect in PLACED_SPRITES.items() if name != "vinyl_track_title"},
    "vinyl_disk": "DJ_DISK",
    "vinyl_disk_glint": "DJ_DISK_GLINT",
    "vinyl_tonarm_on": "DJ_TONARM_ON",
}


def fail(message: str) -> None:
    print(f"export_vinyl_web: {message}", file=sys.stderr)
    sys.exit(1)


def read_source() -> str:
    if not RUST.exists():
        fail(f"не найден {RUST}")
    return RUST.read_text(encoding="utf-8")


def floats(source: str, name: str, length: int) -> list[float]:
    match = re.search(
        rf"const {name}: \[f32; {length}\] = \[([^\]]+)\];", source
    )
    if not match:
        fail(f"в vinyl.rs нет константы {name}")
    values = [
        float(item)
        for item in match.group(1).replace("\n", " ").split(",")
        if item.strip()
    ]
    if len(values) != length:
        fail(f"{name}: ожидалось {length} чисел, получено {len(values)}")
    return values


def scalar(source: str, name: str) -> float:
    match = re.search(rf"const {name}: f32 = ([-\d.]+)", source)
    if not match:
        fail(f"в vinyl.rs нет скаляра {name}")
    return float(match.group(1))


def parse_button_rects(source: str) -> dict[str, list[float]]:
    """rect кнопок из массива VINYL_BUTTONS: имя спрайта → [x, y, w, h]."""
    match = re.search(
        r"const VINYL_BUTTONS: \[ButtonSpec; \d+\] = \[(.*?)\n\];", source, re.S
    )
    if not match:
        fail("не найден массив VINYL_BUTTONS")
    rects: dict[str, list[float]] = {}
    for block in re.findall(r"ButtonSpec \{(.*?)\}", match.group(1), re.S):
        rect = re.search(r"rect: \[([^\]]+)\]", block)
        normal = re.search(r'normal: "([^"]+)"', block)
        if not (rect and normal):
            fail(f"не разобран ButtonSpec: {block[:80]!r}")
        rects[normal.group(1)] = [float(v) for v in rect.group(1).split(",")]
    return rects


def alpha_bbox(image: Image.Image) -> tuple[int, int, int, int]:
    alpha = np.asarray(image.getchannel("A"))
    ys, xs = np.nonzero(alpha > ALPHA_THRESHOLD)
    if len(xs) == 0:
        fail("спрайт целиком прозрачный")
    x0, x1 = int(xs.min()), int(xs.max()) + 1
    y0, y1 = int(ys.min()), int(ys.max()) + 1
    return x0, y0, x1 - x0, y1 - y0


def resize_rgba(image: Image.Image, size: tuple[int, int]) -> Image.Image:
    """Уменьшает RGBA в premultiplied-пространстве: без белой каймы по краю."""
    width, height = size
    arr = np.asarray(image, dtype=np.float32) / 255.0
    alpha = arr[..., 3]
    premultiplied = arr[..., :3] * alpha[..., None]
    out = np.zeros((height, width, 3), dtype=np.float32)
    for channel in range(3):
        plane = Image.fromarray(
            np.clip(premultiplied[..., channel] * 255.0, 0, 255).astype(np.uint8)
        )
        out[..., channel] = (
            np.asarray(plane.resize((width, height), Image.LANCZOS), dtype=np.float32)
            / 255.0
        )
    alpha_plane = Image.fromarray(np.clip(alpha * 255.0, 0, 255).astype(np.uint8))
    alpha_out = (
        np.asarray(alpha_plane.resize((width, height), Image.LANCZOS), dtype=np.float32)
        / 255.0
    )
    rgb = np.where(
        alpha_out[..., None] > 1e-6, out / np.maximum(alpha_out[..., None], 1e-6), 0.0
    )
    rgba = np.concatenate([np.clip(rgb, 0.0, 1.0), alpha_out[..., None]], axis=2)
    return Image.fromarray(np.clip(rgba * 255.0, 0, 255).astype(np.uint8))


def export_sprites(
    names: list[str],
    force: bool = False,
    source_dir: Path = SPRITES,
    renames: dict[str, tuple[str, Path]] | None = None,
) -> dict:
    scale = TARGET_WIDTH / DESIGN[0]
    OUT_SPRITES.mkdir(parents=True, exist_ok=True)
    geometry: dict[str, dict] = {}
    total = 0
    for name in sorted(set(names)):
        out_name = name
        sprite_dir = source_dir
        if renames and name in renames:
            out_name, sprite_dir = renames[name]
        source_path = sprite_dir / f"{name}.png"
        if not source_path.exists():
            fail(f"нет спрайта {source_path}")
        image = Image.open(source_path).convert("RGBA")
        full = image.size
        x, y, width, height = alpha_bbox(image)
        target_path = OUT_SPRITES / f"{out_name}.webp"
        if force or not target_path.exists():
            crop = image.crop((x, y, x + width, y + height))
            target = (max(1, round(width * scale)), max(1, round(height * scale)))
            crop = resize_rgba(crop, target)
            crop.save(target_path, "WEBP", quality=92, method=6)
        total += target_path.stat().st_size
        geometry[name] = {
            "src": f"./sprites/{out_name}.webp",
            "x": round(float(x), 3),
            "y": round(float(y), 3),
            "w": width,
            "h": height,
            "canvas": [full[0], full[1]],
        }
    print(
        f"спрайты: {len(geometry)} файлов, {total / 1_048_576:.2f} МБ, "
        f"scale={scale:.3f}, force={force}"
    )
    return geometry


def place_sprites(
    geometry: dict, source: str, placed: dict
) -> None:
    """Для слоёв полотна координата — уже место на полотне окна: rect слоя
    плюс прозрачное поле PNG."""
    for name, rect in placed.items():
        if isinstance(rect, str):
            rect = floats(source, rect, 4)
        entry = geometry[name]
        entry["x"] = round(rect[0] + entry["x"], 3)
        entry["y"] = round(rect[1] + entry["y"], 3)


def title_rect(track_title: list[float], disk_pivot: list[float]) -> list[float]:
    """Площадка названия: сегмент этикетки, текст центрируем по оси пластинки
    (формула `vinyl_title_rect_for` в vinyl.rs)."""
    width = track_title[2] * 0.74
    return [
        disk_pivot[0] - width * 0.5,
        track_title[1] + track_title[3] * 0.15,
        width,
        track_title[3] * 0.50,
    ]


def main() -> None:
    force = "--force" in sys.argv[1:]
    source = read_source()

    # Прямоугольники кнопок и бегунка — из Rust, чтобы раскладка не разъехалась.
    button_rects = parse_button_rects(source)
    volume_thumb_rect = floats(source, "VINYL_VOLUME_THUMB", 4)
    disk = floats(source, "VINYL_DISK", 4)
    disk_pivot = floats(source, "VINYL_DISK_PIVOT", 2)
    tonarm_pivot = floats(source, "VINYL_TONEARM_PIVOT", 2)
    strobe = floats(source, "VINYL_STROBE_KNOB", 4)
    track_title = floats(source, "VINYL_TRACK_TITLE", 4)
    platter = floats(source, "VINYL_PLATTER", 4)
    tonearm_on_angle = scalar(source, "VINYL_TONEARM_ON_ANGLE")
    vol_top = scalar(source, "VINYL_VOL_TOP")
    vol_bottom = scalar(source, "VINYL_VOL_BOTTOM")
    volume_zone = floats(source, "VINYL_VOL_ZONE", 4)
    scratch_inner = scalar(source, "VINYL_SCRATCH_R_INNER")
    scratch_outer = scalar(source, "VINYL_SCRATCH_R_OUTER")

    names = list(PLACED_SPRITES) + LOOSE_SPRITES
    for normal, pressed, _, _ in BUTTONS:
        names += [normal, pressed]

    geometry = export_sprites(names, force=force)
    unplaced_geometry = {name: dict(entry) for name, entry in geometry.items()}
    place_sprites(geometry, source, PLACED_SPRITES)

    buttons = [
        {
            "rect": button_rects[normal],
            "normal": normal,
            "pressed": pressed,
            "action": action,
            "label": label,
        }
        for normal, pressed, action, label in BUTTONS
    ]
    common = {
        "design": DESIGN,
        "buttons": buttons,
        "backlightSize": 30.0,
        "tonearmOnAngle": tonearm_on_angle,
        "volumeTrack": {"top": vol_top, "bottom": vol_bottom},
    }

    layout = {
        **common,
        "sprites": geometry,
        "pivots": {
            "disk": disk_pivot,
            "tonarm": tonarm_pivot,
            "strobe": [
                strobe[0] + strobe[2] * 0.5,
                strobe[1] + strobe[3] * 0.5,
            ],
        },
        "rects": {
            "platter": platter,
            "disk": disk,
            "diskGlint": floats(source, "VINYL_DISK_GLINT", 4),
            "trackTitle": track_title,
            "titleText": [round(v, 3) for v in title_rect(track_title, disk_pivot)],
            "strobeKnob": strobe,
            "strobeGlint": floats(source, "VINYL_STROBE_KNOB_GLINT", 4),
            "speedControl": floats(source, "VINYL_SPEED_CONTROL", 4),
            "spindle": floats(source, "VINYL_SPINDLE", 4),
            "mechanism": floats(source, "VINYL_MECHANISM", 4),
            "tonarm": floats(source, "VINYL_TONARM", 4),
            "underTonarm": floats(source, "VINYL_UNDER_TONARM", 4),
            "fixatorOpen": floats(source, "VINYL_FIXATOR_OPEN", 4),
            "fixatorClosed": floats(source, "VINYL_FIXATOR_CLOSED", 4),
            "volumeThumb": volume_thumb_rect,
            "volumeZone": volume_zone,
        },
        "scratch": {"inner": scratch_inner, "outer": scratch_outer},
    }
    write_layout(OUT_LAYOUT, layout)

    # ── DJ-вертушка ────────────────────────────────────────────────────────
    # Отличительные спрайты экспортируем из vinyl_dj_player под своими
    # именами; остальные слои в DJ-раскладке ссылаются на те же webp, что у
    # основного винила. Площадку названия `vinyl_track_title` в DJ-раскладку
    # не берём: у DJ-этикетки нет надписи.
    dj_geometry = {
        name: dict(entry)
        for name, entry in unplaced_geometry.items()
        if name != "vinyl_track_title"
    }
    dj_renames = {name: target for name, target in DJ_EXPORTS.items()}
    dj_new = export_sprites(
        list(DJ_EXPORTS), force=force, renames=dj_renames
    )
    dj_geometry.update(dj_new)
    place_sprites(dj_geometry, source, PLACED_SPRITES_DJ)

    dj_disk = floats(source, "DJ_DISK", 4)
    dj_disk_glint = floats(source, "DJ_DISK_GLINT", 4)
    dj_disk_pivot = floats(source, "DJ_DISK_PIVOT", 2)
    dj_tonarm_on = floats(source, "DJ_TONARM_ON", 4)
    dj_layout = {
        **common,
        "sprites": dj_geometry,
        "pivots": {
            "disk": dj_disk_pivot,
            "tonarm": tonarm_pivot,
            "strobe": [
                strobe[0] + strobe[2] * 0.5,
                strobe[1] + strobe[3] * 0.5,
            ],
        },
        "rects": {
            **{
                name: rect
                for name, rect in layout["rects"].items()
                if name not in ("trackTitle", "titleText")
            },
            "disk": dj_disk,
            "diskGlint": dj_disk_glint,
            "tonarmOn": dj_tonarm_on,
        },
        "scratch": {
            "inner": scalar(source, "DJ_SCRATCH_R_INNER"),
            "outer": scalar(source, "DJ_SCRATCH_R_OUTER"),
        },
    }
    write_layout(OUT_DJ_LAYOUT, dj_layout)
    print(f"кнопок: {len(BUTTONS)}")


def write_layout(path: Path, layout: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        json.dumps(layout, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(f"раскладка: {path.relative_to(ROOT)}")


if __name__ == "__main__":
    main()