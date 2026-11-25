"""Сверка прямоугольников VU-спрайтов с PSD (временный инструмент).

Для каждого слоя VU печатает:

* bbox слоя в PSD (координаты канвы);
* размер PNG-спрайта и его alpha-bbox (видимую часть);
* правильный draw-rect: bbox слоя. Верхний левый угол ставит полотно спрайта
  на канву, а видимая часть рисуется 1:1 со сдвигом на собственное прозрачное
  поле (`content_quad` в `crates/wp-ui`), поэтому экспорт «с полями» ничего не
  растягивает и не сдвигает;
* пары «включено / выключено»: обе картинки должны попадать в одну точку,
  иначе шкала «прыгает» при включении прибора.

Запуск:

    python tools/check_vu_rects.py

Инструмент проверяет только VU (там важна не только ширина, но и «стрелки не
прыгают между включённым и погашенным состоянием»). Для остальных спрайтов
достаточно `python tools/export_main_window.py --table-only`: прямоугольник
обязан совпадать с bbox слоя, это же проверяет тест
`main_window_sprites_match_their_draw_rects` в `crates/wp-ui`.
"""

from __future__ import annotations

import sys
from pathlib import Path

from PIL import Image, ImageChops
from psd_tools import PSDImage

ROOT = Path(__file__).resolve().parents[1]
PSD_PATH = ROOT / "assets/sprites/main_window/main_window.psd"
OUT = ROOT / "assets/sprites/main_window"

# (имя PNG-спрайта, имя слоя в PSD)
VU_LAYERS = [
    ("vu_dial_left_channel", "vu_dial_left_channel_on"),
    ("vu_dial_left_channel_off", "vu_dial_left_channel_off"),
    ("vu_needle_left_channel", "vu_needle_left_channel"),
    ("vu_mechanism_left_channel", "vu_mechanism_left_channel_on"),
    ("vu_mechanism_left_channel_off", "vu_mechanism_left_channel_off"),
    ("vu_dial_right_channel", "vu_dial_right_channel_on"),
    ("vu_dial_right_channel_off", "vu_dial_right_channel_off"),
    ("vu_needle_right_channel", "vu_needle_right_channel"),
    ("vu_mechanism_right_channel", "vu_mechanism_right_channel_on"),
    ("vu_mechanism_right_channel_off", "vu_mechanism_right_channel_off"),
]

# Текущие константы из crates/wp-ui/src/lib.rs: x, y, w, h.
# Спрайты экспортируются вместе с полотном слоя, поэтому rect = bbox слоя:
# `python tools/export_main_window.py` печатает эту же таблицу при экспорте.
CURRENT = {
    "vu_dial_left_channel": [140.0, 191.0, 622.0, 485.0],
    "vu_dial_left_channel_off": [140.0, 191.0, 622.0, 485.0],
    "vu_needle_left_channel": [209.0, 367.0, 264.0, 296.0],
    "vu_mechanism_left_channel": [200.0, 530.0, 502.0, 149.0],
    "vu_mechanism_left_channel_off": [200.0, 530.0, 502.0, 149.0],
    "vu_dial_right_channel": [906.0, 190.0, 622.0, 485.0],
    "vu_dial_right_channel_off": [906.0, 190.0, 622.0, 485.0],
    "vu_needle_right_channel": [963.0, 375.0, 264.0, 296.0],
    "vu_mechanism_right_channel": [962.0, 530.0, 502.0, 149.0],
    "vu_mechanism_right_channel_off": [962.0, 530.0, 502.0, 149.0],
}


def walk(layer):
    yield layer
    if layer.is_group():
        for child in layer:
            yield from walk(child)


def alpha_bbox(image: Image.Image, threshold: int = 0) -> tuple[int, int, int, int]:
    """Границы видимых пикселей.

    `threshold` повторяет порог из `alpha_bounding_box` в crates/wp-ui:
    там пиксели со альфой ≤ 8 считаются прозрачными.
    """
    mask = image.getchannel("A").point(lambda value: 255 if value > threshold else 0)
    return mask.getbbox() or (0, 0, 0, 0)


def content_diff(sprite: Image.Image, layer: Image.Image) -> str:
    """Сравнивает видимую часть спрайта с содержимым слоя PSD."""
    sx0, sy0, sx1, sy1 = alpha_bbox(sprite)
    cropped = sprite.crop((sx0, sy0, sx1, sy1))
    if cropped.size != layer.size:
        return f"размер видимой части {cropped.size} != слоя {layer.size}"
    diff = ImageChops.difference(cropped.convert("RGBA"), layer.convert("RGBA"))
    box = diff.getbbox()
    if box is None:
        return "совпадает пиксельно"
    extreme = diff.getextrema()
    peak = max(channel[1] for channel in extreme)
    return f"отличия в {box}, макс. дельта {peak}"


def landed(rect, sprite: Image.Image, threshold: int = 8) -> tuple[float, float, float, float]:
    """Куда реально попадёт видимая часть спрайта при отрисовке в `rect`.

    Рендер ставит видимую часть 1:1 со сдвигом на прозрачное поле полотна
    (`content_quad` в `crates/wp-ui`), поэтому масштаба здесь нет: размер
    полотна PNG на результат не влияет.
    """
    sx0, sy0, sx1, sy1 = alpha_bbox(sprite, threshold)
    return (rect[0] + sx0, rect[1] + sy0, sx1 - sx0, sy1 - sy0)


def main() -> None:
    sys.stdout.reconfigure(encoding="utf-8")
    psd = PSDImage.open(PSD_PATH)
    layers = {layer.name: layer for layer in walk(psd) if not layer.is_group()}
    landed_rects: dict[str, tuple[float, float, float, float]] = {}

    for name, layer_name in VU_LAYERS:
        print(f"=== {name} ===")
        layer = layers.get(layer_name)
        if layer is None:
            print(f"  ! слоя {layer_name!r} нет в PSD")
            continue
        x0, y0, x1, y1 = layer.bbox
        content = layer.composite()
        if content is None:
            print("  ! PSD не отдаёт пиксели слоя")
            continue
        content = content.convert("RGBA")
        target = (float(x0), float(y0), float(x1 - x0), float(y1 - y0))
        print(f"  PSD        : [{target[0]}, {target[1]}, {target[2]}, {target[3]}]")

        png = OUT / f"{name}.png"
        if not png.exists():
            print("  ! PNG отсутствует")
            continue
        with Image.open(png) as sprite:
            sprite = sprite.convert("RGBA")
            sx0, sy0, sx1, sy1 = alpha_bbox(sprite)
            rx0, ry0, rx1, ry1 = alpha_bbox(sprite, 8)
            print(f"  PNG        : {sprite.size[0]}x{sprite.size[1]}")
            print(f"  видимое    : @ +{sx0},+{sy0} (alpha > 0), @ +{rx0},+{ry0} (alpha > 8)")
            print(f"  содержимое : {content_diff(sprite, content)}")

            rect = CURRENT[name]
            print(f"  код        : [{rect[0]}, {rect[1]}, {rect[2]}, {rect[3]}]")
            got = landed(rect, sprite, 8)
            print("  попадает   : [{:.1f}, {:.1f}, {:.1f}, {:.1f}]".format(*got))
            shift_x = got[0] - target[0]
            shift_y = got[1] - target[1]
            content_scale = got[2] / target[2]
            print(
                f"  сдвиг      : {shift_x:+.1f}, {shift_y:+.1f}; "
                f"масштаб видимой части {content_scale:.4f}"
            )
            if (sprite.size[0], sprite.size[1]) != (round(rect[2]), round(rect[3])):
                print(
                    "  ! полотно PNG != прямоугольника: рендер рисует 1:1, но "
                    "прямоугольник должен быть левым верхним углом слоя"
                )
            if abs(shift_x) > 1 or abs(shift_y) > 1:
                print("  ! видимая часть уезжает от bbox слоя")
            right = (round(target[0]), round(target[1]), sprite.size[0], sprite.size[1])
            print(f"  правильно  : [{right[0]}.0, {right[1]}.0, {right[2]}.0, {right[3]}.0]")
            landed_rects[name] = got
        print()

    print("=== пары «включено / выключено» (должны совпадать) ===")
    for on, off in (
        ("vu_dial_left_channel", "vu_dial_left_channel_off"),
        ("vu_dial_right_channel", "vu_dial_right_channel_off"),
        ("vu_mechanism_left_channel", "vu_mechanism_left_channel_off"),
        ("vu_mechanism_right_channel", "vu_mechanism_right_channel_off"),
    ):
        if on not in landed_rects or off not in landed_rects:
            continue
        a = landed_rects[on]
        b = landed_rects[off]
        delta = max(abs(a[i] - b[i]) for i in range(4))
        print(f"  {on}: расхождение {delta:.1f} px")


if __name__ == "__main__":
    main()
