"""Verifica la lectura aleatoria con la misma granularidad que el reproductor."""
import io
import unittest
from PIL import Image
from pack import HEADER, CLIP, FRAME, dest, suits, extras

NAMES = ('quieta baila-suave baila baila-fuerte sentada dormida '
         'se-pone-auriculares canta saluda-manana saluda-tarde saluda-noche '
         'asoma clic-risa clic-sorpresa clic-giro mirada').split()

class Atlas(unittest.TestCase):
    def test_budget(self):
        self.assertEqual(sorted(p.stem for p in dest.glob('*.lily')),sorted(suits))
        self.assertLessEqual(sum(p.stat().st_size for p in dest.glob('*.lily')),25_000_000)

    def test_stream(self):
        peak=frames=0
        for suit in suits:
            path=dest/(suit+'.lily')
            size=path.stat().st_size
            with path.open('rb') as f:
                magic,v,w,h,fps,n,m=HEADER.unpack(f.read(HEADER.size))
                self.assertEqual((magic,v,w,h,fps),(b'LILY',1,256,384,12))
                names=[p+k for p in (['']+[s+'/' for s in extras] if suit=='base' else ['']) for k in NAMES]
                self.assertEqual(n,len(names))
                index=HEADER.size+n*CLIP.size
                payload=index+m*FRAME.size
                start=0
                resting=None
                for j,expected in enumerate(names):
                    f.seek(HEADER.size+j*CLIP.size)
                    key,first,count,beats=CLIP.unpack(f.read(CLIP.size))
                    self.assertEqual(key.rstrip(b'\0').decode('ascii'),expected)
                    self.assertEqual(first,start)
                    k=expected.split('/')[-1]
                    self.assertEqual(beats,4 if k.startswith('baila') else 0)
                    if beats: self.assertEqual(count,24)
                    if k=='mirada': self.assertEqual(count,9)
                    self.assertGreater(count,0)
                    heights=[]
                    positions=set()
                    for i in reversed(range(count)):
                        f.seek(index+FRAME.size*(first+i))
                        off,length=FRAME.unpack(f.read(FRAME.size))
                        if i==0:
                            if k=='quieta':
                                resting=(off,length)
                            elif k not in ('dormida','sentada','mirada') and not beats:
                                self.assertEqual((off,length),resting,(suit,expected))
                        self.assertGreaterEqual(off,payload)
                        self.assertLessEqual(length,131072)
                        self.assertLessEqual(off+length,size)
                        f.seek(off)
                        positions.add(off)
                        data=f.read(length)
                        self.assertEqual(data[:4],b'RIFF')
                        self.assertIn(b'VP8 ',data)
                        self.assertIn(b'ALPH',data)
                        with Image.open(io.BytesIO(data)) as a:
                            self.assertEqual((a.format,a.size,a.mode),('WEBP',(w,h),'RGBA'))
                            x,y,r,b=a.getbbox()
                            heights.append(b)
                            self.assertTrue(0<x<r<w and 0<y<b and (b<h or k=='asoma'),(suit,expected,i,x,y,r,b))
                        peak=max(peak,length)
                        frames+=1
                    if k=='mirada' or beats:
                        self.assertEqual(len(positions),count,(suit,expected))
                    if k=='baila-fuerte':
                        for beat in range(4):
                            block=heights[beat*6:beat*6+6]
                            self.assertGreaterEqual(max(block)-min(block),8,(suit,expected,beat))
                    elif beats:
                        self.assertLessEqual(max(heights)-min(heights),2,(suit,expected))
                    start+=count
                self.assertEqual(start,m)
        print(f'{frames} fotogramas, WebP máximo de {peak} bytes')

if __name__=='__main__':
    unittest.main()

