"""Empaquetador independiente de Blender. Requiere Pillow."""
from pathlib import Path
import io,json,struct,sys
from concurrent.futures import ThreadPoolExecutor
from PIL import Image, ImageDraw, ImageChops, ImageFilter

HEADER=struct.Struct('<4s6H')
CLIP=struct.Struct('<40sIHH')
FRAME=struct.Struct('<II')
dest=Path(__file__).resolve().parents[2]/'crates/app/res/lily'
suits='base rock lofi electronica clasica navidad halloween verano'.split()
extras='coleta trenzas gafas gorro auriculares lazo'.split()
def encode(path,q):
    with Image.open(path) as raw:
        assert raw.size==(512,768)
        # Extender el contorno un píxel con el color de cada borde oscurecido.
        outline=raw.filter(ImageFilter.MaxFilter(3))
        outline=ImageChops.multiply(outline,Image.new('RGBA',raw.size,(75,65,102,214)))
        img=Image.alpha_composite(outline,raw).resize((256,384),Image.Resampling.LANCZOS)
    img.putalpha(img.getchannel(3).point(lambda x: min(255,64*round(x/64))))
    buf=io.BytesIO()
    img.save(buf,'WEBP',quality=q,method=4)
    return buf.getvalue()
def pack(root,name,q,variants):
    clips=json.loads((root/'clips.json').read_text())
    entries=[]
    frames=[]
    encoded={}
    sheet=Image.new('RGB',(4*216,4*344),'#ccd0df')
    draw=ImageDraw.Draw(sheet)
    for variant in variants:
        paths=[root/variant/f'{key}_{i:02}.png' for key,count in clips.items() for i in range(count)]
        with ThreadPoolExecutor(max_workers=4) as pool:
            for path in paths:
                raw=path.read_bytes()
                if raw not in encoded:
                    encoded[raw]=pool.submit(encode,path,q)
        for j,(key,count) in enumerate(clips.items()):
            label=key if variant==name else variant+'/'+key
            entries.append(CLIP.pack(label.encode(),len(frames),count,4 if key.startswith('baila') else 0))
            for i in range(count):
                path=root/variant/f'{key}_{i:02}.png'
                raw=path.read_bytes()
                data=encoded[raw].result()
                frames.append(data)
                if variant==name and i==(count//2 if not key.startswith('baila') else 3):
                    a=Image.open(io.BytesIO(data)).resize((216,324))
                    x,y=j%4*216,j//4*344
                    sheet.paste(a,(x,y),a)
                    draw.text((x+12,y+321),key,fill='#382448')
        encoded.clear()
    sheet.save(root/(name+'.png'))
    header=HEADER.pack(b'LILY',1,256,384,12,len(entries),len(frames))+b''.join(entries)
    offsets={}
    index=bytearray()
    pos=len(header)+len(frames)*FRAME.size
    for data in frames:
        if data not in offsets:
            offsets[data]=pos
            pos+=len(data)
        index+=FRAME.pack(offsets[data],len(data))
    dst=dest/(name+'.lily')
    temp=dst.with_suffix('.tmp')
    temp.write_bytes(header+index+b''.join(offsets))
    temp.replace(dst)
    print(name,len(frames),len(offsets),pos,flush=True)
if __name__=='__main__':
    root=Path(sys.argv[1])
    for name in sys.argv[3:]:
        suit=name.removesuffix('+')
        pack(root,suit,int(sys.argv[2]),[suit]+(extras if name=='base+' else []))
