"""Печатает дерево слоёв `main_window.psd` с координатами (временный инструмент)."""
from __future__ import annotations

import sys

from psd_tools import PSDImage

PATH = "assets/sprites/main_window/main_window.psd"


def walk(layer, depth=0):
    x0, y0, x1, y1 = layer.bbox
    pad = "  " * depth
    if layer.is_group():
        print(f"{pad}[G] {layer.name!r} ({x1 - x0}x{y1 - y0} @ {x0},{y0}) vis={int(layer.visible)}")
        for child in layer:
            walk(child, depth + 1)
    else:
        print(
            f"{pad}- {layer.name!r} ({x1 - x0}x{y1 - y0} @ {x0},{y0}) "
            f"kind={layer.kind} vis={int(layer.visible)}"
        )


def main() -> None:
    sys.stdout.reconfigure(encoding="utf-8")
    psd = PSDImage.open(PATH)
    print(f"canvas={psd.size}")
    for layer in psd:
        walk(layer)


if __name__ == "__main__":
    main()
