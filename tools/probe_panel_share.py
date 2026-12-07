
import sys, glob, os
from PIL import Image
import numpy as np

def metric(a, x0,x1,y0,y1, step=3):
    h,w,_ = a.shape
    sub = a[int(h*y0):int(h*y1):step, int(w*x0):int(w*x1):step].astype(np.int32)
    r,g,b = sub[:,:,0], sub[:,:,1], sub[:,:,2]
    lum = (0.299*r + 0.587*g + 0.114*b)
    mx = np.maximum(np.maximum(r,g),b); mn = np.minimum(np.minimum(r,g),b)
    flat = (mx-mn <= 30) & (lum >= 45) & (lum <= 235)
    pitch = (g > 60) & (g*4 > r*5) & (g*4 > b*5)
    return float(flat.mean()), float(pitch.mean())

rows=[]
for p in sorted(glob.glob(os.path.join(sys.argv[1], "*.png"))):
    a = np.asarray(Image.open(p).convert('RGB'))
    f,bxp = metric(a, 0.15,0.85,0.18,0.82)
    f2,_ = metric(a, 0.25,0.75,0.30,0.72)
    rows.append((os.path.basename(p), f, f2, bxp))
print("frames=%d" % len(rows))
for r in sorted(rows, key=lambda x: -x[1]):
    print("%-32s flatC=%.3f flatTight=%.3f pitchC=%.3f" % (r[0][:32], r[1], r[2], r[3]))
