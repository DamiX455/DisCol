"""Crea una hoja de bailes por variante y un resumen de poses en el directorio de pruebas."""
import sys
from pathlib import Path
from PIL import Image,ImageDraw
from pack import suits,extras
root=Path(sys.argv[1])
def grid(keys,modes,width,file,crop=None):
    h=width*3//2 if crop is None else round(width*(crop[3]-crop[1])/(crop[2]-crop[0]))
    sheet=Image.new('RGB',(len(keys)*width,len(modes)*(h+15)),'#bcbfd3')
    draw=ImageDraw.Draw(sheet)
    for i,variant in enumerate(modes):
        for j,key in enumerate(keys):
            with Image.open(root/variant/(key+'.png')) as a:
                sprite=a.resize((width,h),box=crop)
                x,y=j*width,i*(h+15)
                sheet.paste(sprite,(x,y),sprite)
                draw.text((x+3,y+h),variant if j==0 else key,fill='#23183c')
    sheet.save(root/file)
grid(['quieta_00','baila-fuerte_03','baila-fuerte_09','baila_20','saluda-tarde_08',
      'se-pone-auriculares_14','clic-giro_12','sentada_06'],sys.argv[2:] or suits+extras,125,'conjunto.png')
grid([f'baila-fuerte_{i:02}' for i in range(24)],sys.argv[2:] or suits,96,
     'faldas.png',(76,280,436,560))
