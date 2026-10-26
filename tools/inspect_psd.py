from __future__ import annotations

import argparse
import json
from pathlib import Path

import cv2
import numpy as np
from PIL import Image, ImageDraw
from psd_tools import PSDImage

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / "assets_compare"
SHEETS = OUT / "psd_sheets"
DIFFS = OUT / "psd_composite_diff"

WINDOWS = {
    "main": {
        "psd": ROOT / "assets/sprites/main_window/main_window.psd",
        "skin": ROOT / "assets/skin/main_window.png",
    },
    "equalizer": {
        "psd": ROOT / "assets/sprites/equalizer/equalizer.psd",
        "skin": ROOT / "assets/skin/equalizer.png",
    },
    "playlist": {
        "psd": ROOT / "assets/sprites/playlist/playlist.psd",
        "skin": ROOT / "assets/skin/playlist.png",
    },
}


def as_int(value, default=0):
    try:
        return int(value)
    except (TypeError, ValueError):
        return default


def layer_record(layer, parent, depth, index):
    bbox = layer.bbox
    left, top, right, bottom = (as_int(v) for v in bbox)
    width = max(0, right - left)
    height = max(0, bottom - top)
    name = getattr(layer, "name", "") or ""
    path = f"{parent}/{name}" if parent else name
    record = {
        "index": index,
        "depth": depth,
        "name": name,
        "path": path,
        "bbox": [left, top, right, bottom],
        "size": [width, height],
        "visible": bool(getattr(layer, "visible", True)),
        "opacity": as_int(getattr(layer, "opacity", 255), 255),
        "blend_mode": str(getattr(layer, "blend_mode", "")),
        "kind": str(getattr(layer, "kind", "")),
        "clipping": bool(getattr(layer, "clipping", False)),
        "is_group": bool(layer.is_group()),
        "has_mask": bool(getattr(layer, "mask", None)),
    }
    return record


def walk_layers(layer, parent="", depth=0, start=0, out=None):
    if out is None:
        out = []
    index = start
    record = layer_record(layer, parent, depth, index)
    out.append(record)
    index += 1
    if record["is_group"]:
        for child in layer:
            child_start = index
            index = walk_layers(child, record["path"], depth + 1, child_start, out)
    return index


def checkerboard(width, height, cell=12, low=38, high=58):
    yy, xx = np.mgrid[0:height, 0:width]
    mask = (((xx // cell) + (yy // cell)) % 2).astype(np.uint8)
    image = np.full((height, width, 3), low, np.uint8)
    image[mask == 1] = high
    return image


def make_sheet(window, composite, records):
    cell_w, cell_h = 260, 210
    cols = 6
    rows = max(1, (len(records) + cols - 1) // cols)
    sheet = Image.new("RGB", (cols * cell_w, rows * cell_h), (18, 18, 22))
    draw = ImageDraw.Draw(sheet)
    w, h = composite.size
    for i, record in enumerate(records):
        cx = (i % cols) * cell_w
        cy = (i // cols) * cell_h
        draw.rectangle([cx, cy, cx + cell_w - 1, cy + cell_h - 1], outline=(62, 62, 70))
        label = f'{record["index"]:02d} {record["name"]}'
        draw.text((cx + 6, cy + 5), label[:38], fill=(215, 215, 220))
        x0, y0, x1, y1 = record["bbox"]
        x0 = max(0, min(w, x0))
        y0 = max(0, min(h, y0))
        x1 = max(0, min(w, x1))
        y1 = max(0, min(h, y1))
        if x1 > x0 and y1 > y0:
            crop = composite.crop((x0, y0, x1, y1)).convert("RGB")
            crop.thumbnail((cell_w - 14, cell_h - 52), Image.Resampling.LANCZOS)
            bg = Image.fromarray(checkerboard(*crop.size))
            bg.paste(crop, (0, 0))
            sheet.paste(bg, (cx + 7, cy + 38))
        draw.text(
            (cx + 6, cy + cell_h - 12),
            f'{record["size"][0]}x{record["size"][1]} @ {x0},{y0}',
            fill=(150, 155, 165),
        )
    path = SHEETS / f"{window}_layers.png"
    sheet.save(path)
    return path


def compare_composite(window, composite, skin_path):
    skin = Image.open(skin_path).convert("RGB")
    if skin.size != composite.size:
        return {
            "status": "size_mismatch",
            "composite_size": list(composite.size),
            "skin_size": list(skin.size),
        }
    a = np.asarray(composite.convert("RGB"), dtype=np.int16)
    b = np.asarray(skin, dtype=np.int16)
    delta = np.abs(a - b)
    max_delta = delta.max(axis=2)
    metrics = {
        "status": "ok",
        "mean_abs": float(delta.mean()),
        "max_abs": int(delta.max()),
        "pixels_over_8": int((max_delta > 8).sum()),
        "pixels_over_32": int((max_delta > 32).sum()),
        "changed_fraction": float((max_delta > 8).mean()),
    }
    amplified = np.clip(delta * 8, 0, 255).astype(np.uint8)
    Image.fromarray(amplified).save(DIFFS / f"{window}_diff_x8.png")
    return metrics


def inspect_window(window, paths, with_sheets):
    psd = PSDImage.open(paths["psd"])
    records = []
    total = 0
    for layer in psd:
        total = walk_layers(layer, "", 0, total, records)
    composite = psd.composite(force=True)
    if composite is None:
        raise RuntimeError(f"no composite for {paths['psd']}")
    composite = composite.convert("RGB")
    metrics = compare_composite(window, composite, paths["skin"])
    sheet_path = make_sheet(window, composite, records) if with_sheets else None
    return {
        "window": window,
        "psd": str(paths["psd"]),
        "skin": str(paths["skin"]),
        "canvas": list(psd.size),
        "composite_metrics": metrics,
        "layer_count": len(records),
        "layers": records,
        "sheet": str(sheet_path) if sheet_path else None,
    }


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--no-sheets", action="store_true")
    args = parser.parse_args()
    OUT.mkdir(parents=True, exist_ok=True)
    SHEETS.mkdir(parents=True, exist_ok=True)
    DIFFS.mkdir(parents=True, exist_ok=True)
    result = {"design_scale": 4, "windows": {}}
    for window, paths in WINDOWS.items():
        print(f"[{window}] {paths['psd'].name}")
        data = inspect_window(window, paths, not args.no_sheets)
        result["windows"][window] = data
        metrics = data["composite_metrics"]
        if metrics["status"] == "ok":
            print(
                f"  layers={data['layer_count']} canvas={data['canvas']} "
                f"mean={metrics['mean_abs']:.4f} over8={metrics['pixels_over_8']} "
                f"over32={metrics['pixels_over_32']}"
            )
        else:
            print(f"  size mismatch: {metrics}")
        for record in data["layers"]:
            if record["is_group"]:
                continue
            print(
                f"  {record['index']:02d} {record['path']:<48} "
                f"{record['size'][0]}x{record['size'][1]} @ "
                f"{record['bbox'][0]},{record['bbox'][1]} "
                f"vis={int(record['visible'])} op={record['opacity']}"
            )
    target = OUT / "psd_layers.json"
    target.write_text(json.dumps(result, ensure_ascii=False, indent=2), encoding="utf-8")
    print(f"wrote {target}")


if __name__ == "__main__":
    main()
