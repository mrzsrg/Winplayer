"""Экспорт спрайтов окна плейлиста из `playlist.psd`.

Скрипт повторяет подход `export_main_window.py`, но для `playlist.psd`:

* фон — PSD без динамических слоёв: без кнопок, заголовка-кнопки `close`,
  полосы прокрутки, панели времени и подсветки. Всё это рисуется во время
  работы поверх фона. Заголовок `PLAYLIST` (`pl_title_logo`) остаётся
  запечённым в подложку — рендерер его отдельно не грузит;
* спрайты — каждый слой копируется 1:1 вместе со своим полотном, поэтому
  `left, top` спрайта на канве окна — это bbox слоя, а `w, h` — его размер.
  Скрипт печатает готовую таблицу `draw-rect` для `crates/wp-ui/src/lib.rs`;
* кнопки — тоже слои PSD, но дополнительно создаётся `*_pressed.png`: та же
  картинка, уменьшенная до 92 % и отцентрованная в исходном полотне (как в
  `export_main_window.py`);
* `pl_scroll_thumb` — это жёлоб прокрутки, он экспортируется из слоя
  `pl_scroll`. Сам бегунок (`pl_scroll_handle`) в PSD отсутствует: это
  отдельная «капсула» из старого скина, скрипт её не трогает.

Запуск:

    python tools/export_playlist_window.py

`--table-only` печатает только таблицу draw-rect'ов и сверяет её с PNG на
диске (ничего не перезаписывает) — удобно, пока спрайты ещё дорабатываются в
PSD: если у спрайта поменялся bbox слоя, рядом появится «PNG ... спрайт
устарел», и в `lib.rs` нужно вписать напечатанный прямоугольник.

Скрипт идемпотентен: повторный запуск даёт те же байты (ICC-профиль, который
`psd-tools` генерирует случайно, не пишется).
"""

from __future__ import annotations

import argparse
import sys
from pathlib import Path

from PIL import Image
from psd_tools import PSDImage

ROOT = Path(__file__).resolve().parents[1]
DEFAULT_PSD = ROOT / "assets/sprites/playlist/playlist.psd"
DEFAULT_OUT = ROOT / "assets/sprites/playlist"
PRESSED_SCALE = 0.92

# Спрайты, которые копируются из слоя PSD как есть: (имя PNG, имя слоя).
# `pl_scroll_thumb` в коде — это жёлоб прокрутки (слой PSD `pl_scroll`).
PLAIN_SPRITES = [
    ("pl_time_panel", "pl_time_panel"),
    ("backlighting_on", "backlighting_on"),
    ("pl_scroll_thumb", "pl_scroll"),
]

# Кнопки: (имя PNG, имя слоя). Для каждой дополнительно пишется `_pressed`.
BUTTON_SPRITES = [
    ("pl_btn_tracks_add", "pl_btn_tracks_add"),
    ("pl_btn_add", "pl_btn_add"),
    ("pl_btn_save_ass", "pl_btn_save_ass"),
    ("pl_btn_clear", "pl_btn_clear"),
    ("pl_btn_close", "close"),
    ("pl_btn_mini_prev", "pl_btn_mini_prev"),
    ("pl_btn_mini_play_pause", "pl_btn_mini_play_pause"),
    ("pl_btn_mini_next", "pl_btn_mini_next"),
    ("pl_btn_mini_stop", "pl_btn_mini_stop"),
]

# Спрайты, которых нет в PSD: их рисует старый скин, скрипт их сохраняет.
PRESERVED_SPRITES = {
    "pl_scroll_handle": "бегунок прокрутки (капсула) — в PSD отсутствует",
}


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


def is_dynamic(name: str) -> bool:
    """Слой рисуется кодом, поэтому в фоне ему делать нечего."""
    sprite_layers = {layer_name for _, layer_name in PLAIN_SPRITES + BUTTON_SPRITES}
    return name in sprite_layers


def compose_background(psd: PSDImage) -> Image.Image:
    """Собирает статическую подложку, отключая динамические слои."""
    for layer in walk(psd):
        if not layer.is_group() and is_dynamic(layer.name):
            layer.visible = False
    image = psd.composite(force=True)
    if image is None:
        raise RuntimeError("PSD composite returned None")
    return image.convert("RGBA")


def layer_image(layer) -> Image.Image:
    image = layer.composite()
    if image is None:
        raise RuntimeError(f"cannot composite layer {layer.name!r}")
    return image.convert("RGBA")


def save_png(image: Image.Image, path: Path) -> None:
    """Сохраняет PNG без ICC-профиля.

    `psd-tools` собирает ICC-профиль заново на каждый композит и вкладывает в
    него случайные байты, поэтому с профилем один и тот же слой каждый раз
    даёт другой файл (и вечный diff в git). Рендерер профиль не читает —
    пиксели трактуются как sRGB, так что профиль просто не пишем.
    """
    image.info.pop("icc_profile", None)
    image.save(path)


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


def rect_of(layer) -> tuple[int, int, int, int]:
    """`left, top, w, h` — полотно слоя.

    Верхний левый угол ставит полотно спрайта на канву дизайна: видимая часть
    рисуется 1:1 со сдвигом на собственное прозрачное поле (`content_quad` в
    `crates/wp-ui`), поэтому прозрачная рамка слоя ничего не растягивает.
    """
    left, top, right, bottom = layer.bbox
    return left, top, right - left, bottom - top


def print_rect_table(psd, out: Path | None = None) -> None:
    """Печатает draw-rect'ы по bbox слоёв.

    Если передан `out`, рядом с прямоугольником печатается состояние спрайта на
    диске: после правок в PSD PNG ещё старый, и это видно сразу — «PNG 41x40»
    против прямоугольника «41x40» значит «всё сходится», иначе спрайт надо
    пересобрать (иначе он уедет от макета: полотно PNG ставится в левый верхний
    угол прямоугольника).
    """
    print("draw-rect для crates/wp-ui/src/lib.rs (спрайт рисуется 1:1):")
    for title, sprites in (
        ("панель, подсветка, скролл", PLAIN_SPRITES),
        ("кнопки", BUTTON_SPRITES),
    ):
        print(f"  # {title}")
        for png_name, layer_name in sprites:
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
    for png_name, reason in PRESERVED_SPRITES.items():
        print(f"  {png_name}: не экспортируется — {reason}")


def export_psd_sprites(psd_path: Path, out: Path) -> None:
    background = compose_background(PSDImage.open(psd_path))
    save_png(background, out / "playlist_background.png")

    # Переоткрываем PSD, чтобы видимость слоёв из фона не влияла на кропы.
    psd = PSDImage.open(psd_path)

    for png_name, layer_name in PLAIN_SPRITES:
        save_png(layer_image(find_layer(psd, layer_name)), out / f"{png_name}.png")

    for png_name, layer_name in BUTTON_SPRITES:
        image = layer_image(find_layer(psd, layer_name))
        save_png(image, out / f"{png_name}.png")
        save_png(pressed_copy(image), out / f"{png_name}_pressed.png")

    print_rect_table(psd, out)


def main() -> None:
    sys.stdout.reconfigure(encoding="utf-8")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--psd", type=Path, default=DEFAULT_PSD)
    parser.add_argument("--out", type=Path, default=DEFAULT_OUT)
    parser.add_argument(
        "--table-only",
        action="store_true",
        help=(
            "только напечатать draw-rect'ы по текущему PSD и сверить их с PNG "
            "на диске, ничего не перезаписывая"
        ),
    )
    args = parser.parse_args()

    if args.table_only:
        print_rect_table(PSDImage.open(args.psd), args.out)
        return

    args.out.mkdir(parents=True, exist_ok=True)
    export_psd_sprites(args.psd, args.out)
    print(f"exported sprites to {args.out}")


if __name__ == "__main__":
    main()
