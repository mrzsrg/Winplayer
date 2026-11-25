"""Собирает фон окна «Библиотека» из скина плейлиста.

Окно библиотеки использует ту же сетку, полосу прокрутки и кружки кнопок,
что и плейлист, но заголовок и подписи кнопок у него свои. Подписи рисуются
во время работы через fontdue, поэтому запечённые в фоне «PLAYLIST»,
«ADD TRACK», «ADD PL» и «SAVE PL» нужно убрать. Текст вырезается маской и
заполняется `cv2.inpaint` по окружающей текстуре — без прямоугольных
заплаток и видимых швов.

Запуск (из корня репозитория):

    python tools/make_library_background.py

Нужны `pillow`, `numpy`, `opencv-python`.
"""

from pathlib import Path

import cv2
import numpy as np

ROOT = Path(__file__).resolve().parent.parent
SRC = ROOT / "assets" / "sprites" / "playlist" / "playlist_background.png"
DST = ROOT / "assets" / "sprites" / "library" / "library_background.png"

# (x0, y0, x1, y1, порог яркости) — области, где нужно стереть запечённый текст.
# Заголовок «PLAYLIST» нарисован тёмно-серым, поэтому порог ниже, чем у
# белых подписей кнопок.
TEXT_REGIONS = [
    (110, 90, 500, 170, 30),      # PLAYLIST
    (130, 2845, 490, 2930, 80),   # ADD TRACK / ADD PL
    (2340, 2845, 2500, 2930, 80), # SAVE PL
]

# Радиус восстановления: чем больше, тем сильнее размывается текстура под
# текстом. 7 px достаточно для тонких штрихов и не «замыливает» фон.
INPAINT_RADIUS = 7


def main() -> None:
    # cv2.imread не открывает пути с кириллицей на Windows, поэтому читаем
    # файл через numpy и декодируем из памяти.
    image = cv2.imdecode(np.fromfile(SRC, dtype=np.uint8), cv2.IMREAD_UNCHANGED)
    if image is None:
        raise SystemExit(f"cannot read {SRC}")
    if image.shape[2] == 4:
        bgr = image[:, :, :3]
        alpha = image[:, :, 3]
    else:
        bgr = image
        alpha = None

    gray = cv2.cvtColor(bgr, cv2.COLOR_BGR2GRAY)
    mask = np.zeros(gray.shape, np.uint8)
    for x0, y0, x1, y1, threshold in TEXT_REGIONS:
        region = gray[y0:y1, x0:x1]
        text = (region > threshold).astype(np.uint8) * 255
        # Расширяем маску, чтобы захватить сглаженные края букв.
        text = cv2.dilate(text, np.ones((5, 5), np.uint8), iterations=1)
        mask[y0:y1, x0:x1] = np.maximum(mask[y0:y1, x0:x1], text)

    cleaned = cv2.inpaint(bgr, mask, INPAINT_RADIUS, cv2.INPAINT_TELEA)
    if alpha is not None:
        cleaned = cv2.merge([cleaned[:, :, 0], cleaned[:, :, 1], cleaned[:, :, 2], alpha])

    DST.parent.mkdir(parents=True, exist_ok=True)
    ok, encoded = cv2.imencode(".png", cleaned)
    if not ok:
        raise SystemExit(f"cannot encode {DST}")
    encoded.tofile(DST)
    print(f"wrote {DST}")


if __name__ == "__main__":
    main()
