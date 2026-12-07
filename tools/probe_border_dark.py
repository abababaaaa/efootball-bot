
import sys, glob, os
from PIL import Image
import numpy as np

def dark_share(gray, x0, x1, y0, y1, thr=30):
    h, w = gray.shape
    sub = gray[int(h*y0):int(h*y1), int(w*x0):int(w*x1)]
    if sub.size == 0: return 0.0
    return float((sub <= thr).mean())

rows = []
for p in sorted(glob.glob(os.path.join(sys.argv[1], "*.png"))):
    im = Image.open(p).convert('RGB')
    a = np.asarray(im).astype(np.float64)
    g = 0.299*a[:,:,0] + 0.587*a[:,:,1] + 0.114*a[:,:,2]
    l = dark_share(g, 0.00, 0.03, 0.13, 0.90)
    r = dark_share(g, 0.97, 1.00, 0.13, 0.90)
    b = dark_share(g, 0.05, 0.95, 0.92, 0.99)
    t = dark_share(g, 0.05, 0.95, 0.145, 0.20)
    rows.append((os.path.basename(p), l, r, b, t, min(l, r, b)))

print("frames=%d" % len(rows))
for r in sorted(rows, key=lambda r: r[5]):
    print("%-30s L=%.2f R=%.2f B=%.2f T=%.2f minLRB=%.2f" % (r[0][:30], r[1], r[2], r[3], r[4], r[5]))
