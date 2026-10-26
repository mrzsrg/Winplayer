from __future__ import annotations

import argparse
import ctypes
import time
from ctypes import wintypes
from pathlib import Path

from PIL import ImageGrab


def enable_dpi_awareness() -> None:
    try:
        ctypes.windll.user32.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
    except Exception:
        try:
            ctypes.windll.shcore.SetProcessDpiAwareness(2)
        except Exception:
            pass


def find_window(title: str) -> int:
    user32 = ctypes.windll.user32
    user32.FindWindowW.argtypes = [wintypes.LPCWSTR, wintypes.LPCWSTR]
    user32.FindWindowW.restype = wintypes.HWND
    hwnd = user32.FindWindowW(None, title)
    if not hwnd:
        raise SystemExit(f"window not found: {title}")
    return hwnd


def window_rect(hwnd: int) -> tuple[int, int, int, int]:
    rect = wintypes.RECT()
    if not ctypes.windll.user32.GetWindowRect(hwnd, ctypes.byref(rect)):
        raise SystemExit("GetWindowRect failed")
    return rect.left, rect.top, rect.right, rect.bottom


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--title", default="WINPLAYER")
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--wait", type=float, default=0.0)
    args = parser.parse_args()

    enable_dpi_awareness()
    hwnd = find_window(args.title)
    user32 = ctypes.windll.user32
    user32.ShowWindow(hwnd, 9)
    user32.SetWindowPos(hwnd, -1, 0, 0, 0, 0, 0x0001 | 0x0002 | 0x0040)
    user32.SetForegroundWindow(hwnd)
    user32.BringWindowToTop(hwnd)
    time.sleep(0.25)
    try:
        if args.wait:
            time.sleep(args.wait)
        box = window_rect(hwnd)
        image = ImageGrab.grab(bbox=box, all_screens=True)
        args.out.parent.mkdir(parents=True, exist_ok=True)
        image.save(args.out)
        print(f"{args.out} {image.width}x{image.height} box={box}")
    finally:
        user32.SetWindowPos(hwnd, 0, 0, 0, 0, 0, 0x0001 | 0x0002 | 0x0004)


if __name__ == "__main__":
    main()
