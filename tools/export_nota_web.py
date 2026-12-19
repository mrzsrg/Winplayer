"""Готовит ассеты «Ноты-203» для веб-приложения (mobile/nota).

Источник — те же PNG и mp3, что у Windows-плеера; геометрия берётся не
«на глаз», а из констант `crates/wp-ui/src/nota.rs`, поэтому раскладка
деки в браузере совпадает с оригиналом до design-пикселя.

Что делает скрипт:
  * читает константы раскладки из Rust и падает, если чего-то не нашёл;
  * обрезает каждый PNG по альфа-каналу и уменьшает под экран телефона;
  * пишет `src/generated/nota-layout.json` (координаты в design-единицах);
  * копирует mp3-щелчки в `public/sfx`;
  * рисует иконки PWA из `nota.png` в корне (та же картинка, что у `.exe`).

Запуск:  python tools/export_nota_web.py
"""

from __future__ import annotations

import json
import re
import shutil
import sys
from pathlib import Path

import numpy as np
from PIL import Image

ROOT = Path(__file__).resolve().parent.parent
ICON_SOURCE = ROOT / "nota.png"
RUST = ROOT / "crates" / "wp-ui" / "src" / "nota.rs"
SPRITES = ROOT / "assets" / "sprites" / "nota_203"
SFX = ROOT / "assets" / "sprites" / "audio_nota_203"
APP = ROOT / "mobile" / "nota"
OUT_SPRITES = APP / "public" / "sprites"
OUT_SFX = APP / "public" / "sfx"
OUT_ICONS = APP / "public" / "icons"
OUT_LAYOUT = APP / "src" / "generated" / "nota-layout.json"

# Ширина полотна в пикселях: 393 pt * 3 = 1179 px у iPhone 15 Pro; 1400 даёт
# запас для экранов пошире и для масштабирования браузером.
TARGET_WIDTH = 1400
ALPHA_THRESHOLD = 8  # как alpha_bounding_box в Rust

# Спрайты, на которые ссылается код раскладки по фиксированным именам.
FIXED_SPRITES = [
    "nota_background",
    "nota_counter_frame",
    "nota_tape_left",
    "nota_tape_right",
    "nota_reel_left",
    "nota_reel_right",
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
]

# Полотно слоя в design-единицах: в браузере видимая часть спрайта ставится
# в `rect + alpha-bbox`, как `content_quad` в wp-ui. Без этого катушки и шкалы
# уехали бы к левому верхнему углу окна.
FIXED_RECTS = {
    "nota_counter_frame": "NOTA_COUNTER_FRAME",
    "nota_tape_left": "NOTA_TAPE_LEFT",
    "nota_tape_right": "NOTA_TAPE_RIGHT",
    "nota_reel_left": "NOTA_REEL_LEFT",
    "nota_reel_right": "NOTA_REEL_RIGHT",
    "nota_spool_left": "NOTA_SPOOL_LEFT",
    "nota_spool_right": "NOTA_SPOOL_RIGHT",
    "nota_spool_axis_left": "NOTA_SPOOL_AXIS_LEFT",
    "nota_spool_axis_right": "NOTA_SPOOL_AXIS_RIGHT",
    "nota_vu_dial_left": "NOTA_VU_LEFT",
    "nota_vu_dial_right": "NOTA_VU_RIGHT",
    "nota_needle_left": "NOTA_NEEDLE_LEFT",
    "nota_needle_right": "NOTA_NEEDLE_RIGHT",
    "nota_mechanism_left": "NOTA_MECHANISM_LEFT",
    "nota_mechanism_right": "NOTA_MECHANISM_RIGHT",
    "nota_on_effect": "NOTA_ON_EFFECT",
    "nota_on_effect_mechanism": "NOTA_ON_EFFECT_MECHANISM",
    "nota_on_mechanism": "NOTA_ON_MECHANISM",
    "nota_light_on": "NOTA_LIGHT_ON",
}

SFX_FILES = [
    "on_powered_btn.mp3",
    "off_powered_btn.mp3",
    "pressed.mp3",
    "rewind.mp3",
    "stop.mp3",
]


def fail(message: str) -> None:
    print(f"export_nota_web: {message}", file=sys.stderr)
    sys.exit(1)


def read_source() -> str:
    if not RUST.exists():
        fail(f"не найден {RUST}")
    return RUST.read_text(encoding="utf-8")


def floats(source: str, name: str, length: int) -> list[float]:
    match = re.search(rf"const {name}: \[f32; {length}\] = \[([^\]]+)\];", source)
    if not match:
        fail(f"в nota.rs нет константы {name}")
    values = [float(item) for item in match.group(1).replace("\n", " ").split(",") if item.strip()]
    if len(values) != length:
        fail(f"{name}: ожидалось {length} чисел, получено {len(values)}")
    return values


def scalar(source: str, name: str) -> float:
    match = re.search(rf"const {name}: f32 = ([-\d.]+);", source)
    if not match:
        fail(f"в nota.rs нет скаляра {name}")
    return float(match.group(1))


def parse_buttons(source: str) -> list[dict]:
    match = re.search(r"const NOTA_BUTTONS: \[ButtonSpec; \d+\] = \[(.*?)\n\];", source, re.S)
    if not match:
        fail("не найден массив NOTA_BUTTONS")
    buttons = []
    for block in re.findall(r"ButtonSpec \{(.*?)\}", match.group(1), re.S):
        rect = re.search(r"rect: \[([^\]]+)\]", block)
        normal = re.search(r'normal: "([^"]+)"', block)
        hover = re.search(r'hover: "([^"]+)"', block)
        pressed = re.search(r'pressed: "([^"]+)"', block)
        action = re.search(r"action: ButtonAction::(\w+)(?:\((?:NotaKey::)?(\w+)\))?", block)
        if not (rect and normal and hover and pressed and action):
            fail(f"не разобран ButtonSpec: {block[:80]!r}")
        name, variant = action.group(1), action.group(2)
        if name == "NotaKey":
            key = variant[0].lower() + variant[1:]
            action_id = f"key:{key}"
        else:
            action_id = name.removeprefix("Nota")
            action_id = action_id[0].lower() + action_id[1:]
        buttons.append(
            {
                "rect": [float(v) for v in rect.group(1).split(",")],
                "normal": normal.group(1),
                "hover": hover.group(1),
                "pressed": pressed.group(1),
                "action": action_id,
            }
        )
    return buttons


def parse_knobs(source: str) -> list[dict]:
    match = re.search(r"const NOTA_KNOBS: \[NotaKnobSpec; \d+\] = \[(.*?)\n\];", source, re.S)
    if not match:
        fail("не найден массив NOTA_KNOBS")
    knobs = []
    for block in re.findall(r"NotaKnobSpec \{(.*?)\}", match.group(1), re.S):
        rect = re.search(r"rect: \[([^\]]+)\]", block)
        glare = re.search(r"glare: \[([^\]]+)\]", block)
        target = re.search(r"target: NotaKnobTarget::(\w+)(?:\((\d+)\))?", block)
        sprite = re.search(r'sprite: "([^"]+)"', block)
        if not (rect and glare and target and sprite):
            fail(f"не разобран NotaKnobSpec: {block[:80]!r}")
        kind = target.group(1)
        entry = {
            "rect": [float(v) for v in rect.group(1).split(",")],
            # Блик света на диске: положение слоя блика в design-единицах.
            # Спрайт у всех ручек один (`nota_reg_glare`), рисуется поверх
            # ручки и не вращается.
            "glare": [float(v) for v in glare.group(1).split(",")],
            "sprite": sprite.group(1),
            "target": {"kind": kind[0].lower() + kind[1:]},
        }
        if target.group(2) is not None:
            entry["target"]["channel"] = int(target.group(2))
        knobs.append(entry)
    if len(knobs) != 5:
        fail(f"ожидалось 5 регуляторов, найдено {len(knobs)}")
    return knobs


def parse_counter_strips(source: str) -> list[dict]:
    match = re.search(r"const NOTA_COUNTER_STRIPS: .*?= \[(.*?)\];", source, re.S)
    if not match:
        fail("не найден NOTA_COUNTER_STRIPS")
    strips = []
    for name, rect, place in re.findall(r'\("([\w]+)", \[([^\]]+)\], (\d+)\)', match.group(1)):
        strips.append(
            {
                "sprite": name,
                "rect": [float(v) for v in rect.split(",")],
                "place": int(place),
            }
        )
    if len(strips) != 3:
        fail(f"ожидалось 3 ленты счётчика, найдено {len(strips)}")
    return strips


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
        plane = Image.fromarray(np.clip(premultiplied[..., channel] * 255.0, 0, 255).astype(np.uint8))
        out[..., channel] = np.asarray(plane.resize((width, height), Image.LANCZOS), dtype=np.float32) / 255.0
    alpha_plane = Image.fromarray(np.clip(alpha * 255.0, 0, 255).astype(np.uint8))
    alpha_out = np.asarray(alpha_plane.resize((width, height), Image.LANCZOS), dtype=np.float32) / 255.0
    rgb = np.where(alpha_out[..., None] > 1e-6, out / np.maximum(alpha_out[..., None], 1e-6), 0.0)
    rgba = np.concatenate([np.clip(rgb, 0.0, 1.0), alpha_out[..., None]], axis=2)
    return Image.fromarray(np.clip(rgba * 255.0, 0, 255).astype(np.uint8))


def export_sprites(names: list[str], design: list[float]) -> dict:
    scale = TARGET_WIDTH / design[0]
    OUT_SPRITES.mkdir(parents=True, exist_ok=True)
    geometry: dict[str, dict] = {}
    total = 0
    for name in sorted(set(names)):
        source_path = SPRITES / f"{name}.png"
        if not source_path.exists():
            fail(f"нет спрайта {source_path.name}")
        image = Image.open(source_path).convert("RGBA")
        full = image.size
        x, y, width, height = alpha_bbox(image)
        crop = image.crop((x, y, x + width, y + height))
        target = (max(1, round(width * scale)), max(1, round(height * scale)))
        crop = resize_rgba(crop, target)
        target_path = OUT_SPRITES / f"{name}.webp"
        crop.save(target_path, "WEBP", quality=92, method=6)
        total += target_path.stat().st_size
        geometry[name] = {
            "src": f"./sprites/{name}.webp",
            "x": round(x, 3),
            "y": round(y, 3),
            "w": width,
            "h": height,
            "canvas": [full[0], full[1]],
        }
    print(f"спрайты: {len(geometry)} файлов, {total / 1_048_576:.2f} МБ, scale={scale:.3f}")
    return geometry


def export_sfx() -> None:
    OUT_SFX.mkdir(parents=True, exist_ok=True)
    for name in SFX_FILES:
        source = SFX / name
        if not source.exists():
            fail(f"нет звука {source}")
        shutil.copy2(source, OUT_SFX / name)
    print(f"звуки: {len(SFX_FILES)} файлов")


def export_icons() -> None:
    OUT_ICONS.mkdir(parents=True, exist_ok=True)
    if not ICON_SOURCE.exists():
        fail(f"нет исходника иконки {ICON_SOURCE}")
    source = Image.open(ICON_SOURCE).convert("RGBA")
    x, y, width, height = alpha_bbox(source)
    crop = source.crop((x, y, x + width, y + height))
    # Вся дека на непрозрачном фоне #0d0b09: как apple-touch-icon, так и
    # manifest-иконки не должны быть прозрачными, а по краям оставляем ~6%
    # полей под скругление iOS.
    side = round(max(width, height) / 0.88)
    canvas = Image.new("RGBA", (side, side), (13, 11, 9, 255))
    canvas.alpha_composite(crop, ((side - width) // 2, (side - height) // 2))
    for size in (180, 192, 512):
        canvas.resize((size, size), Image.LANCZOS).save(OUT_ICONS / f"icon-{size}.png")
    print("иконки: 180/192/512 из nota.png")


def main() -> None:
    source = read_source()
    # Полотно PSD «Нота-203»: WindowKind::Nota.design_size() в wp-core.
    design = [2564.0, 2656.0]
    # NOTA_KNOB_SWEEP записан выражением, а не числом, — парсим отдельно.
    sweep = re.search(r"const NOTA_KNOB_SWEEP: f32 = ([^;]+);", source)
    if not sweep:
        fail("нет NOTA_KNOB_SWEEP")
    sweep_expr = sweep.group(1)
    degrees = re.search(r"([\d.]+)\s*\*\s*std::f32::consts::PI\s*/\s*180\.0", sweep_expr)
    if not degrees:
        fail(f"не разобрано выражение NOTA_KNOB_SWEEP: {sweep_expr!r}")
    knob_sweep = float(degrees.group(1)) * np.pi / 180.0

    buttons = parse_buttons(source)
    knobs = parse_knobs(source)
    strips = parse_counter_strips(source)

    names = list(FIXED_SPRITES)
    names += [sprite for strip in strips for sprite in [strip["sprite"]]]
    for button in buttons:
        names += [button["normal"], button["hover"], button["pressed"]]
    names += [knob["sprite"] for knob in knobs]
    # Блик регуляторов: один спрайт на пять положений из `knobs[].glare`.
    names += ["nota_reg_glare"]

    geometry = export_sprites(names, design)

    # Для неподвижных слоёв и лент счётчика координата в JSON — уже место на
    # полотне окна: rect слоя плюс прозрачное поле PNG. Кнопки и ручки живут
    # внутри своих зон, поэтому у них остаётся только alpha-bbox.
    for name, constant in FIXED_RECTS.items():
        rect = floats(source, constant, 4)
        geometry[name]["x"] = round(rect[0] + geometry[name]["x"], 3)
        geometry[name]["y"] = round(rect[1] + geometry[name]["y"], 3)
    for strip in strips:
        rect = strip["rect"]
        sprite = geometry[strip["sprite"]]
        sprite["x"] = round(rect[0] + sprite["x"], 3)
        sprite["y"] = round(rect[1] + sprite["y"], 3)

    export_sfx()
    export_icons()

    layout = {
        "design": design,
        "sweeps": {"knob": knob_sweep, "vu": 82.0 * np.pi / 180.0},
        "sprites": geometry,
        "buttons": buttons,
        "knobs": knobs,
        "counter": {
            "frame": floats(source, "NOTA_COUNTER_FRAME", 4),
            "strips": strips,
            "loop": scalar(source, "NOTA_COUNTER_LOOP"),
            "digitY": floats(source, "NOTA_COUNTER_DIGIT_Y", 10),
        },
        "reels": {
            "left": {"pivot": floats(source, "NOTA_REEL_LEFT_PIVOT", 2)},
            "right": {"pivot": floats(source, "NOTA_REEL_RIGHT_PIVOT", 2)},
            "speed19": scalar(source, "NOTA_REEL_SPEED_19"),
            "speed9": scalar(source, "NOTA_REEL_SPEED_9"),
            "windFactor": scalar(source, "NOTA_WIND_FACTOR"),
        },
        "spoolAxis": {
            "left": {"pivot": floats(source, "NOTA_SPOOL_AXIS_LEFT_PIVOT", 2)},
            "right": {"pivot": floats(source, "NOTA_SPOOL_AXIS_RIGHT_PIVOT", 2)},
        },
        "needles": {
            "left": {"pivot": floats(source, "NOTA_NEEDLE_LEFT_PIVOT", 2)},
            "right": {"pivot": floats(source, "NOTA_NEEDLE_RIGHT_PIVOT", 2)},
        },
        "logo": floats(source, "NOTA_LOGO_RECT", 4),
    }

    if len(layout["counter"]["digitY"]) != 10:
        fail("NOTA_COUNTER_DIGIT_Y: ожидалось 10 значений")

    OUT_LAYOUT.parent.mkdir(parents=True, exist_ok=True)
    OUT_LAYOUT.write_text(
        json.dumps(layout, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(f"раскладка: {OUT_LAYOUT.relative_to(ROOT)}")
    print(f"кнопок: {len(buttons)}, регуляторов: {len(knobs)}, лент счётчика: {len(strips)}")


if __name__ == "__main__":
    main()
