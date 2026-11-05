"""Экспорт спрайтов главного окна из `main_window.psd`.

Скрипт собирает итоговый набор PNG в `assets/sprites/main_window`:

* фон — статическая подложка без динамических слоёв (кнопки, VU-стрелки,
  цифры дисплея и т.п. рисуются отдельно во время работы);
* VU — циферблат, стрелка и механизм для левого и правого каналов;
* кнопки — склеенные из «шапки» (крутилки) и иконки под ней;
* маленькие крутилки — volume/balance/bass/treble, кассета и закрытие;
* дисплей — индикаторы play/pause/mono/stereo, ячейка спектра, точка тикера;
* цифры — из старых спрайтов, которые пиксельно совпадают с новым PSD
  (в новом PSD есть только несколько образцов цифр, а плееру нужны все 10).

Для каждой кнопки дополнительно создаётся `*_pressed.png`: та же картинка,
уменьшенная до 92 % и отцентрованная в исходном прямоугольнике. Так нажатие
видно, хотя в PSD нет отдельных pressed-слоёв.

Запуск:

    python tools/export_main_window.py

Скрипт идемпотентен: повторный запуск перезаписывает PNG.
"""

from __future__ import annotations

import argparse
import io
import subprocess
from pathlib import Path

from PIL import Image
from psd_tools import PSDImage

ROOT = Path(__file__).resolve().parents[1]
DEFAULT_PSD = ROOT / "assets/sprites/main_window/main_window.psd"
DEFAULT_OUT = ROOT / "assets/sprites/main_window"
PRESSED_SCALE = 0.92

# Кнопки управления: (слой-крутилка, слой-иконка, имя PNG).
CONTROL_BUTTONS = [
    ("preview", "prev", "main_btn_prev"),
    ("play/pause", "play", "main_btn_play_pause"),
    ("next", "next", "main_btn_next"),
    ("stop/eject", "stop", "main_btn_stop_eject"),
]

# Маленькие крутилки и служебные кнопки: (имя слоя, имя PNG).
SIMPLE_BUTTONS = [
    ("volume_-", "main_btn_volume_down"),
    ("volume_+", "main_btn_volume_up"),
    ("balance_L", "main_btn_balance_left"),
    ("balance_R", "main_btn_balance_right"),
    ("bass+", "main_btn_bass_up"),
    ("bass-", "main_btn_bass_down"),
    ("treble+", "main_btn_treble_up"),
    ("treble-", "main_btn_treble_down"),
    ("kassette", "kassette_button"),
    ("close", "main_btn_close"),
]

# Спрайты, которые просто копируются из слоя PSD.
PLAIN_SPRITES = [
    "vu_dial_left_channel",
    "vu_needle_left_channel",
    "vu_mechanism_left_channel",
    "vu_dial_right_channel",
    "vu_needle_right_channel",
    "vu_mechanism_right_channel",
    "main_ind_play",
    "main_ind_pause",
    "main_mono",
    "main_stereo",
    "main_spec_cell_lit",
]

DIGIT_KINDS = ["main_digit", "kbps_digit", "kHz_digit"]
MAIN_DIGIT_SIZE = (40, 70)


def walk(layer):
    yield layer
    if layer.is_group():
        for child in layer:
            yield from walk(child)


def find_layer(psd, name: str, parent: str | None = None):
    for layer in walk(psd):
        if layer.name != name:
            continue
        if parent is not None and (layer.parent is None or layer.parent.name != parent):
            continue
        return layer
    raise KeyError(f"layer {name!r} (parent={parent!r}) not found")


def compose_background(psd: PSDImage) -> Image.Image:
    """Собирает статическую подложку, отключая динамические слои."""
    for layer in walk(psd):
        parent = layer.parent.name if layer.parent is not None else None
        grandparent = (
            layer.parent.parent.name
            if layer.parent is not None and layer.parent.parent is not None
            else None
        )
        if layer.is_group() and layer.name == "icons":
            layer.visible = False
        elif parent in {"VU", "display"} and not layer.is_group():
            # Пиксельные подложки остаются, smart objects рисуются кодом.
            layer.visible = layer.kind == "pixel"
        elif parent == "buttons" or grandparent == "buttons":
            # В группе кнопок оставляем только вырезанные отверстия.
            layer.visible = layer.name.startswith("hole_")
        elif layer.name == "main_window":
            layer.visible = True
        # Слой text и его содержимое остаются видимыми.
    image = psd.composite(force=True)
    if image is None:
        raise RuntimeError("PSD composite returned None")
    return image.convert("RGBA")


def layer_image(layer) -> Image.Image:
    image = layer.composite()
    if image is None:
        raise RuntimeError(f"cannot composite layer {layer.name!r}")
    return image.convert("RGBA")


def union_rect(*rects):
    left = min(rect[0] for rect in rects)
    top = min(rect[1] for rect in rects)
    right = max(rect[2] for rect in rects)
    bottom = max(rect[3] for rect in rects)
    return left, top, right, bottom


def compose_control_button(psd, knob_name: str, icon_name: str) -> tuple[Image.Image, tuple]:
    knob = find_layer(psd, knob_name, "control")
    icon = find_layer(psd, icon_name, "icons")
    rect = union_rect(knob.bbox, icon.bbox)
    canvas = Image.new("RGBA", (rect[2] - rect[0], rect[3] - rect[1]), (0, 0, 0, 0))
    for layer in (knob, icon):
        image = layer_image(layer)
        canvas.alpha_composite(image, (layer.bbox[0] - rect[0], layer.bbox[1] - rect[1]))
    return canvas, rect


def pressed_copy(image: Image.Image) -> Image.Image:
    """Уменьшает содержимое до 92 % и центрирует в исходном холсте."""
    width, height = image.size
    scaled_width = max(1, round(width * PRESSED_SCALE))
    scaled_height = max(1, round(height * PRESSED_SCALE))
    # RGBa — premultiplied alpha: при уменьшении не появляется тёмная кайма.
    scaled = image.convert("RGBa").resize(
        (scaled_width, scaled_height), Image.Resampling.LANCZOS
    ).convert("RGBA")
    canvas = Image.new("RGBA", image.size, (0, 0, 0, 0))
    canvas.alpha_composite(
        scaled,
        ((width - scaled_width) // 2, (height - scaled_height) // 2),
    )
    return canvas


def git_sprite(name: str) -> Image.Image:
    """Достаёт старый спрайт из HEAD (он совпадает с глифами нового PSD)."""
    data = subprocess.check_output(
        ["git", "show", f"HEAD:assets/sprites/main_window/{name}.png"],
        cwd=ROOT,
    )
    return Image.open(io.BytesIO(data)).convert("RGBA")


def export_digits(out: Path) -> None:
    for kind in DIGIT_KINDS:
        for digit in range(10):
            name = f"{kind}_{digit}"
            image = git_sprite(name)
            if kind == "main_digit":
                image = image.resize(MAIN_DIGIT_SIZE, Image.Resampling.LANCZOS)
            image.save(out / f"{name}.png")


def export_psd_sprites(psd_path: Path, out: Path) -> None:
    background = compose_background(PSDImage.open(psd_path))
    background.save(out / "main_background.png")

    # Переоткрываем PSD, чтобы видимость слоёв из фона не влияла на кропы.
    psd = PSDImage.open(psd_path)

    for name in PLAIN_SPRITES:
        layer = find_layer(psd, name)
        layer_image(layer).save(out / f"{name}.png")

    for knob_name, icon_name, png_name in CONTROL_BUTTONS:
        image, _rect = compose_control_button(psd, knob_name, icon_name)
        image.save(out / f"{png_name}.png")
        pressed_copy(image).save(out / f"{png_name}_pressed.png")

    for layer_name, png_name in SIMPLE_BUTTONS:
        layer = find_layer(psd, layer_name)
        image = layer_image(layer)
        image.save(out / f"{png_name}.png")
        pressed_copy(image).save(out / f"{png_name}_pressed.png")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--psd", type=Path, default=DEFAULT_PSD)
    parser.add_argument("--out", type=Path, default=DEFAULT_OUT)
    args = parser.parse_args()

    args.out.mkdir(parents=True, exist_ok=True)
    export_psd_sprites(args.psd, args.out)
    export_digits(args.out)
    print(f"exported sprites to {args.out}")


if __name__ == "__main__":
    main()
