"""Экспорт спрайтов главного окна из `main_window.psd`.

PSD главного окна плоский: в нём нет групп, а роль слоя задаётся его именем.
Скрипт собирает итоговый набор PNG в `assets/sprites/main_window`:

* фон — PSD без всех динамических слоёв: без кнопок, VU-циферблатов и стрелок,
  без цифр и индикаторов дисплея, без подсветки кнопок и шкалы баланса. Всё
  это рисуется во время работы поверх фона, поэтому в подложке его быть не
  должно (иначе кнопки и лампочки «двоятся»);
* спрайты — каждый слой копируется 1:1 вместе со своим полотном, поэтому
  `left, top` спрайта на канве окна — это bbox слоя, а `w, h` — его размер.
  Скрипт печатает готовую таблицу `draw-rect` для `crates/wp-ui/src/lib.rs`:
  если прямоугольник отрисовки не совпадает с полотном PNG, спрайт
  растягивается и «прыгает» (у VU-шкал из-за этого при включении прибора
  подсветка съезжала вправо-вниз);
* кнопки — тоже слои PSD, но дополнительно создаётся `*_pressed.png`: та же
  картинка, уменьшенная до 92 % и отцентрованная в исходном полотне. Так
  нажатие видно, хотя отдельных pressed-слоёв в PSD нет;
* цифры `main_digit_*`, `kbps_digit_*`, `kHz_digit_*`, `vol_digit_*` — из
  старых спрайтов, которые пиксельно совпадают с новым PSD (в PSD лежат
  только образцы цифр, а плееру нужны все 10);
* двоеточия времени `main_time_sep_*` — слои `разделитель_1 on` и
  `разделитель_2 on`. Они рисуются кодом и мигают раз в секунду, поэтому в
  статическую подложку не попадают.

Запуск:

    python tools/export_main_window.py

`--table-only` печатает только таблицу draw-rect'ов и сверяет её с PNG на
диске (ничего не перезаписывает) — удобно, пока спрайты ещё дорабатываются в
PSD: если у спрайта поменялся bbox слоя, рядом появится «PNG ... спрайт
устарел», и в `lib.rs` нужно вписать напечатанный прямоугольник.

Скрипт идемпотентен: повторный запуск даёт те же байты (ICC-профиль, который
`psd-tools` генерирует случайно, не пишется), а цифры копируются из HEAD как
есть, если их размер уже совпадает.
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

# Спрайты, которые копируются из слоя PSD как есть: (имя PNG, имя слоя).
# Подсвеченное состояние VU лежит в слоях с суффиксом `_on`, погашенное — в
# `_off`, а надпись `VOL.` в PSD пишется с точкой, поэтому имена не совпадают.
PLAIN_SPRITES = [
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
    ("main_ind_play", "main_ind_play"),
    ("main_ind_pause", "main_ind_pause"),
    # Двоеточия между часами, минутами и секундами. В PSD они лежат отдельными
    # слоями, потому что мигают раз в секунду; в фоне их быть не должно.
    ("main_time_sep_1", "разделитель_1 on"),
    ("main_time_sep_2", "разделитель_2 on"),
    ("main_mono", "main_mono"),
    ("main_stereo", "main_stereo"),
    ("main_spec_cell_lit", "main_spec_cell_lit"),
    ("backlighting_on", "backlighting_on"),
    ("balance_lvl", "balance_lvl"),
    ("VOL", "VOL."),
    ("KBPS", "KBPS"),
    ("KHZ", "KHZ"),
    ("L", "L"),
    ("R", "R"),
    ("BALANCE", "BALANCE"),
]

# Кнопки: (имя PNG, имя слоя). Для каждой дополнительно пишется `_pressed`.
BUTTON_SPRITES = [
    ("on_off", "on/off"),
    ("kassette_button", "kassette"),
    ("playlist_button", "playlist_btn"),
    ("random_button", "random_btn"),
    ("main_btn_close", "close"),
    ("main_btn_prev", "preview"),
    ("main_btn_play_pause", "play/pause"),
    ("main_btn_next", "next"),
    ("main_btn_stop_eject", "stop/eject"),
    ("main_btn_balance_left", "balance_L"),
    ("main_btn_balance_right", "balance_R"),
    ("main_btn_volume_down", "volume_-"),
    ("main_btn_volume_up", "volume_+"),
    ("main_btn_bass_up", "bass+"),
    ("main_btn_bass_down", "bass-"),
    ("main_btn_treble_up", "treble+"),
    ("main_btn_treble_down", "treble-"),
]

# Слои дисплея, которых нет среди спрайтов: погашенные сегменты и сетка
# спектра запекаются в фон, а рисуются кодом (точки тикера, шкала громкости).
DYNAMIC_PREFIXES = ("main_digit_", "kbps_digit_", "kHz_digit_", "vol_digit_")
DYNAMIC_LAYERS = {
    "volume_level",
    "ticker_dot_on",
    "main_ind_play",
    "main_ind_pause",
    "main_mono",
    "main_stereo",
    "main_spec_cell_lit",
}

MAIN_DIGIT_SIZE = (40, 70)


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
    if name.startswith(DYNAMIC_PREFIXES) or name in DYNAMIC_LAYERS:
        return True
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


def git_bytes(name: str) -> bytes:
    """Байты старого спрайта из HEAD (он совпадает с глифами нового PSD)."""
    return subprocess.check_output(
        ["git", "show", f"HEAD:assets/sprites/main_window/{name}.png"],
        cwd=ROOT,
    )


def export_digits(out: Path) -> None:
    """Цифры берём из HEAD: в PSD лежат только образцы, а нужны все десять.

    Если размер уже совпадает, файл перезаписывается байт-в-байт — так
    повторный экспорт не плодит diff из-за смены RGB → RGBA.
    """
    for kind, target in (
        ("main_digit", MAIN_DIGIT_SIZE),
        ("kbps_digit", None),
        ("kHz_digit", None),
        ("vol_digit", None),
    ):
        for digit in range(10):
            name = f"{kind}_{digit}"
            data = git_bytes(name)
            path = out / f"{name}.png"
            with Image.open(io.BytesIO(data)) as source:
                matches = target is None or source.size == target
            if matches:
                path.write_bytes(data)
                continue
            image = Image.open(io.BytesIO(data)).convert("RGBA")
            image.resize(target, Image.Resampling.LANCZOS).save(path)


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
        ("VU и индикаторы", PLAIN_SPRITES),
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


def export_psd_sprites(psd_path: Path, out: Path) -> None:
    background = compose_background(PSDImage.open(psd_path))
    save_png(background, out / "main_background.png")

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
    export_digits(args.out)
    print(f"exported sprites to {args.out}")


if __name__ == "__main__":
    main()
