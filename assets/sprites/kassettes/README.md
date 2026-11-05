# Cassette skins

Each sub-folder is one cassette skin for the minimal player window.

## Folder layout

```
kassette_N/
  kassette_N.png    shell / cassette body, full canvas (RGBA)
  wheel_1.png       left reel (square, transparent background)
  wheel_2.png       right reel (square, transparent background)
  title_N.png       optional label overlay (RGBA)
  layout.txt        optional placement data (see below)
```

The shell is drawn on top of both reels, so the reel sprites can be larger
than the openings: only the part visible through the transparent holes of the
shell is shown. `wheel_1` is drawn first (under `wheel_2`), then the shell,
then the label.

## Adding a new cassette

1. Create a folder, e.g. `kassette_5/`, with the four PNG files above.
   Keep the same proportions as the existing cassettes (canvas 1504 px wide,
   the player divides design pixels by 4).
2. Either add a `layout.txt` by hand or run
   `python tools/build_kassette_layouts.py` from the repository root. The
   script reads `kassette_5.psd` and generates the file, exporting
   `title_5.png` from the PSD if needed.
3. Restart the player. The folder is discovered automatically.

Without `layout.txt` the player falls back to proportional placement (reels
at about 29% / 70% of the width, label near the top), so a folder with only
PNGs also works.

## layout.txt format

Design pixels; the logical window size is the canvas divided by 4.

```
canvas=1504x1008
wheel_1=282,303,321,322      # x,y,w,h of the left reel
wheel_2=868,288,359,362      # x,y,w,h of the right reel
title_sprite=title_1.png     # optional label texture
title_rect=165,164,876,86    # text area on the label (clipping rect)
title_draw=0,0,1504,1008     # where title_sprite is drawn (full canvas or crop)
```

Lines starting with `#` and empty lines are ignored.
