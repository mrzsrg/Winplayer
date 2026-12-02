"""Экспорт спрайтов управления полноэкранным видео из `video_control.psd`.

PSD лежит рядом с главным окном (`assets/sprites/main_window/video_control.psd`),
а готовые PNG складываются в отдельную папку `assets/sprites/video_control`:
это оверлей полноэкранного окна, а не часть главного окна.

Кроме прогресса и play/pause скрипт забирает кнопки prev/next, иконку
громкости, её шкалу/заливку/ползунок и состояния ползунка под курсором.
Текстовые слои (таймеры, название, «100 %») в PNG не экспортируются:
координаты берутся из PSD, а строки рисуются динамически.

Скрипт копирует слои 1:1 вместе с их полотном (как `export_main_window.py`),
поэтому `left, top` слоя — это координаты на канве дизайна 2539×1573, а
`w, h` — размер полотна. В `crates/wp-ui` оверлей масштабируется по окну:
X-координаты — по ширине, Y-координаты и размеры элементов — по высоте.

Запуск:

    python tools/export_video_controls.py

`--table-only` печатает таблицу draw-rect'ов и сверяет её с PNG на диске.
"""

from __future__ import annotations

import argparse
import sys
from pathlib import Path

from PIL import Image
from psd_tools import PSDImage

ROOT = Path(__file__).resolve().parents[1]
DEFAULT_PSD = ROOT / "assets/sprites/main_window/video_control.psd"
DEFAULT_OUT = ROOT / "assets/sprites/video_control"

# (имя PNG, имя слоя в PSD).
SPRITES = [
    ("video_track", "шкала"),
    ("video_fill", "шкала заполнения"),
    ("video_handle", "ползунок"),
    ("video_handle_core", "цель ползунка"),
    ("video_handle_hover", "цель ползунка при наведении курсора"),
    ("video_prev", "prev"),
    ("video_play", "play"),
    ("video_pause", "pause"),
    ("video_next", "next"),
    ("video_volume_icon", "volume"),
    ("video_volume_track", "шкала volume"),
    ("video_volume_fill", "шкала заполнения volume"),
    ("video_volume_handle", "ползунок volume"),
    ("video_volume_handle_core", "цель ползунка volume"),
    ("video_volume_handle_hover", "цель ползунка при наведении курсора volume"),
]


def walk(layer):
    yield layer
    if layer.is_group():
        for child in layer:
            yield from walk(child)


def find_layer(psd, name: str):
    for layer in walk(psd):
        if layer.name == name and not layer.is_group():
            return layer
    raise KeyError(f"layer {name!r} not found")


def layer_image(layer) -> Image.Image:
    image = layer.composite()
    if image is None:
        raise RuntimeError(f"cannot composite layer {layer.name!r}")
    return image.convert("RGBA")


def save_png(image: Image.Image, path: Path) -> None:
    """Сохраняет PNG без ICC-профиля (psd-tools пишет его случайными байтами)."""
    image.info.pop("icc_profile", None)
    image.save(path)


def rect_of(layer) -> tuple[int, int, int, int]:
    left, top, right, bottom = layer.bbox
    return left, top, right - left, bottom - top


def print_rect_table(psd, out: Path | None = None) -> None:
    print("draw-rect для crates/wp-ui/src/lib.rs (дизайн 2539×1573):")
    for png_name, layer_name in SPRITES:
        left, top, width, height = rect_of(find_layer(psd, layer_name))
        note = ""
        if out is not None:
            png = out / f"{png_name}.png"
            if not png.exists():
                note = "  ! PNG отсутствует"
            else:
                with Image.open(png) as sprite:
                    if sprite.size != (width, height):
                        note = (
                            f"  ! PNG {sprite.size[0]}x{sprite.size[1]} — "
                            "спрайт устарел, пересоберите"
                        )
        print(
            f"  {png_name}: [{left}.0, {top}.0, {width}.0, {height}.0]"
            f"  # слой {layer_name}{note}"
        )


def export_psd_sprites(psd_path: Path, out: Path) -> None:
    psd = PSDImage.open(psd_path)
    out.mkdir(parents=True, exist_ok=True)
    for png_name, layer_name in SPRITES:
        save_png(layer_image(find_layer(psd, layer_name)), out / f"{png_name}.png")
    print_rect_table(psd, out)


def main() -> None:
    sys.stdout.reconfigure(encoding="utf-8")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--psd", type=Path, default=DEFAULT_PSD)
    parser.add_argument("--out", type=Path, default=DEFAULT_OUT)
    parser.add_argument(
        "--table-only",
        action="store_true",
        help="только напечатать draw-rect'ы, ничего не перезаписывая",
    )
    args = parser.parse_args()

    if args.table_only:
        print_rect_table(PSDImage.open(args.psd), args.out)
        return

    export_psd_sprites(args.psd, args.out)
    print(f"exported sprites to {args.out}")


if __name__ == "__main__":
    main()
