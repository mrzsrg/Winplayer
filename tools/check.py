from __future__ import annotations

import json
from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw, ImageFont

import compare

ROOT = Path(__file__).resolve().parents[1]
ASSETS = ROOT / "assets"
MANIFEST = ASSETS / "manifest"
TMP = ROOT / "assets_compare/tmp"
COMPARE = ROOT / "assets_compare"

WINDOWS = ("main", "equalizer", "playlist")
SKIN_FILES = {
    "main": "main_window.png",
    "equalizer": "equalizer.png",
    "playlist": "playlist.png",
}
MASK_RECTS = {
    "main": [[674, 483, 224, 91]],
    "equalizer": [],
    "playlist": [],
}
STATIC_MASK_RECTS = {
    "main": [
        [190, 240, 720, 220],
        [1130, 400, 180, 110],
        [1610, 400, 140, 110],
        [70, 240, 130, 220],
        [80, 470, 840, 130],
        [120, 585, 800, 190],
        [970, 215, 1090, 110],
        [2140, 190, 710, 570],
        [430, 990, 360, 230],
    ],
    "equalizer": [],
    "playlist": [],
}


def load_json(path):
    return json.loads(Path(path).read_text(encoding="utf-8"))


def sprite_path(manifest, sid):
    info = manifest["sprites"].get(sid)
    if info is None:
        raise KeyError(f"missing sprite {sid}")
    return ASSETS / info["file"]


def load_sprite(manifest, sid):
    with Image.open(sprite_path(manifest, sid)) as image:
        return image.convert("RGBA")


def draw_sprite(canvas, manifest, sid, rect):
    image = load_sprite(manifest, sid)
    x, y = int(rect[0]), int(rect[1])
    canvas.alpha_composite(image, (x, y))


def font_for(size):
    candidates = [
        Path(r"C:\Windows\Fonts\bahnschrift.ttf"),
        Path(r"C:\Windows\Fonts\segoeuib.ttf"),
        Path(r"C:\Windows\Fonts\segoeui.ttf"),
        Path(r"C:\Windows\Fonts\arial.ttf"),
    ]
    for path in candidates:
        if path.exists():
            try:
                return ImageFont.truetype(str(path), size)
            except OSError:
                continue
    return ImageFont.load_default()


def draw_format_text(canvas, element):
    text = element.get("sample_text")
    if not text:
        return
    rect = element.get("text_rect") or element["rect"]
    color = tuple(element.get("text_color", [255, 143, 24]))
    font = font_for(50)
    draw = ImageDraw.Draw(canvas)
    cx = rect[0] + rect[2] / 2
    cy = rect[1] + rect[3] / 2
    draw.text((cx, cy), text, font=font, fill=color + (255,), anchor="mm")


def background_for(skin, window):
    sid = skin["backgrounds"][window]
    with Image.open(sprite_path(manifest, sid)) as image:
        return image.convert("RGBA")


def build_layers(manifest, skin, window):
    canvas = background_for(skin, window)
    layers = [item for item in skin["layers"] if item["window"] == window]
    for item in sorted(layers, key=lambda value: value["z"]):
        draw_sprite(canvas, manifest, item["sprite"], item["rect"])
    return canvas.convert("RGB")


def validate(manifest, skin):
    errors = []
    for sid, info in manifest["sprites"].items():
        path = ASSETS / info["file"]
        if not path.exists():
            errors.append(f"missing sprite file: {sid} -> {path}")
    for window, info in manifest["windows"].items():
        width, height = info["design_size"]
        for sid, sprite in manifest["sprites"].items():
            if sprite["window"] != window:
                continue
            x, y, w, h = sprite["source_rect"]
            if x < 0 or y < 0 or x + w > width or y + h > height:
                errors.append(f"{sid}: source_rect outside {window}: {sprite['source_rect']}")
    for item in skin["elements"]:
        sid = item.get("sample_sprite")
        if sid and sid not in manifest["sprites"]:
            errors.append(f"{item['id']}: missing sample_sprite {sid}")
        for state, value in item.get("states", {}).items():
            if value["sprite"] not in manifest["sprites"]:
                errors.append(f"{item['id']}: missing {state} sprite {value['sprite']}")
    for item in skin["layers"]:
        if item["sprite"] not in manifest["sprites"]:
            errors.append(f"layer {item['name']}: missing sprite {item['sprite']}")
    ticker = load_json(MANIFEST / "ticker_grid.json")
    expected_cols = ticker["cells"] * ticker["cell_cols"]
    if len(ticker["col_x"]) != expected_cols:
        errors.append(f"ticker_grid: expected {expected_cols} col_x, got {len(ticker['col_x'])}")
    if len(ticker["row_y"]) != ticker["rows"]:
        errors.append(f"ticker_grid: expected {ticker['rows']} row_y, got {len(ticker['row_y'])}")
    if ticker["row_y"] and ticker["row_y"][-1] != 299:
        errors.append(f"ticker_grid: last row_y is {ticker['row_y'][-1]}, expected 299")
    if errors:
        for error in errors:
            print(f"ERROR: {error}")
        raise SystemExit(1)
    print(f"validated {len(manifest['sprites'])} sprites, {len(skin['elements'])} elements")


def build_sample(manifest, skin, window):
    canvas = background_for(skin, window)
    elements = [item for item in skin["elements"] if item["window"] == window]
    for item in sorted(elements, key=lambda value: value["z"]):
        if not item.get("sample_visible", False):
            continue
        draw_sprite(canvas, manifest, item["sample_sprite"], item["rect"])
        if item.get("type") == "format_panel":
            draw_format_text(canvas, item)
    return canvas.convert("RGB")


def write_report(rows):
    lines = [
        "# Check report",
        "",
        "Assembled windows from `assets/manifest/slice_manifest.json` and `skin.json`.",
        "",
        "| Window | Check | SSIM | MAE | Pixels > 8 |",
        "|---|---|---:|---:|---:|",
    ]
    for window, check, data in rows:
        if data.get("size_mismatch"):
            lines.append(f"| {window} | {check} | size mismatch | - | - |")
            continue
        suffix = " (masked)" if data.get("masked") else ""
        value = data.get("masked", data)
        lines.append(
            f"| {window} | {check}{suffix} | {value['ssim']:.6f} | "
            f"{value['mean_abs']:.4f} | {value['pixels_over_8']} |"
        )
    lines.append("")
    lines.append("## Files")
    lines.append("")
    for window in WINDOWS:
        lines.append(f"- `assets_compare/tmp/{window}_psd_rebuild.png`")
        lines.append(f"- `assets_compare/tmp/{window}_sample.png`")
        lines.append(f"- `assets_compare/tmp/{window}_diff.png`")
    lines.append("")
    lines.append("## Notes")
    lines.append("")
    lines.append("- `sample` is compared with `assets/skin/*.png`; the main format panel is masked.")
    lines.append("- `sample_static` additionally masks time, bitrate, kHz, indicators, channel, format, spectrum, ticker, VU and the play glow.")
    lines.append("- `psd_rebuild` is compared with the PSD composite in `assets_compare/reference/`.")
    lines.append("- Dynamic text in the format panel is drawn with a system font, not sliced.")
    lines.append("")
    (COMPARE / "CHECK_REPORT.md").write_text("\n".join(lines), encoding="utf-8")


def main():
    global manifest
    manifest = load_json(MANIFEST / "slice_manifest.json")
    skin = load_json(MANIFEST / "skin.json")
    validate(manifest, skin)
    TMP.mkdir(parents=True, exist_ok=True)
    COMPARE.mkdir(parents=True, exist_ok=True)
    rows = []
    sheet_items = []
    for window in WINDOWS:
        reference = compare.load_rgb(COMPARE / "reference" / f"{window}.png")
        skin_image = compare.load_rgb(ASSETS / "skin" / SKIN_FILES[window])
        rebuilt = build_layers(manifest, skin, window)
        sample = build_sample(manifest, skin, window)
        rebuilt.save(TMP / f"{window}_psd_rebuild.png")
        sample.save(TMP / f"{window}_sample.png")

        rebuild_data = compare.metrics(np.array(rebuilt), np.array(reference))
        sample_data = compare.metrics(
            np.array(sample),
            np.array(skin_image),
            MASK_RECTS.get(window, []),
        )
        static_data = compare.metrics(
            np.array(sample),
            np.array(skin_image),
            STATIC_MASK_RECTS.get(window, []),
        )
        rows.append((window, "psd_rebuild", rebuild_data))
        rows.append((window, "sample", sample_data))
        rows.append((window, "sample_static", static_data))
        compare.save_diff(np.array(sample), np.array(skin_image), TMP / f"{window}_diff.png")
        if sample_data.get("masked"):
            compare.save_diff(
                np.array(sample),
                np.array(skin_image),
                TMP / f"{window}_diff_masked.png",
            )
        sheet_items.append((f"{window} skin", skin_image))
        sheet_items.append((f"{window} sample", sample))
        print(
            f"{window}: rebuild ssim={rebuild_data.get('ssim')} "
            f"sample ssim={sample_data.get('ssim')} "
            f"format_mask={sample_data.get('masked', {}).get('ssim')} "
            f"static={static_data.get('masked', {}).get('ssim')}"
        )
    compare.contact_sheet(sheet_items, TMP / "contact_sheet.png", width=760, columns=2)
    write_report(rows)
    print(f"wrote {COMPARE / 'CHECK_REPORT.md'}")
    print(f"wrote {TMP / 'contact_sheet.png'}")


if __name__ == "__main__":
    main()
