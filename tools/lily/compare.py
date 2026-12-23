"""Cuatro pares a la misma altura de personaje, con la referencia a la izquierda."""
from PIL import Image
from pathlib import Path
import sys

p=Path(sys.argv[1])
ref=Image.open(p/'lamina.png')
sheet=Image.new('RGB',(1600,1200),'#cdd1df')
for i,x in enumerate([229,660,1100,1541]):
    a=ref.crop((x-211,0,x+211,885)).resize((281,590),Image.Resampling.LANCZOS)
    b=Image.open(p/f'v{i}.png')
    b=b.crop(b.getbbox())
    b=b.resize((round(b.width*560/b.height),560),Image.Resampling.LANCZOS)
    u,v=i%2*800,i//2*600
    sheet.paste(a,(u+55,v))
    sheet.paste(b,(u+567-b.width//2,v+11),b)
sheet.save(p/'comparacion.png')
if (p/'cara-round.png').exists():
    faces=Image.new('RGB',(1536,384),'#cdd1df')
    for i,key in enumerate(['cara','cara-smile','cara-vowel','cara-round']):
        a=Image.open(p/(key+'.png')).resize((384,384),Image.Resampling.LANCZOS)
        faces.paste(a,(i*384,0),a)
    faces.save(p/'expresiones.png')
