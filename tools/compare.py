from __future__ import annotations

import argparse
import json
from pathlib import Path

import cv2
import numpy as np
from PIL import Image, ImageDraw


def load_rgb(path):
    with Image.open(path) as image:
        return image.convert("RGB")


def ssim(a, b):
    ga = cv2.cvtColor(np.ascontiguousarray(a), cv2.COLOR_RGB2GRAY).astype(np.float64)
    gb = cv2.cvtColor(np.ascontiguousarray(b), cv2.COLOR_RGB2GRAY).astype(np.float64)
    c1 = (0.01 * 255) ** 2
    c2 = (0.03 * 255) ** 2
    window = (11, 11)

    def box(value):
        return cv2.boxFilter(value, -1, window, normalize=True, borderType=cv2.BORDER_REFLECT)

    mu_a = box(ga)
    mu_b = box(gb)
    var_a = box(ga * ga) - mu_a * mu_a
    var_b = box(gb * gb) - mu_b * mu_b
    cov = box(ga * gb) - mu_a * mu_b
    numerator = (2 * mu_a * mu_b + c1) * (2 * cov + c2)
    denominator = (mu_a ** 2 + mu_b ** 2 + c1) * (var_a + var_b + c2)
    return float(np.mean(numerator / denominator))


def mask_array(shape, rects):
    mask = np.zeros(shape[:2], bool)
    for x, y, w, h in rects or []:
        x0 = max(0, int(x))
        y0 = max(0, int(y))
        x1 = min(shape[1], int(x + w))
        y1 = min(shape[0], int(y + h))
        if x1 > x0 and y1 > y0:
            mask[y0:y1, x0:x1] = True
    return mask


def metrics(a, b, mask_rects=None):
    if a.shape != b.shape:
        return {
            "size_mismatch": True,
            "a_shape": list(a.shape),
            "b_shape": list(b.shape),
        }
    delta = np.abs(a.astype(np.int16) - b.astype(np.int16))
    max_delta = delta.max(axis=2)
    data = {
        "size_mismatch": False,
        "mean_abs": float(delta.mean()),
        "max_abs": int(delta.max()),
        "pixels_over_8": int((max_delta > 8).sum()),
        "pixels_over_32": int((max_delta > 32).sum()),
        "fraction_over_8": float((max_delta > 8).mean()),
        "ssim": ssim(a, b),
    }
    if mask_rects:
        mask = mask_array(a.shape, mask_rects)
        if mask.any():
            aa = a.copy()
            bb = b.copy()
            aa[mask] = 0
            bb[mask] = 0
            md = np.abs(aa.astype(np.int16) - bb.astype(np.int16))
            mm = md.max(axis=2)
            data["masked"] = {
                "rects": mask_rects,
                "mean_abs": float(md.mean()),
                "max_abs": int(md.max()),
                "pixels_over_8": int((mm > 8).sum()),
                "ssim": ssim(aa, bb),
            }
    return data


def save_diff(a, b, path, gain=8):
    delta = np.abs(a.astype(np.int16) - b.astype(np.int16))
    image = np.clip(delta * gain, 0, 255).astype(np.uint8)
    Image.fromarray(image).save(path)


def overlay(a, b, path, alpha=0.5):
    image = (a.astype(np.float32) * (1 - alpha) + b.astype(np.float32) * alpha)
    Image.fromarray(image.astype(np.uint8)).save(path)


def contact_sheet(items, path, width=720, columns=3):
    prepared = []
    for title, image in items:
        copy = image.copy()
        scale = width / copy.width
        copy = copy.resize((width, max(1, int(copy.height * scale))), Image.Resampling.LANCZOS)
        prepared.append((title, copy))
    cell_w = width
    cell_h = max(image.height for _, image in prepared) + 28
    rows = (len(prepared) + columns - 1) // columns
    sheet = Image.new("RGB", (columns * cell_w, rows * cell_h), (16, 16, 20))
    draw = ImageDraw.Draw(sheet)
    for index, (title, image) in enumerate(prepared):
        x = (index % columns) * cell_w
        y = (index // columns) * cell_h
        draw.text((x + 6, y + 6), title, fill=(220, 220, 225))
        sheet.paste(image, (x, y + 24))
    sheet.save(path)
    return path


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("left")
    parser.add_argument("right")
    parser.add_argument("--out", default="")
    parser.add_argument("--mask", default="")
    parser.add_argument("--diff", default="")
    parser.add_argument("--overlay", default="")
    args = parser.parse_args()
    left = load_rgb(args.left)
    right = load_rgb(args.right)
    mask_rects = []
    if args.mask:
        mask_rects = json.loads(Path(args.mask).read_text(encoding="utf-8"))
    data = metrics(np.array(left), np.array(right), mask_rects)
    print(json.dumps(data, ensure_ascii=False, indent=2))
    if args.out:
        Path(args.out).write_text(json.dumps(data, ensure_ascii=False, indent=2), encoding="utf-8")
    if args.diff:
        save_diff(np.array(left), np.array(right), args.diff)
    if args.overlay:
        overlay(np.array(left), np.array(right), args.overlay)


if __name__ == "__main__":
    main()
