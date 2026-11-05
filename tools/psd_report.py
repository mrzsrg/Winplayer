"""Quick layer report for the updated PSD files (no skin comparison)."""
from __future__ import annotations

import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SPR = ROOT / "assets/sprites"


def main() -> None:
    sys.stdout.reconfigure(encoding="utf-8")
    from psd_tools import PSDImage

    out: list[str] = []

    for name in ("main_window/main_window.psd", "playlist/playlist.psd"):
        psd_path = SPR / name
        out.append(f"\n=== {psd_path} canvas={PSDImage.open(psd_path).size} ===")
        psd = PSDImage.open(psd_path)

        def walk(layer, parent="", depth=0):
            x0, y0, x1, y1 = layer.bbox
            w, h = x1 - x0, y1 - y0
            if layer.is_group():
                out.append(f"{'  ' * depth}[G] {layer.name!r} ({w}x{h} @ {x0},{y0})")
                for child in layer:
                    walk(child, f"{parent}/{layer.name}", depth + 1)
            else:
                out.append(f"{'  ' * depth}- {layer.name!r} ({w}x{h} @ {x0},{y0}) vis={int(layer.visible)}")

        for layer in psd:
            walk(layer)

    # Sizes of all new sprites
    out.append("\n=== sprite sizes (design px) ===")
    from PIL import Image

    for folder in ("main_window", "playlist"):
        for p in sorted((SPR / folder).glob("*.png")):
            with Image.open(p) as im:
                out.append(f"  {folder}/{p.name}: {im.size[0]}x{im.size[1]}")

    txt = "\n".join(out)
    print(txt)
    (ROOT / "tools/psd_report.txt").write_text(txt + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
