"""Временный инструмент: дерево слоёв PSD окна «Нота» с координатами."""
from __future__ import annotations

import sys
from pathlib import Path

from psd_tools import PSDImage

PATH = sys.argv[1] if len(sys.argv) > 1 else "assets/sprites/nota_203/nota.psd"
OUT = Path(sys.argv[2]) if len(sys.argv) > 2 else Path("tools/_nota_tree.txt")

lines: list[str] = []
union = None


def walk(layer, depth=0):
    global union
    x0, y0, x1, y1 = layer.bbox
    union = (x0, y0, x1, y1) if union is None else (
        min(union[0], x0),
        min(union[1], y0),
        max(union[2], x1),
        max(union[3], y1),
    )
    pad = "  " * depth
    if layer.is_group():
        lines.append(
            f"{pad}[G] {layer.name!r} ({x1 - x0}x{y1 - y0} @ {x0},{y0}) vis={int(layer.visible)}"
        )
        for child in layer:
            walk(child, depth + 1)
    else:
        lines.append(
            f"{pad}- {layer.name!r} ({x1 - x0}x{y1 - y0} @ {x0},{y0}) "
            f"kind={layer.kind} vis={int(layer.visible)} bbox={layer.bbox}"
        )


def main() -> None:
    psd = PSDImage.open(PATH)
    lines.append(f"canvas={psd.size}")
    for layer in psd:
        walk(layer)
    lines.append(f"union bbox={union}")
    lines.append(f"union size=({union[2] - union[0]}, {union[3] - union[1]})")
    OUT.write_text("\n".join(lines) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()

