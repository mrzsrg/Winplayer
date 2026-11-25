"""Снимает последовательность включения/выключения прибора через скриншоты."""

from __future__ import annotations

import ctypes
import time
from ctypes import wintypes
from pathlib import Path

from PIL import ImageGrab

WINDOW_TITLE = "WINPLAYER"
# Позиция кнопки питания в окне (относительно его левого верхнего угла).
POWER_BUTTON_OFFSET = (38, 29)
# Моменты съёмки после нажатия (секунды от клика). Включение и выключение идут
# с одинаковой скоростью (POWER_ON_SECS = POWER_OFF_SECS = 1.6 c): бросок
# стрелок и столбцов эквалайзера занимает ~0.26 c, спад — ещё ~0.26 c, поэтому
# кадры идут плотно по всему участку броска и спада.
POWER_ON_STAMPS = [0.05, 0.08, 0.11, 0.14, 0.17, 0.2, 0.25, 0.35, 0.5, 0.8, 1.7]
POWER_OFF_STAMPS = [0.05, 0.08, 0.11, 0.14, 0.17, 0.2, 0.25, 0.35, 0.5, 0.8, 1.7]
OUT_DIR = Path("power_seq")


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


def force_foreground(hwnd: int) -> None:
    """Поднимает окно плеера на передний план (с обходом foreground lock)."""
    user32 = ctypes.windll.user32
    kernel32 = ctypes.windll.kernel32
    foreground = user32.GetForegroundWindow()
    tid_foreground = user32.GetWindowThreadProcessId(foreground, None)
    tid_current = kernel32.GetCurrentThreadId()
    user32.AttachThreadInput(tid_current, tid_foreground, True)
    user32.ShowWindow(hwnd, 9)  # SW_RESTORE
    user32.SetWindowPos(hwnd, -1, 0, 0, 0, 0, 0x0001 | 0x0002 | 0x0040)  # TOPMOST
    user32.BringWindowToTop(hwnd)
    # Нажатие ALT снимает «foreground lock» Windows и разрешает смену фокуса.
    user32.keybd_event(0x12, 0, 0, 0)
    user32.keybd_event(0x12, 0, 2, 0)
    user32.SwitchToThisWindow(hwnd, True)
    user32.SetForegroundWindow(hwnd)
    user32.SetFocus(hwnd)
    user32.AttachThreadInput(tid_current, tid_foreground, False)


def click(x: int, y: int) -> None:
    user32 = ctypes.windll.user32
    user32.SetCursorPos(int(x), int(y))
    time.sleep(0.05)
    user32.mouse_event(0x0002, 0, 0, 0, 0)  # left down
    time.sleep(0.06)
    user32.mouse_event(0x0004, 0, 0, 0, 0)  # left up


def capture(hwnd: int, out: Path) -> None:
    if ctypes.windll.user32.GetForegroundWindow() != hwnd:
        force_foreground(hwnd)
        time.sleep(0.1)
    box = window_rect(hwnd)
    image = ImageGrab.grab(bbox=box, all_screens=True)
    out.parent.mkdir(parents=True, exist_ok=True)
    image.save(out)
    print(f"{out.name} {image.width}x{image.height}")


def dial_lit_share(hwnd: int) -> int:
    """Доля оранжевых пикселей в зоне шкал: >0 — прибор включён."""
    box = window_rect(hwnd)
    image = ImageGrab.grab(bbox=box, all_screens=True).convert("RGB")
    w, h = image.size
    crop = image.crop((int(w * 0.05), int(h * 0.15), int(w * 0.62), int(h * 0.88)))
    pixels = crop.load()
    orange = 0
    total = 0
    for y in range(0, crop.height, 3):
        for x in range(0, crop.width, 3):
            r, g, b = pixels[x, y]
            total += 1
            if r > 180 and 100 < g < 210 and b < 90:
                orange += 1
    return orange * 100 // max(total, 1)


def shoot_series(hwnd: int, prefix: str, stamps: list[float]) -> None:
    started = time.monotonic()
    for stamp in stamps:
        remaining = stamp - (time.monotonic() - started)
        if remaining > 0:
            time.sleep(remaining)
        # Имя файла — фактический момент съёмки: скриншот сам по себе не быстрый,
        # и кадр может «опоздать» относительно запрошенной отметки.
        elapsed = time.monotonic() - started
        capture(hwnd, OUT_DIR / f"{prefix}_{int(elapsed * 1000):04d}ms.png")


def main() -> None:
    enable_dpi_awareness()
    hwnd = find_window(WINDOW_TITLE)
    force_foreground(hwnd)
    time.sleep(0.4)

    left, top, _, _ = window_rect(hwnd)
    button = (left + POWER_BUTTON_OFFSET[0], top + POWER_BUTTON_OFFSET[1])

    # Съёмка предполагает старт с выключенного прибора: если он уже горит,
    # гасим его и ждём конца анимации выключения.
    if dial_lit_share(hwnd) > 2:
        print("--- прибор уже включён, гасим перед съёмкой ---")
        click(*button)
        time.sleep(1.4)

    print("--- состояние до включения ---")
    capture(hwnd, OUT_DIR / "off_before.png")

    print("--- включаем прибор ---")
    click(*button)
    shoot_series(hwnd, "on", POWER_ON_STAMPS)

    print("--- ждём полного включения ---")
    time.sleep(1.2)
    capture(hwnd, OUT_DIR / "on_settled.png")

    print("--- выключаем прибор ---")
    click(*button)
    shoot_series(hwnd, "off", POWER_OFF_STAMPS)

    time.sleep(0.8)
    capture(hwnd, OUT_DIR / "off_settled.png")
    print("готово")


if __name__ == "__main__":
    main()
