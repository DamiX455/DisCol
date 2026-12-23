"""Prueba de contraste y movimiento con fotogramas ya comprimidos."""
import io,sys
from pathlib import Path
from PIL import Image
from pack import HEADER, CLIP, FRAME, dest

out=Path(sys.argv[1])
with (dest/'base.lily').open('rb') as f:
    _,_,w,h,_,n,_=HEADER.unpack(f.read(HEADER.size))
    clips={}
    for _ in range(n):
        label,start,count,_=CLIP.unpack(f.read(CLIP.size))
        clips[label.rstrip(b'\0').decode()]=start
    index=f.tell()
    def frame(name,i):
        f.seek(index+FRAME.size*(clips[name]+i))
        position,length=FRAME.unpack(f.read(FRAME.size))
        f.seek(position)
        return Image.open(io.BytesIO(f.read(length))).convert('RGBA')
    def strip(pairs):
        sheet=Image.new('RGB',(w*len(pairs),h))
        for col,(clip,i) in enumerate(pairs):
            x=w*col
            sheet.paste('white' if col%2 else 'black',(x,0,x+w,h))
            a=frame(clip,i)
            sheet.paste(a,(x,0),a)
        return sheet
    strip([('quieta',0)]*2+[('baila-fuerte',3)]*2).save(out/'contraste.png')
    dances=('baila-suave','baila','baila-fuerte')
    silhouettes=Image.new('L',(8*w,3*h),255)
    for row,name in enumerate(dances):
        for col,i in enumerate(range(0,24,3)):
            silhouettes.paste(24,(col*w,row*h,(col+1)*w,(row+1)*h),frame(name,i).getchannel('A'))
    silhouettes.resize((1024,576),Image.Resampling.LANCZOS).save(out/'siluetas.png')
    animation=[strip([(name,i) for name in dances]) for i in range(24)]
    animation[0].save(out/'bailes.webp',save_all=True,append_images=animation[1:],lossless=True,
                      duration=[83,84,83]*8,loop=0,method=3)
    look=Image.new('RGB',(3*w,3*h),'#cbcde0')
    for i in range(9):
        a=frame('mirada',i)
        look.paste(a,(w*(i%3),h*(i//3)),a)
    look.save(out/'miradas.png')
