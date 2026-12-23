"""Control de encuadre en los PNG originales antes del remuestreo."""
from PIL import Image
from pathlib import Path
import sys
failed=False
for name in sys.argv[2:]:
    files=list((Path(sys.argv[1])/name).glob('*.png'))
    bad=[]
    for f in files:
        with Image.open(f) as a:
            x,y,r,b=a.getbbox()
            if not (x>0 and y>0 and r<a.width and (b<a.height or f.stem.startswith('asoma_'))):
                bad.append(f.stem)
    print(name,len(files),len(bad),bad[:8])
    failed |= bool(bad) or len(files)!=387
sys.exit(int(failed))
