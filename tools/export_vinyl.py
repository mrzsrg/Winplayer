"""Экспорт спрайтов окна «виниловый проигрыватель» из `vinyl_record_player.psd`.

PSD вертикальный: полотно 2498×1940, фон — слой `vinyl_background` (панель с
гнёздами кнопок, платтером, шкалой громкости и подписями). Всё остальное
рисуется кодом поверх фона, поэтому в подложку попадают только статичные
детали корпуса, запечённые в `vinyl_background`, а динамические слои
(пластинка, тонарм, фиксатор, бегунок громкости, кнопки, лампочки)
копируются отдельными PNG.

Список слоёв (имя PNG ← имя слоя):

* `vinyl_background` ← `vinyl_background` — фон 1:1 с полотна;
* `vinyl_platter` ← `platter` — опорный диск (виден и без пластинки);
* `speed_control_light_off` / `speed_control_light_on` ←
  `speed_control_light_off` / `speed_control_light_on` — свечение регулятора
  скорости (OFF/33/45): погашенное на обесточенном приборе и подсвеченное
  синим на включённом. Рисуется ПОД пластинкой, как в PSD;
* `vinyl_strobe_knob` ← `stroboscop_control` — ручка регулятора строуба с
  напечатанной шкалой OFF/ON; в коде поворачивается вокруг центра;
* `vinyl_strobe_knob_glint` ← `блик_stroboscop_control` — блик на ручке.
  Рисуется ПОВЕРХ неё и НЕ поворачивается: отражение света остаётся на
  месте, пока ручка крутится;
* `vinyl_disk` ← `disk` — пластинка, вращается вокруг шпинделя;
* `vinyl_disk_glint` ← `блик_disk` — блик на пластинке. Рисуется ПОВЕРХ
  пластинки и НЕ поворачивается: отражение света остаётся на месте, пока
  пластинка крутится;
* `vinyl_track_title` ← `track_title` — площадка названия трека;
* `vinyl_spindle` ← `ось_пластинки` — шпиндель;
* `vinyl_mechanism` ← `механизм` — база тонарма;
* `vinyl_tonarm` ← `tonarm_off` — тонарм в штатном положении; в коде он
  поворачивается вокруг оси `(2079.25, 507.5)` на 25,35° (положение
  `tonarm_on`);
* `vinyl_tonarm_on` ← `tonarm_on` — положение на пластинке (для отладки
  макета; в рендере не используется: поза считается поворотом);
* `vinyl_under_tonarm` ← `under_tonarm` — пластина тонарма с шайбой;
* `vinyl_fixator_open` / `vinyl_fixator_closed` ← `fixator_open` /
  `fixator_closed` — защёлка тонарма (в PSD закрыта как `fixator_closed`);
* `vinyl_volume_thumb` ← `volume_thumb` — бегунок шкалы VOLUME;
* `backlighting_on` ← `backlighting_on` — лампочка подсветки кнопок (в PSD
  два одинаковых слоя: у кнопки питания и у play/pause; PNG один, потому
  что рендер рисует общую лампочку под каждой активной кнопкой);
* кнопки `vinyl_btn_*` ← `preview` (ON/OFF), `prew`, `play/pause`, `next`,
  `stop`; для каждой пишется `_pressed` — та же картинка, уменьшенная до
  92 % и отцентрованная (как в `export_main_window.py`).

Скрипт печатает таблицу draw-rect для `crates/wp-ui/src/vinyl.rs` и
идемпотентен: ICC-профиль не пишется, повторный запуск даёт те же байты.

Запуск:

    python tools/export_vinyl.py
"""

from __future__ import annotations

import argparse
from pathlib import Path

from PIL import Image
from psd_tools import PSDImage

ROOT = Path(__file__).resolve().parents[1]
DEFAULT_PSD = ROOT / "assets/sprites/vinyl_record_player/vinyl_record_player.psd"
DEFAULT_OUT = ROOT / "assets/sprites/vinyl_record_player"
PRESSED_SCALE = 0.92

# Спрайты, копируемые из слоёв PSD как есть: (имя PNG, имя слоя).
PLAIN_SPRITES = [
    ("vinyl_platter", "platter"),
    ("speed_control_light_off", "speed_control_light_off"),
    ("speed_control_light_on", "speed_control_light_on"),
    ("vinyl_strobe_knob", "stroboscop_control"),
    ("vinyl_strobe_knob_glint", "блик_stroboscop_control"),
    ("vinyl_disk", "disk"),
    ("vinyl_disk_glint", "блик_disk"),
    ("vinyl_track_title", "track_title"),
    ("vinyl_spindle", "ось_пластинки"),
    ("vinyl_mechanism", "механизм"),
    ("vinyl_tonarm", "tonarm_off"),
    ("vinyl_tonarm_on", "tonarm_on"),
    ("vinyl_under_tonarm", "under_tonarm"),
    ("vinyl_fixator_open", "fixator_open"),
    ("vinyl_fixator_closed", "fixator_closed"),
    ("vinyl_volume_thumb", "volume_thumb"),
    ("backlighting_on", "backlighting_on"),
]

# Слой фона: панель прибора, запечённая в PSD.
BACKGROUND_LAYER = "vinyl_background"

# Кнопки панели транспорта: (имя PNG, имя слоя).
BUTTON_SPRITES = [
    ("vinyl_btn_power", "preview"),
    ("vinyl_btn_prew", "prew"),
    ("vinyl_btn_play_pause", "play/pause"),
    ("vinyl_btn_next", "next"),
    ("vinyl_btn_stop", "stop"),
]


def walk(layer):
    yield layer
    if layer.is_group():
        for child in layer:
            yield from walk(child)


def find_layer(psd, name: str):
    """Первый слой с именем `name` (группы пропускаются).

    В PSD два одинаковых слоя `backlighting_on` (лампочки у кнопки питания и
    у play/pause) — спрайт общий, поэтому берётся первый.
    """
    for layer in walk(psd):
        if layer.name == name and not layer.is_group():
            return layer
    raise KeyError(f"layer {name!r} not found")


def layer_image(layer) -> Image.Image:
    # Скрытый слой `tonarm_on` (в PSD он выключен для сверки позы) `composite()`
    # отдаёт пустым, поэтому читаем его пиксели напрямую через `topil()`.
    image = layer.composite() if layer.visible else layer.topil()
    if image is None:
        raise RuntimeError(f"cannot composite layer {layer.name!r}")
    return image.convert("RGBA")


def save_png(image: Image.Image, path: Path) -> None:
    """Сохраняет PNG без ICC-профиля (см. `export_main_window.py`)."""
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
    left, top, right, bottom = layer.bbox
    return left, top, right - left, bottom - top


def print_rect_table(psd, out: Path | None = None) -> None:
    """Печатает draw-rect'ы по bbox слоёв и сверяет их с PNG на диске."""
    print("draw-rect для crates/wp-ui/src/vinyl.rs (спрайт рисуется 1:1):")
    print("  # фон")
    layer = find_layer(psd, BACKGROUND_LAYER)
    left, top, width, height = rect_of(layer)
    print(f"  vinyl_background: [{left}.0, {top}.0, {width}.0, {height}.0]")
    for title, sprites in (("статичные слои", PLAIN_SPRITES), ("кнопки", BUTTON_SPRITES)):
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
    psd = PSDImage.open(psd_path)
    save_png(layer_image(find_layer(psd, BACKGROUND_LAYER)), out / "vinyl_background.png")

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
    print(f"exported sprites to {args.out}")


if __name__ == "__main__":
    main()