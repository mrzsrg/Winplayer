import sys
from pathlib import Path
from psd_tools import PSDImage

sys.stdout.reconfigure(encoding="utf-8")
p = PSDImage.open(Path(sys.argv[1]))
print("canvas", p.size)
for i, l in enumerate(p):
    x0, y0, x1, y1 = l.bbox
    try:
        s = l.name.encode("latin1").decode("cp1251")
    except Exception:
        s = l.name
    print(i, repr(l.name), "->", s, f"{x1-x0}x{y1-y0} @ {x0},{y0}", "vis", int(l.visible))
    out = Path("C:/Users/2007f/AppData/Local/Temp/opencode/vc_layers")
    out.mkdir(parents=True, exist_ok=True)
    img = l.composite()
    if img is not None:
        img.save(out / f"{i:02d}_{s.replace(' ', '_')}.png")
print("saved to", out)
