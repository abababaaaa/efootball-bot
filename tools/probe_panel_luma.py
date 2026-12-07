
import sys, glob, os
from PIL import Image
import numpy as np

def band(gray, x0, x1, y0, y1):
    h, w = gray.shape
    sub = gray[int(h*y0):int(h*y1), int(w*x0):int(w*x1)]
    return float(np.median(sub)) if sub.size else 0.0

d = sys.argv[1]
rows = []
for p in sorted(glob.glob(os.path.join(d, "*.png"))):
    im = Image.open(p).convert('RGB')
    a = np.asarray(im).astype(np.float64)
    gray = 0.299*a[:,:,0] + 0.587*a[:,:,1] + 0.114*a[:,:,2]
    top = band(gray, 0.05, 0.95, 0.055, 0.13)
    bot = band(gray, 0.05, 0.95, 0.90, 0.98)
    lef = band(gray, 0.02, 0.10, 0.30, 0.70)
    rig = band(gray, 0.90, 0.98, 0.30, 0.70)
    inner = band(gray, 0.25, 0.75, 0.25, 0.75)
    rows.append((os.path.basename(p), top, bot, lef, rig, inner, min(top,bot,lef,rig)))

dark = [r for r in rows if r[6] <= 30]
print("frames=%d  all-borders-dark(<=30)=%d" % (len(rows), len(dark)))
for r in sorted(rows, key=lambda r: r[6]):
    print("%-30s top=%6.1f bot=%6.1f left=%5.1f right=%5.1f inner=%6.1f minb=%5.1f" % (r[0][:30], r[1], r[2], r[3], r[4], r[5], r[6]))
