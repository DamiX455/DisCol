from pathlib import Path
from PIL import Image,ImageDraw
import sys
p=Path(sys.argv[1])
name=sys.argv[2]
files=sorted((p/name).glob(sys.argv[3] if len(sys.argv)>3 else '*.png'))
cols=int(sys.argv[4]) if len(sys.argv)>4 else 8
w=int(sys.argv[5]) if len(sys.argv)>5 else 150
h=w*3//2
sheet=Image.new('RGB',(cols*w,(len(files)+cols-1)//cols*(h+16)),'#b4b8cb')
d=ImageDraw.Draw(sheet)
for i,f in enumerate(files):
    x,y=i%cols*w,i//cols*(h+16)
    a=Image.open(f).resize((w,h))
    sheet.paste(a,(x,y),a)
    d.text((x+3,y+h),f.stem,fill='#30203f')
sheet.save(p/(name+'-qa.png'))
