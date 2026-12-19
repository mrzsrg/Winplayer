"""Экспорт спрайтов окна «Нота-203 стерео» из `nota.psd`.

PSD плоский: динамические узлы (катушки, плёнка, кнопки, стрелки, лампочка,
регуляторы) лежат отдельными слоями поверх статической фотографии корпуса.
Скрипт собирает:

* `nota_background.png` — корпус без динамических слоёв, обрезанный по
  непрозрачной части полотна (`CROP`);
* катушки, плёнку, фиксаторы и их вращающиеся оси, стрелки VU, механизмы,
  кнопки, регуляторы и лампочку — отдельными спрайтами с координатами
  относительно того же кропа.

Для кнопок нормальный и нажатый слои лежат в PSD со сдвигом. Чтобы клик не
двигал кнопку, оба состояния сохраняются на общем полотне (объединение
bbox'ов), а в таблице печатается этот общий draw-rect.

Запуск:

    python tools/export_nota_window.py

`--table-only` только печатает прямоугольники и сверяет размеры PNG.
`--only` ограничивает экспорт перечисленными спрайтами: пересобрать четыре
ручки уровня каналов, не трогая остальные PNG.
"""

from __future__ import annotations

import argparse
from pathlib import Path

from PIL import Image
from psd_tools import PSDImage

ROOT = Path(__file__).resolve().parents[1]
DEFAULT_PSD = ROOT / "assets/sprites/nota_203/nota.psd"
DEFAULT_OUT = ROOT / "assets/sprites/nota_203"

# Непрозрачная часть полотна PSD. Пустые поля по краям окну не нужны: они
# только увеличивают прозрачную рамку вокруг корпуса. Текущий `nota.psd`
# обрезан вплотную к содержимому, поэтому начало координат — (3, 14), а не
# старые поля большого полотна. Правая кромка — по катушке (до 2567).
CROP = (3, 14, 2567, 2670)
DESIGN_SIZE = (CROP[2] - CROP[0], CROP[3] - CROP[1])

# Статические слои, которые запекаются в фон. VU-циферблаты и механизмы
# остаются отдельными: их нужно включать/выключать вместе с питанием.
# `on_effect` — подсветка кромки панели, поэтому она тоже отдельный спрайт:
# в выключенном состоянии её быть не должно.
BACKGROUND_LAYERS = ("main_fon",)

# Спрайты, которые копируются из одного слоя как есть.
PLAIN_SPRITES = [
    ("nota_vu_dial_left", "vu_dial_left_channel_on"),
    ("nota_vu_dial_right", "vu_dial_right_channel_on"),
    ("nota_needle_left", "vu_needle_left_channel"),
    ("nota_needle_right", "vu_needle_right_channel"),
    ("nota_mechanism_left", "mechanism_one_chanal"),
    ("nota_mechanism_right", "mechanism_two_chanal"),
    ("nota_reel_left", "left_coil"),
    ("nota_reel_right", "right_coil"),
    # Плёнка: две ветви от катушек к головкам — нижняя (от левой катушки) и
    # правая (подъём к правой). В PSD она лежит над корпусом и под катушками,
    # поэтому в коде рисуется между фоном и катушками и только вместе с ними.
    ("nota_tape_left", "пленка_left"),
    ("nota_tape_right", "пленка_right"),
    # Фиксаторы катушек и их центральные винты. Винт крутится вместе с
    # катушкой, поэтому лежит отдельным спрайтом и рисуется с поворотом.
    ("nota_spool_left", "left_spool_retainer"),
    ("nota_spool_right", "right_spool_retainer"),
    ("nota_spool_axis_left", "left_spool_axis"),
    ("nota_spool_axis_right", "right_spool_axis"),
    # Верхняя панель: три готовых состояния из PSD. Сеть выключена, но
    # механизм поднят — отдельный слой без подсветки; сеть включена — два
    # варианта подсветки, без механизма и вместе с ним.
    ("nota_on_effect", "on_effect без включения механизма"),
    ("nota_on_effect_mechanism", "on_effect с включенным механизмом"),
    ("nota_on_mechanism", "on_mechanism_without_power_supply"),
    ("nota_light_on", "light_on"),
    # Регуляторы уровня каналов. В PSD все четыре ручки стоят в положении
    # «0»: белая метка смотрит вниз-влево. Поэтому поворот спрайта вокруг
    # центра диска и есть отклонение от нуля (см. `nota_knob_angle`).
    ("nota_play_one_chanal", "play_one_chanal"),
    ("nota_play_two_chanal", "play_two_chanal"),
    ("nota_record_one_chanal", "record_one_chanal"),
    ("nota_record_two_chanal", "record_two_chanal"),
    # Регулятор глубины СШП (системы шумопонижения): такая же ручка, как у
    # уровней каналов, и так же стоит в PSD на «0».
    ("nota_noise_reg", "сшп_регулировка"),
    # Ленточный счётчик: неподвижный кадр (тёмная подложка окна) и три
    # вертикальные ленты с цифрами 0..9. Ленты одинаковые по рисунку, но
    # лежат в PSD на своих местах — так их и экспортируем, а в коде двигаем
    # по Y. Прозрачное окно в `main_fon` прорезано точно под кадр, поэтому
    # кадр и ленты рисуются ДО фона: он их и обрезает.
    ("nota_counter_frame", "фон_счетчиков"),
    ("nota_counter_1", "счетчик_1"),
    ("nota_counter_2", "счетчик_2"),
    ("nota_counter_3", "счетчик_3"),
]

# Кнопки: (префикс PNG, слой обычного состояния, слой нажатого состояния).
# Слой задаётся либо именем, либо парой `(имя, bbox)`: в PSD есть два слоя
# `stop_btn pressed` — новый Stop и старый нажатый Play, поэтому выбирать их
# только по имени нельзя.
# Для пары «питание» нажатый слой — только красное кольцо, поэтому в
# `_pressed` дополнительно подкладывается обычная кнопка.
BUTTON_SPRITES = [
    ("nota_recording", "recording", "recording_pressed"),
    ("nota_prev", "prev_btn", "prev_btn pressed"),
    # Нормальный Play теперь называется `play_btn`, а его нажатый слой
    # остался со старым именем `stop_btn pressed` (второй слой с таким именем).
    ("nota_play", "play_btn", ("stop_btn pressed", (535, 1567, 651, 1807))),
    ("nota_next", "next_btn", "next_btn pressed"),
    ("nota_pause", "pause_btn", "pause_btn pressed"),
    ("nota_speed_9", "9_btn", "9_btn pressed"),
    ("nota_speed_19", "19_btn", "19_btn_pressed"),
    # Маленькие клавиши-переключатели дорожек и каналов: нажатый слой лежит
    # со сдвигом, поэтому оба состояния собираются на общем полотне.
    ("nota_key_1_4", "1-4", "1-4_pressed"),
    ("nota_key_3_2", "3-2", "3-2_pressed"),
    ("nota_key_00", "oo", "oo_pressed"),
    ("nota_key_1", "1", "1_pressed"),
    ("nota_key_2", "2", "2_pressed"),
    ("nota_key_3", "3", "3_pressed"),
    ("nota_key_4", "4", "4_pressed"),
    # Клавиша СШП: защёлкивается при включении шумопонижения и отжимается при
    # выключении. Нажатый слой лежит со сдвигом, поэтому оба состояния — на
    # общем полотне.
    ("nota_noise", "сшп", "сшп_pressed"),
    # Новая кнопка Stop: оба слоя лежат выше транспорта, нажатый — со сдвигом.
    (
        "nota_stop",
        ("stop_btn", (385, 1383, 671, 1479)),
        ("stop_btn pressed", (387, 1378, 669, 1472)),
    ),
    # Сброс ленточного счётчика: маленькая круглая кнопка справа от окна.
    (
        "nota_counter_reset",
        "кнопка_сброса_счетчика",
        "кнопка_сброса_счетчика pressed",
    ),
]

# Блик света на диске регулятора: в PSD пять слоёв `блик_регулятора` — по
# одному на ручку, нарисованы одинаково, поэтому спрайт один
# (`nota_reg_glare`), а положений пять. Имена у всех бликов одинаковые, поэтому
# слой для ручки ищем по вхождению в bbox этой ручки.
GLARE_SPRITE = "nota_reg_glare"
GLARE_LAYER = "блик_регулятора"
GLARE_KNOBS = [
    ("nota_record_one_chanal", "record_one_chanal"),
    ("nota_record_two_chanal", "record_two_chanal"),
    ("nota_play_one_chanal", "play_one_chanal"),
    ("nota_play_two_chanal", "play_two_chanal"),
    ("nota_noise_reg", "сшп_регулировка"),
]


def find_glare(psd, knob_layer):
    """Слой `блик_регулятора`, лежащий на ручке `knob_layer`.

    Попадание считается по центру блика: слой лежит поверх своего регулятора
    и не выходит за его край, поэтому центр всегда внутри bbox ручки.
    """
    kx0, ky0, kx1, ky1 = knob_layer.bbox
    matches = [
        layer
        for layer in walk(psd)
        if layer.name == GLARE_LAYER
        and not layer.is_group()
        and kx0 <= (layer.bbox[0] + layer.bbox[2]) / 2 <= kx1
        and ky0 <= (layer.bbox[1] + layer.bbox[3]) / 2 <= ky1
    ]
    if len(matches) != 1:
        raise KeyError(
            f"layer {GLARE_LAYER!r} for knob {knob_layer.name!r} "
            f"matched {len(matches)} layers"
        )
    return matches[0]


# Стрелки VU поворачиваются вокруг центра нижнего кольца (в координатах
# полотна спрайта). Значения подобраны по пикселям слоёв.
NEEDLE_PIVOTS = {
    "nota_needle_left": (89.4, 146.0),
    "nota_needle_right": (98.8, 140.8),
}


def walk(layer):
    yield layer
    if layer.is_group():
        for child in layer:
            yield from walk(child)


def find_layer(psd, selector):
    """Находит слой по имени или по паре `(имя, bbox)`.

    В PSD встречаются одинаковые имена (`stop_btn pressed`): новый Stop и
    старый нажатый Play. Второй компонент селектора сужает поиск до точного
    прямоугольника слоя в координатах полотна.
    """
    if isinstance(selector, tuple):
        name, bbox = selector
    else:
        name, bbox = selector, None
    matches = [
        layer
        for layer in walk(psd)
        if layer.name == name
        and not layer.is_group()
        and (bbox is None or tuple(layer.bbox) == tuple(bbox))
    ]
    if len(matches) != 1:
        detail = f" with bbox {bbox}" if bbox is not None else ""
        raise KeyError(f"layer {name!r}{detail} matched {len(matches)} layers")
    return matches[0]


def layer_image(layer) -> Image.Image:
    image = layer.composite()
    if image is None:
        raise RuntimeError(f"cannot composite layer {layer.name!r}")
    return image.convert("RGBA")


def save_png(image: Image.Image, path: Path) -> None:
    image.info.pop("icc_profile", None)
    image.save(path)


def rect_of(layer, crop=CROP) -> tuple[int, int, int, int]:
    left, top, right, bottom = layer.bbox
    return (left - crop[0], top - crop[1], right - left, bottom - top)


def selected(name: str, only: set[str] | None) -> bool:
    """Нужно ли экспортировать спрайт `name` (фильтр `--only`)."""
    return only is None or name in only


def union_bbox(a, b) -> tuple[int, int, int, int]:
    """Объединение bbox'ов PSD в формате `(left, top, right, bottom)`."""
    return min(a[0], b[0]), min(a[1], b[1]), max(a[2], b[2]), max(a[3], b[3])


def state_image(layers, bbox) -> Image.Image:
    """Собирает состояние кнопки на общем полотне `bbox`."""
    canvas = Image.new(
        "RGBA", (bbox[2] - bbox[0], bbox[3] - bbox[1]), (0, 0, 0, 0)
    )
    for layer in layers:
        image = layer_image(layer)
        left, top, _, _ = layer.bbox
        canvas.alpha_composite(image, (left - bbox[0], top - bbox[1]))
    return canvas


def compose_background(psd) -> Image.Image:
    canvas = Image.new("RGBA", DESIGN_SIZE, (0, 0, 0, 0))
    for name in BACKGROUND_LAYERS:
        layer = find_layer(psd, name)
        image = layer_image(layer)
        left, top, _, _ = layer.bbox
        canvas.alpha_composite(image, (left - CROP[0], top - CROP[1]))
    return canvas


def print_table(psd, out: Path | None = None, only: set[str] | None = None) -> None:
    print("draw-rect для crates/wp-ui/src/lib.rs (спрайт рисуется 1:1):")
    print(f"  # design_size = [{DESIGN_SIZE[0]}.0, {DESIGN_SIZE[1]}.0]")
    print("  # простые слои")
    for png_name, layer_name in PLAIN_SPRITES:
        if not selected(png_name, only):
            continue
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
    print("  # блики регуляторов: один спрайт nota_reg_glare, пять положений")
    if selected(GLARE_SPRITE, only):
        glare_png = (out / f"{GLARE_SPRITE}.png") if out is not None else None
        for position, (png_name, layer_name) in enumerate(GLARE_KNOBS):
            left, top, width, height = rect_of(
                find_glare(psd, find_layer(psd, layer_name))
            )
            note = ""
            if position == 0 and glare_png is not None and glare_png.exists():
                with Image.open(glare_png) as sprite:
                    if sprite.size != (width, height):
                        note = (
                            f"  ! PNG {sprite.size[0]}x{sprite.size[1]} — "
                            "спрайт устарел, пересоберите"
                        )
            print(
                f"  {png_name}: [{left}.0, {top}.0, {width}.0, {height}.0]"
                f"  # блик над {layer_name}{note}"
            )

    print("  # кнопки")
    for png_name, normal_name, pressed_name in BUTTON_SPRITES:
        if not selected(png_name, only):
            continue
        normal = find_layer(psd, normal_name)
        pressed = find_layer(psd, pressed_name)
        bbox = union_bbox(normal.bbox, pressed.bbox)
        left, top = bbox[0] - CROP[0], bbox[1] - CROP[1]
        width, height = bbox[2] - bbox[0], bbox[3] - bbox[1]
        note = ""
        if out is not None:
            for suffix in ("", "_pressed"):
                png = out / f"{png_name}{suffix}.png"
                if not png.exists():
                    note += f"  ! {png.name} отсутствует"
                else:
                    with Image.open(png) as sprite:
                        if sprite.size != (width, height):
                            note += (
                                f"  ! {png.name} {sprite.size[0]}x{sprite.size[1]} — "
                                "спрайт устарел"
                            )
        print(
            f"  {png_name}: [{left}.0, {top}.0, {width}.0, {height}.0]"
            f"  # кнопка {normal_name} / {pressed_name}{note}"
        )

    print("  # питание")
    if not selected("nota_power", only):
        return
    off = find_layer(psd, ("off_btn", (2239, 1741, 2317, 1819)))
    on = find_layer(psd, ("on_btn_pressed", (2231, 1739, 2312, 1821)))
    bbox = union_bbox(off.bbox, on.bbox)
    left, top = bbox[0] - CROP[0], bbox[1] - CROP[1]
    width, height = bbox[2] - bbox[0], bbox[3] - bbox[1]
    note = ""
    if out is not None:
        for suffix in ("", "_pressed"):
            png = out / f"nota_power{suffix}.png"
            if not png.exists():
                note += f"  ! {png.name} отсутствует"
            else:
                with Image.open(png) as sprite:
                    if sprite.size != (width, height):
                        note += f"  ! {png.name} устарел"
    print(
        f"  nota_power: [{left}.0, {top}.0, {width}.0, {height}.0]"
        f"  # off_btn / off_btn + on_btn_pressed{note}"
    )


def export(psd_path: Path, out: Path, only: set[str] | None = None) -> None:
    psd = PSDImage.open(psd_path)
    out.mkdir(parents=True, exist_ok=True)
    if selected("nota_background", only):
        save_png(compose_background(psd), out / "nota_background.png")

    for png_name, layer_name in PLAIN_SPRITES:
        if not selected(png_name, only):
            continue
        save_png(layer_image(find_layer(psd, layer_name)), out / f"{png_name}.png")

    # Блик один на все пять ручек: слои в PSD нарисованы одинаково.
    if selected(GLARE_SPRITE, only):
        first_knob = find_layer(psd, GLARE_KNOBS[0][1])
        save_png(
            layer_image(find_glare(psd, first_knob)),
            out / f"{GLARE_SPRITE}.png",
        )

    for png_name, normal_name, pressed_name in BUTTON_SPRITES:
        if not selected(png_name, only):
            continue
        normal = find_layer(psd, normal_name)
        pressed = find_layer(psd, pressed_name)
        bbox = union_bbox(normal.bbox, pressed.bbox)
        save_png(state_image([normal], bbox), out / f"{png_name}.png")
        save_png(state_image([pressed], bbox), out / f"{png_name}_pressed.png")

    # Питание: обычное состояние — тёмная кнопка, включённое — та же кнопка
    # плюс красное кольцо `on_btn_pressed`. В PSD по два слоя каждого имени,
    # берём ту пару, которая соответствует текущему draw-rect.
    if selected("nota_power", only):
        off = find_layer(psd, ("off_btn", (2239, 1741, 2317, 1819)))
        on = find_layer(psd, ("on_btn_pressed", (2231, 1739, 2312, 1821)))
        bbox = union_bbox(off.bbox, on.bbox)
        save_png(state_image([off], bbox), out / "nota_power.png")
        save_png(state_image([off, on], bbox), out / "nota_power_pressed.png")

    print_table(psd, out, only)
    print(f"exported sprites to {out}")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--psd", type=Path, default=DEFAULT_PSD)
    parser.add_argument("--out", type=Path, default=DEFAULT_OUT)
    parser.add_argument(
        "--table-only",
        action="store_true",
        help="только напечатать draw-rect'ы и сверить размеры PNG",
    )
    parser.add_argument(
        "--only",
        help="экспортировать только перечисленные спрайты (через запятую)",
    )
    args = parser.parse_args()
    only = None
    if args.only:
        only = {name.strip() for name in args.only.split(",") if name.strip()}

    if args.table_only:
        print_table(PSDImage.open(args.psd), args.out, only)
        return
    export(args.psd, args.out, only)


if __name__ == "__main__":
    main()
