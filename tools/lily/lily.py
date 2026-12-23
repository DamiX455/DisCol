"""Lily • modelo paramétrico. Coordenadas de dibujo en unidades de 2 mm."""
import bpy, sys, json, bmesh, shutil
from math import *
from pathlib import Path
from mathutils import Vector, Matrix, Euler
from collections import defaultdict

mode, folder, source = sys.argv[-3:]
out, src = Path(folder).resolve(), Path(source).resolve()
dance_only=mode.startswith('dance-')
spin_only=mode.startswith('spin-')
mode=mode.removeprefix('dance-').removeprefix('spin-')
if mode=='verify':
    assert bpy.ops.wm.open_mainfile(filepath=str(src/'lily.blend'))=={'FINISHED'}
    scene=bpy.context.scene
    arm=bpy.data.objects['Lily']
    assert scene.render.fps==12 and scene.render.engine=='BLENDER_EEVEE'
    clips=json.loads((out/'clips.json').read_text())
    for name,n in clips.items():
        action=bpy.data.actions[name]
        assert tuple(action.frame_range)==(1,n+(name!='mirada'))
    scene.frame_set(1)
    meshes=[o for o in scene.objects if o.type=='MESH']
    vertices=[o.matrix_world@Vector(v) for o in meshes for v in o.bound_box]
    dims=[max(v[j] for v in vertices)-min(v[j] for v in vertices) for j in range(3)]
    print('VERIFIED',len(meshes),len(arm.data.bones),len(clips),dims)
    sys.exit(0)
D=bpy.data
S=bpy.context.scene
for o in list(D.objects): D.objects.remove(o,do_unlink=True)
R=S.render
R.engine='BLENDER_EEVEE'
R.film_transparent=True
R.fps=12
R.resolution_percentage=100
R.resolution_x,R.resolution_y=512,768
R.image_settings.file_format='PNG'
R.image_settings.color_mode='RGBA'
R.image_settings.compression=12
S.view_settings.view_transform='Standard'
S.eevee.taa_render_samples=4
cam=D.objects.new('Retrato',D.cameras.new('Ortográfica'))
S.collection.objects.link(cam)
S.camera=cam
cam.data.type='ORTHO'
cam.data.ortho_scale=1.94
def camera(angle):
    dot.inputs[1].default_value=Matrix.Rotation(angle,3,"Z") @ Vector((-.38,-.72,.58))
    cam.location=(5*sin(angle),-5*cos(angle),1.19)
    cam.rotation_euler=(pi/2-.062,0,angle)
unit=.002
def blend(a,b,t):
    t=max(0,min(t,1))
    return tuple(x+(y-x)*t for x,y in zip(color(a),color(b)))
def color(h):
    if not isinstance(h,str): return h
    return tuple(((c/255+.055)/1.055)**2.4 for c in bytes.fromhex(h))+(1,)
def paint(c,shade=.03):
    return color(c)[:3]+(shade,)
mat=D.materials.new('Seda • luz de escenario')
nodes=mat.node_tree.nodes
nodes.clear()
def node(kind,x,y,*inputs):
    n=nodes.new('ShaderNode'+kind)
    n.location=(x,y)
    for i,v in enumerate(inputs):
        if isinstance(v,bpy.types.NodeSocket): mat.node_tree.links.new(v,n.inputs[i])
        elif v is not None: n.inputs[i].default_value=v
    return n
attr=node('VertexColor',-820,300)
attr.layer_name='Tinta'
geo=node('NewGeometry',-900,-100)
dot=node('VectorMath',-640,-100,geo.outputs['Normal'],(-.38,-.72,.58))
dot.operation='DOT_PRODUCT'
ramp=node('ValToRGB',-410,-100,dot.outputs['Value'])
cr=ramp.color_ramp
cr.elements[0].color=(.36,.30,.50,1)
for v,c in [(.18,(.42,.36,.56,1)),(.26,(.69,.64,.81,1)),(.56,(.78,.73,.88,1)),(.64,(.97,.95,.99,1))]:
    cr.elements.new(v).color=c
cr.elements[-1].color=(1,.99,1,1)
edge=node('LayerWeight',-410,-400,.50)
rim=node('ValToRGB',-150,-360,edge.outputs['Facing'])
rc=rim.color_ramp
rc.elements[0].color=(1,1,1,1)
for v,c in [(.54,(.93,.91,.98,1)),(.68,(1.23,1.23,1.26,1)),(.76,(1.17,1.17,1.22,1)),(.83,(.27,.22,.39,1))]:
    rc.elements.new(v).color=c
rc.elements[-1].color=(.10,.07,.19,1)
def mul(a,b,x):
    n=node('MixRGB',x,160,1,a,b)
    n.blend_type='MULTIPLY'
    return n.outputs[0]
lit=mul(mul(attr.outputs[0],ramp.outputs[0],60),rim.outputs[0],300)
tint=node('MixRGB',540,160,attr.outputs['Alpha'],attr.outputs[0],lit)
emit=node('Emission',750,160,tint.outputs[0])
node('OutputMaterial',740,160,emit.outputs[0])
skin='ffe1d8'
white='f7f1fc'
ink='30203f'
blue='aec8ff'
light='ddecff'
dark='758bd1'
coral='ff5472'
gold='ffc477'
dress='533763'
trim='d8c2f0'
shoe='473354'
palette={
    'rock':('291f39','ff4168','3b2942'),
    'lofi':('97565b','ffcf88','c07966'),
    'electronica':('292567','54fff0','6048ae'),
    'clasica':('244766','ffdc84','385f81'),
    'navidad':('bb2548','fff3e8','a82142'),
    'halloween':('422456','ff9743','65327a'),
    'verano':('46b4b0','ffcf70','76d9cb')}
costume=mode in palette
dress,trim,top=palette.get(mode,(dress,trim,white))
shoe=dress if costume else shoe
sides=(-1,1)
def side(s): return '.L' if s==1 else '.R'
groups=defaultdict(lambda:([],[],[]))
part='head'
def surface(rows,c,loop=False):
    v,f,cols=groups[part]
    n=len(rows[0])
    for i,row in enumerate(rows):
        k=len(v)
        v.extend(tuple(a*unit for a in p) for p in row)
        cols.extend([color(c(i,j) if callable(c) else c) for j in range(n)])
        if i:
            for j in range(n):
                a=k+j
                b=k+(j+1)%n
                f.append((a-n,b-n,b,a))
    if loop:
        start=k-(len(rows)-1)*n
        f.extend((k+j,k+(j+1)%n,start+(j+1)%n,start+j) for j in range(n))
        return
    f.extend([tuple(reversed(range(k-(len(rows)-1)*n,k-(len(rows)-2)*n))),tuple(range(k,k+n))])
def lathe(c,profile,n=32,wave=0,freq=12):
    rows=[]
    for z,x,y,rx,ry in profile:
        row=[]
        for j in range(n):
            a=tau*j/n
            w=1+wave*cos(freq*a)
            row.append((x+rx*w*sin(a),y-ry*w*cos(a),z+wave*ry*.42*cos(freq*a)))
        rows.append(row)
    surface(rows,c)
def oval(c,x,y,z,a,b,d,n=16):
    lathe(c,[(z+d*sin(t),x,y,a*cos(t),b*cos(t)) for t in [1.51*(i/5-1) for i in range(11)]],n)
def sweep(c,pts,depth=1,n=10,steps=4,axis=(0,1,0)):
    p=[Vector(q) for q in pts]
    path=[]
    for i in range(len(p)-1):
        a,b,u,d=p[max(i-1,0)],p[i],p[i+1],p[min(i+2,len(p)-1)]
        for j in range(steps):
            t=j/steps
            path.append(b+.5*t*(u-a+t*(2*a-5*b+4*u-d+t*(3*b-a-3*u+d))))
    path.append(p[-1])
    rows=[]
    for i,q in enumerate(path):
        t=(path[min(i+1,len(path)-1)]-path[max(0,i-1)]).to_3d().normalized()
        h=t.cross(Vector(axis)).normalized()
        if h.length<.1: h=t.cross(Vector((1,0,0))).normalized()
        k=t.cross(h)
        rows.append([q.to_3d()+max(.12,q.w)*(h*cos(tau*j/n)+depth*k*sin(tau*j/n)) for j in range(n)])
    surface(rows,c)
def flower(x,y,z,r):
    for j in range(5):
        a=j*tau/5
        sweep(white,[(x+k*r*sin(a),y-r*l,z+k*r*cos(a),r*w) for k,l,w in [(0,0,.1),(.55,.24,.35),(1,.14,.02)]],.45)
    oval(gold,x,y-.32*r,z,r*.21,r*.2,r*.21)
def bow(c,x,y,z,r):
    for s in sides:
        sweep(c,[(x,y,z,4),(x+s*r*.76,y,z+r*.13,r*.36),(x+s*r,y,z+r*.18,r*.29)],.42)
        sweep(c,[(x,y,z,4),(x+s*r*.35,y*1.10,z-r*.72,r*.16),(x+s*r*.64,y*1.29,z-r*1.65,r*.24)],.23)
    oval(c,x,y,z,r*.2,r*.19,r*.22)
mouths=('mouth','smile','vowel','round')
def face():
    global part
    part='head'
    rings=[]
    profile=[(658,-39,1.5,6),(659.5,-34,6,15),(664,-24,16,31),(674,-14,29,45),
             (681,-9,37,53),(690,-6,44,58),(700,-3,50,62),(714,0,59,65),
             (730,1,65,66),(755,2,65,65),(782,4,55,54),(800,4,30,32)]
    for i in range(len(profile)-1):
        for h in range(4):
            t=h/4
            z,y,w,d=[a+(b-a)*t for a,b in zip(profile[i],profile[i+1])]
            ring=[]
            for j in range(112):
                a=tau*j/112
                x=w*sin(a)
                nose=3.8*exp(-(x/4.4)**2-((z-696)/5)**2)
                ring.append((x,y-d*cos(a)-nose*max(0,cos(a)),z))
            rings.append(ring)
    def complexion(i,j):
        x,y,z=rings[i][j]
        shadow=.66*exp(-((z-729)/21)**2)+.48*exp(-((z-663)/8)**2)+.27*(abs(x)/63)**4
        base=blend('ffe6dc','f2a1ac',shadow)
        blush=.78*exp(-((abs(x)-31)/15)**2-((z-696)/7.7)**2)
        return paint(blend(base,'ff909f',blush),.09)
    surface(rings,complexion)
    for s in sides:
        oval(paint('ffcebf'),59*s,-4,700,10,7,15)
        def stroke(c,pts):
            sweep(paint(c),[(s*x,y,z,r) for x,y,z,r in pts],.55,10,6)
        stroke('805575',[(11,-66,738,.25),(24,-62,743,1.55),(41,-51,740,.16)])
        part='lid'+side(s)
        def lens(cx,z,w,h,offset,fill):
            rows=[]
            for k in range(15):
                r=.095+.905*k/14
                row=[]
                for j in range(48):
                    a=tau*j/48
                    x=cx+w*r*cos(a)
                    row.append((s*x,-67+.0076*x*x-offset-1.15*(1-r*r),z+h*r*sin(a)))
                rows.append(row)
            rows.append([(x*.965+s*cx*.035,y+.55,z0) for x,y,z0 in rows[-1]])
            surface(rows,fill)
        lens(25,714,16.2,12.6,0,lambda i,j:paint(blend('fffafa','c49bb8',max(0,sin(tau*j/48)*i/14)**3)))
        part='iris'+side(s)
        def iris(i,j):
            v=i/14*sin(tau*j/48)
            c=blend('252049','5961bc',.62-v)
            c=blend(c,'65e4ff',(-v-.06)*1.3)
            return paint(blend(c,'281b43',max(0,(i-12)/2)))
        lens(24,714,10.6,12.5,1.8,iris)
        lens(24,715,5,8,3.4,paint('42366d'))
        lens(20,720,3.2,3.5,5.2,paint('ffffff'))
        lens(29.4,710,1.55,1.65,4.9,paint('ffffff'))
        stroke('b8ffff',[(20,-68,706,.28),(24,-68,704.8,.95),(27,-67,706,.22)])
        part='lid'+side(s)
        stroke('bb707d',[(11,-67,723,.1),(21,-65,731,.7),(33,-61,730,.55),(41,-56,724,.1)])
        stroke('29172f',[(8,-68,714,.15),(14,-69,723,1.6),(24,-68,727,2.55),(34,-64,725,2.95),(41,-60,719,2),(47,-58,724,.12)])
        stroke('402039',[(33,-64,705,.3),(39,-60,709,.75),(41,-59,716,1.35),(40,-60,721,1.5)])
        for j in range(3):
            x=31+4*j
            stroke('29172f',[(x,-69+.006*x*x,726-j*2,1.55),(x+3+j,-68+.006*x*x,731-j*2,.13)])
        part='head'
    sweep(paint('d98286'),[(-1.2,-68,695,.12),(0,-68.4,694,.65),(1.3,-68,695,.16)])
    part='mouth'
    sweep(paint('9a435b'),[(-4.9,-62.7,682.3,.14),(-2.5,-63,681,.63),(0,-63.2,680.6,.81),(2.5,-63,681,.63),(4.9,-62.7,682.3,.14)])
    part='smile'
    sweep(paint('ad4559'),[(-8,-62.4,683,.19),(-4,-63,680,.85),(1,-63,679.4,1),(6,-62.8,681,.75),(8,-62.4,683,.1)])
    for part,w,h in [('round',4.4,5.3),('vowel',8.4,6.2)]:
        oval(paint('96354e'),0,-63,681,w,1.3,h,32)
        oval(paint('ff8797'),0,-64,678.8,w*.73,.65,h*.44,24)
        if part=='vowel':
            sweep(paint('fff6eb'),[(-6,-64,684,.22),(0,-64.5,685,1.14),(6,-64,684,.22)])
    part='head'
def strand(points,depth=.62,seed=0):
    # Secciones elípticas orientadas a lo largo de la mecha, con reflejos por vértice.
    p=[Vector(q) for q in points]
    path=[]
    for i in range(len(p)-1):
        a,b,u,d=p[max(i-1,0)],p[i],p[i+1],p[min(i+2,len(p)-1)]
        for j in range(7):
            t=j/7
            path.append(b+.5*t*(u-a+t*(2*a-5*b+4*u-d+t*(3*b-a-3*u+d))))
    path.append(p[-1])
    rows=[]
    for i,q in enumerate(path):
        tangent=(path[min(i+1,len(path)-1)]-path[max(0,i-1)]).to_3d().normalized()
        axis=Vector((1,0,0))
        v=tangent.cross(axis).normalized()
        h=v.cross(tangent)
        rows.append([q.to_3d()+max(q.w,.1)*(h*cos(tau*j/20)+v*depth*sin(tau*j/20)) for j in range(20)])
    def dye(i,j):
        t=i/(len(path)-1)
        z=rows[i][j].z
        edge=abs(cos(j*tau/20))
        base=blend('a8c6ff','c1d9ff',.45+.3*sin(seed*3))
        base=blend(base,'baaef3',max(0,(660-z)/185))
        base=blend(base,'657bbc',.66*edge**5+.13*sin(seed+2*j)**2)
        sparkle=exp(-((z-768-2.2*sin(seed*3+j*4))/(5+3*sin(seed+j)**2))**2)
        return blend(base,'f3f7ff',.79*sparkle+.24*exp(-((edge-.62)/.1)**2)+.13*t)
    surface(rows,dye)
def hair():
    global part
    part='head'
    lathe('95afea',[(688,0,23,52,42),(721,0,15,74,57),(760,0,7,73,61),(787,0,4,62,54),(805,0,4,43,39),(815,0,4,10,11)],64)
    # La raya se abre sobre la ceja izquierda de Lily.
    for i,(x,end,z,w) in enumerate([(-58,-44,691,13),(-49,-34,699,15),(-37,-24,697,16),
                                    (-26,-14,695,16),(-16,-6,700,14),(-6,1,703,12),(6,4,705,9)]):
        def front(u,r): return -r*sqrt(max(.17,1-(u/79)**2))
        strand([(13+x*.25,-13+i*1.55,804+i*1.18,2.7),(x*.69+6,front(x*.69+6,48),794,w*.88),
                (x,front(x,66),763,w),(x-3,front(x-3,75),730,w*.92),
                ((x+end)*.5,front(x,76),z+13,w*.62),(end-2,front(end-2,77),z+4,w*.19),
                (end+1.4,front(end,77),z-3-i%3,.1)],.51,i)
    for i in range(3):
        strand([(14+4*i,-12+2*i,808+i,3),(23+i*6,-45+i*3,793,10),(39+i*7,-62+5*i,761,11),
                (56+5*i,-55+6*i,730,10),(53+5*i,-56+6*i,707,7),(40+7*i,-58+6*i,692-i*2,.2)],.64,8+i)
    for s in sides:
        strand([(s*32,0,806,6),(s*60,-28,770,15),(s*68,-33,729,13),(s*60,-45,703,10),(s*45,-57,688,.1)],.75,s)
        strand([(s*50,3,781,6),(s*67,-6,745,12),(s*68,-14,718,11),(s*59,-18,682,.16)],.76,s)
        for j in range(2):
            strand([(s*(58+4*j),-29,757,4),(s*(56+5*j),-40,722,5),(s*(47+6*j),-46,699,3.6),
                    (s*(38+6*j),-45,687,2.1),(s*(30+7*j),-44,681-j*4,.12)],.64,12+j)
        part='locks'
        for j in range(2):
            strand([(s*(59+8*j),-22,733,8),(s*(55+7*j),-37,677,10),(s*(44+8*j),-61,624,8),
                    (s*(51+9*j),-60,582,8),(s*(56+8*j),-56,542,7),(s*(49+9*j),-51,522,5),(s*(36+9*j),-46,507+j*5,.13)],.78,s*4+j)
        part='head'
    part='mane'
    for i in range(-5,6):
        a=i/5
        x=67*a
        y=61-25*a*a
        strand([(x*.24,14,804,9),(x*.85,y*.86,772,19),(x,y,720,22),(x*1.04,y-6,652,20),
                (x*1.18+12*sin(i),y-4,581,18),(x*1.17-5,y+4,521,14),
                (x*.97+9,y+14,490+14*a*a,8),(x*.55+5,y+17,470+37*a*a+10*cos(i),.2)],.96,i)
    for i in range(-4,5):
        a=i/4
        x=64*a
        y=82-24*a*a
        strand([(x*.34,14,810,6),(x*.71,y*.74,784,14),(x*.97,y,735,16),(x*.98+8*sin(i),y-3,661,15),
                (x*1.31+14*cos(i),y+2,592,13),(x*1.23-6,y+16,540+7*i,11),
                (x*.81-12,y+12,493+14*a*a,8),(x*.63-19,y+9,478+33*a*a,.13)],.7,2*i)
    for s in sides:
        strand([(s*64,13,759,5),(s*76,32,676,7),(s*98,42,603,6),(s*113,52,550,4),(s*99,48,520,.12)],.83,s)
        for j in range(3):
            strand([(s*(30+j*11),55,785,3),(s*(42+j*9),76-j*6,717,9),(s*(31+j*10),88-j*4,655,10),
                    (s*(45+j*15),104-j*5,593,9),(s*(39+j*19),111-j*4,550,8),
                    (s*(19+j*20),108-j*4,511,6),(s*(30+j*15),102-j*6,473+j*6,.14)],.62,j)
    part='head'
    def arc(a): return ((77-8*max(0,abs(a)-1)*4)*sin(a),-16+21*sin(a)**2-9*sin(2*a)**2,730+86*cos(a))
    sweep(dress,[(*arc(i*.08),5.5 if abs(i)<14 else 5.5-(abs(i)-13)*1.65) for i in range(-16,17)],1,16,3)
    if mode not in ('lofi','gorro','navidad','verano','halloween'):
        for i in range(-2,3):
            x,y,z=arc(i*.51)
            flower(x,y-10,z+4,17)
    flower(38,-75,765,10)
    oval(coral,60,-65,746,9,4,7)
    sweep(coral,[(66,-65,745,2.6),(66,-65,777,2.8),(78,-64,768,4),(77,-65,759,.5)])
def ribbon(c,path,cycles,closed=True):
    # Cinta con espesor. Cada sección recorre anverso y reverso del plisado.
    rows=[]
    n=cycles*10
    for j in range(n+1):
        t=j/n
        a=cycles*t*tau
        row=[]
        for sign in (1,-1):
            for k in (range(5) if sign==1 else reversed(range(5))):
                u=k/4
                row.append(path(t,u,cos(a)*u,sin(a)*u,sign*.55))
        rows.append(row)
    surface(rows[:-1] if closed else rows,c,closed)
def pinna(s):
    def point(t,u,c,f,h):
        a=pi*(t-.5)*1.27
        return (s*(55+u*(28+3*c)),(28+10*u)*sin(a),603+(23+6*u)*cos(a)-u*12+5*c+h)
    ribbon(white,point,7,False)
def body():
    global part
    part='chest'
    oval(skin,0,0,659,21,20,35)
    lathe(top,[(521,0,0,48,37),(548,0,-6,60,52),(573,0,-7,64,54),(605,0,0,66,38),(625,0,0,61,32),(639,0,0,25,24),(654,0,0,24,23)],64)
    lathe(white,[(609,0,0,57,46),(616,0,0,54,45),(638,0,0,26,28),(656,0,0,26,26)],72,.065)
    bow(trim if costume else dress,0,-51,626,23)
    oval(gold,0,-57,626,4,3,5)
    lathe(dress,[(481,0,0,52,42),(506,0,0,42,38),(541,0,-4,59,54),(549,0,-5,62,56)])
    for s in sides:
        if not costume:
            ribbon(white,lambda t,u,c,f,h:(s*(29+4*cos(2*pi*t)+u*13+2*f),-39-13*t-5*c+h,483+65*t),5,False)
        sweep(trim,[(36*s,-34,485,1.6),(33*s,-34,509,1.6),(43*s,-47,549,1.6)])
        oval(top,62*s,0,609,19,28,19)
        if not costume: pinna(s)
    part='skirt'
    def skirt(c,levels,w=.073):
        rows=[]
        for z,r in levels:
            row=[]
            for j in range(144):
                a=tau*j/144
                fold=cos(12*a+.004*(z-302))
                rr=r*(1+w*(fold-.23*cos(24*a))*(.12+.88*(490-z)/188))
                row.append((rr*sin(a),-rr*.79*cos(a),z+fold*3.8*(490-z)/188))
            rows.append(row)
        surface(rows,c)
    def hem(t,u,c,f,h):
        a=t*tau
        r=132+17*u+8*cos(12*a)+5*c+h
        return (r*sin(a),-.79*r*cos(a),310-u*25+4*cos(12*a)+3*f)
    ribbon(white,hem,36)
    levels=[(302,143),(311,139),(312,138.6),(316,136.8),(317,136.4)]
    borders={2,3}
    if mode in ('rock','electronica','clasica'):
        levels.extend((z,143-(z-302)*4/9) for z in [330,331,335,336,346,347,351,352])
        borders.update((6,7,10,11))
    first=len(groups['skirt'][1])
    skirt(lambda i,j: trim if i in borders else dress,levels+[(356,119),(425,88),(466,65),(486,49)])
    # Solo los paneles visibles, sin las tapas internas del volumen.
    skirt_wall.extend(groups['skirt'][1][first:-2])
    skirt(white,[(475,60),(490,56)],.015)
    oval(white,0,61,464,23,21,14)
    bow(white,0,74,459,69)
    if not costume:
        # La parte baja del peto es una media elipse. Costura y volante comparten borde.
        def bib(x,z):
            return -51-.47*(480-z)+.003*x*x
        rows=[]
        for j in range(45):
            t=j/44
            a=min(1,t*2.4)*pi/2
            z=343+54*(1-cos(a))+max(0,t-1/2.4)*144
            w=56*sin(a)+.35-max(0,t-1/2.4)*27
            row=[]
            for k in range(48):
                x=w*sin(tau*k/48)
                row.append((x,bib(x,z)-4*cos(tau*k/48)-1.4*sin(4*pi*t)*cos(tau*k/48),z))
            rows.append(row)
        surface(rows,white)
        def edge(t,u,c,f,h):
            if t<.25 or t>.75:
                s=-1 if t<.25 else 1
                v=min(t,1-t)*4
                x,z=s*(40+16*v),481-84*v
                nx,nz=s,.17
            else:
                a=tau*(t-.5)
                x,z=56*sin(a),397-54*cos(a)
                nx,nz=sin(a),-cos(a)
            w=-4+21*u+3*f
            return (x+w*nx,bib(x,z)+4*c+h+1.5,z+w*nz)
        ribbon(white,edge,20,False)
        stitch=[]
        for j in range(61):
            x,y,z=edge(j/60,0,0,0,0)
            stitch.append((x*.97,bib(x,z)-5.4,z+2,.95))
        sweep('85698f',stitch,1,8,2)
    for s in sides:
        part='thigh'+side(s)
        lathe(ink,[(346,35*s,0,35,35),(389,32*s,0,35,35),(432,28*s,0,32,31),(470,23*s,0,26,27)])
        lathe(white,[(230,40*s,-6,17,17),(264,39*s,-5,21,22),(384,36*s,0,33,33)])
        part='shin'+side(s)
        lathe(white,[(40,s*44,0,12,14),(71,s*44,0,12,14),(116,s*45,2,17,19),(165,s*45,5,24,26),(194,s*44,4,24,25),(233,s*40,-6,18.5,18.5),(244,s*40,-6,17,17),(251,s*40,-6,13,13)])
        part='foot'+side(s)
        x=44*s
        oval(white,x,-13,38,18,33,20)
        lathe(shoe,[(0,x,7,12,13),(4,x,7,13,14),(19,x,7,11,12),(29,x,6,15,16),(44,x,7,17,16),(51,x,8,14,14)])
        lathe(shoe,[(4,x,-35,14,25),(8,x,-29,19,36),(14,x,-25,21,42),(20,x,-22,21,44),(25,x,-21,20,42),(30,x,-17,18,37),(33,x,-11,16,31),(40,x,-2,15,21),(44,x,4,14,17)],48)
        lathe(ink,[(0,x,-38,15,23),(3,x,-38,19,27),(7,x,-36,20,29)],40)
        oval(white,x,-14,44,16,29,12)
        sweep(shoe,[(x+19*sin(a),-29,30+24*cos(a),4.2) for a in [i*.3 for i in range(-5,6)]])
        sweep(gold,[(x+s*(13+u),-34,47+v,1.35) for u,v in [(0,7),(6,0),(0,-7),(-6,0),(0,7)]],1,10,2)
        oval('b38bba',x-6,-63,24,5,1.1,1.6)
        part='arm'+side(s)
        sweep(skin,[(s*65,0,611,17),(s*79,0,570,18),(s*96,-3,516,14)])
        if mode=='verano':
            oval(skin,96*s,-3,516,16,16,17)
        else:
            sweep(dress,[(s*80,0,572,23),(s*91,0,538,21),(s*98,-3,511,20)])
        if not costume:
            def cuff(t,u,c,f,h):
                a=t*tau
                r=19+10*u+3*c+h
                return (s*80+r*sin(a),r*cos(a),581-22*u-5*s*sin(a)+3*f)
            ribbon(white,cuff,10)
        part='elbow'+side(s)
        def sleeve(c,a,b,r,u):
            sweep(c,[(s*(96+t*54),-3-19*t,516-102*t,v) for t,v in [(a,r),(b,u)]],1,32)
        if costume:
            width={'verano':11,'rock':15,'lofi':29,'electronica':17,'clasica':34}.get(mode,43)
            if mode=='verano':
                sleeve(skin,0,1.17,16,width)
            else:
                sleeve(dress,-.05,1.14,20,width)
            sleeve(trim,.91,1.01,3+width*.91,3+width*.94)
        else:
            def bell(t,u,c,f,h):
                a=t*tau
                r=34+10*u+4*c+h
                return (s*(148+9*u)+.88*r*cos(a),-23-4*u+r*sin(a),416-19*u+s*.46*r*cos(a)-.18*r*sin(a)+3*f)
            ribbon(white,bell,14)
            rows=[]
            for t in [-.1,.05,.36,.72,.9,.91,.94,.95,1]:
                row=[]
                for j in range(72):
                    a=tau*j/72
                    r=20+23*t*t+3*cos(8*a)*t
                    row.append((s*(96+54*t)+.88*r*cos(a),-3-19*t+r*sin(a),516-102*t+s*.46*r*cos(a)-.18*r*sin(a)))
                rows.append(row)
            surface(rows,lambda i,j:trim if i in (5,6) else dress)
        part='hand'+side(s)
        oval(skin,s*161,-27,384,13,10,23)
        for j in range(4):
            x=s*(154+j*5)
            sweep(skin,[(x,-29,381,4),(x+s*5,-33,365+j,3.4),(x+s*4,-37-j,357+abs(j-1)*3,2.7),(x+s*2,-40-j,354+abs(j-1)*3,1.35)])
        sweep(skin,[(s*154,-32,392,5),(s*148,-37,378,4),(s*148,-37,370,2)])
def meshes():
    obs={}
    groups.pop("omit",None)
    for name,(v,f,c) in groups.items():
        m=D.meshes.new(name)
        m.from_pydata(v,[],f)
        m.materials.append(mat)
        attr=m.color_attributes.new(name='Tinta',type='FLOAT_COLOR',domain='POINT')
        attr.data.foreach_set('color',[a for p in c for a in p])
        bm=bmesh.new()
        bm.from_mesh(m)
        bmesh.ops.recalc_face_normals(bm,faces=list(bm.faces))
        bm.to_mesh(m)
        bm.free()
        for p in m.polygons: p.use_smooth=len(p.vertices)==4
        o=D.objects.new(name,m)
        S.collection.objects.link(o)
        obs[name]=o
    return obs
def render(path):
    R.filepath=str(path)+'.png'
    assert bpy.ops.render.render(write_still=True)=={'FINISHED'}
def props():
    global part
    part='phones'
    sweep(ink,[(85*sin(a),-8,719+105*cos(a),8) for a in [i*.16 for i in range(-10,11)]])
    for s in sides:
        oval(ink,s*79,-22,714,17,30,34)
        oval(coral,s*87,-27,714,13,29,29)
        oval(gold,s*94,-28,714,8,19,19)
    part='mic'
    sweep(ink,[(0,-125,571,8),(0,-125,638,8)])
    oval(trim,0,-125,654,16,16,20)
    oval(dress,0,-125,637,11,11,5)
    part='seat'
    lathe(dress,[(178,0,0,98,78),(225,0,0,103,83),(246,0,0,96,80)])
    for s in sides:
        lathe(shoe,[(0,75*s,0,9,10),(185,75*s,0,13,14)])
    part='lap'
    lathe(dress,[(370,0,-93,127,151),(400,0,-86,126,156),(439,0,-73,113,146),(465,0,-28,83,83),(484,0,0,55,45)],80,.03)
    lathe(white,[(354,0,-95,130,151),(369,0,-93,124,147),(385,0,-93,117,142)],80,.055)
    lathe(dress if costume else white,[(377,0,-246,45,12),(403,0,-234,74,26),(453,0,-190,76,67),(474,0,-122,65,97),(483,0,-31,46,34)])
    lathe(white,[(476,0,0,63,59),(490,0,0,57,49)])
def style():
    global part
    part='head'
    if mode in ('gorro','lofi','verano','navidad','halloween'):
        hat={'gorro':'804885','lofi':'cf7944','verano':'ffd689','navidad':dress,'halloween':ink}[mode]
        radius={'verano':122,'halloween':111}.get(mode,86)
        lathe(hat,[(779,0,0,radius,radius),(787,0,0,radius+1,radius+1),(793,0,0,80,81),(815,0,0,69,71),(833,0,0,45,42),(839,0,0,11,12)],48)
        lathe(white if mode=='navidad' else dress,[(789,0,0,84,84),(801,0,0,80,80)],48)
        if mode=='halloween':
            lathe(ink,[(802,0,0,79,78),(824,-9,0,58,55),(844,-26,0,34,30),(857,-49,0,15,13),(861,-63,0,3,3)])
            sweep(ink,[(-45,0,849,12),(-66,0,851,10),(-89,0,835,.3)])
            oval(trim,0,-84,798,13,4,10)
            oval(ink,0,-89,798,8,2,5)
        elif mode=='navidad':
            lathe(dress,[(800,0,0,78,79),(821,9,0,66,59),(840,25,0,48,35),(851,39,0,24,18),(853,46,0,8,7)])
            sweep(dress,[(40,0,828,24),(73,0,822,19),(97,0,791,3)],1,24)
            oval(white,98,0,786,20,21,21)
        elif mode=='gorro': oval(white,0,0,841,18,18,17)
        else: flower(-53,-70,800,23)
    if mode=='gafas':
        for s in sides:
            sweep(ink,[(s*(27+22*cos(t)), -84,714+18*sin(t),2.3) for t in [tau*j/24 for j in range(25)]])
            sweep(ink,[(s*49,-84,718,2),(s*69,-49,720,2),(s*72,0,718,2)])
        sweep(gold,[(-6,-84,717,2),(0,-84,719,2),(6,-84,717,2)])
    if mode=='lazo': bow(coral,-57,-66,790,37)
    if mode in ('coleta','trenzas'):
        part='mane'
        groups.pop(part)
        part='head'
        for s in sides:
            for j in range(5):
                x=s*(6+10*j)
                strand([(x*.3,27,804-j*2,4),(x*.75,70-3*j,780,10),(x,83-3*j,736,12),(x*.86,76-3*j,701,11),(x*.54,46-3*j,674+2*j,1)],.72,j)
        part='mane'
        if mode=='coleta':
            oval(dress,0,72,771,38,30,32)
            for i in range(-4,5):
                strand([(i*4,69,777,11),(i*8,109,785,16),(i*10+42,133,731,18),(i*11+66,125,638,17),(i*9+69,110,576,14),(i*7+42,118,500+6*i,.3)],.95,i)
            bow(coral,0,142,770,28)
        else:
            for s in sides:
                for i in range(3):
                    sweep(lambda row,col:blend([blue,'92afed','c9dfff'][i],'b6a1ef',.64*row/48),[(s*(65+12*sin(j*.92+i*tau/3)+.56*j),14+12*cos(j*.92+i*tau/3),718-j*9,10-j*.09) for j in range(25)],1,10,2)
                bow(coral,79*s,-4,500,18)
                sweep(blue,[(s*79,13,502,7),(s*82,10,478,15),(s*94,6,456,.5)])
    if not costume: return
    part='chest'
    if mode=='rock':
        for s in sides:
            sweep(ink,[(s*53,-30,622,11),(s*33,-57,591,13),(s*10,-65,539,1)],.28)
            for j in range(3): oval(gold,s*(44-j*9),-63,605-j*18,4,4,4)
    if mode in ('lofi','navidad'):
        lathe(trim,[(595,0,-5,64,60),(611,0,-5,71,61),(642,0,0,41,41)])
        sweep(trim,[(32,-60,612,15),(22,-74,570,16),(29,-64,517,16)],.35)
    if mode=='clasica':
        for j in range(-7,8): oval(white,j*7,-66+j*j*.48,557+j*j*.79,4,4,4)
        oval(gold,0,-69,553,7,5,11)
    if mode=='electronica':
        for s in sides:
            sweep(trim,[(s*58,-36,615,4),(s*39,-61,577,4),(0,-68,552,4)])
            oval(trim,s*65,-28,617,15,12,16)
    part='skirt'
    if mode=='halloween':
        for s in sides:
            sweep(trim,[(0,-92,404,3),(s*41,-88,425,18),(s*77,-57,432,1)],.28)
            sweep(trim,[(0,-93,406,3),(s*27,-97,392,13),(s*55,-90,393,1)],.28)
        oval(ink,0,-102,406,14,8,22)
        for s in sides: oval(gold,s*6,-110,410,3,2,4)
    if mode in ('verano','navidad','lofi'):
        for j in range(-3,4):
            a=j*.35
            flower(130*sin(a),-106*cos(a),348+11*cos(j*3),13 if mode=='lofi' else 18)
    if mode=='verano': bow(trim,-32,-51,482,32)
    if mode=='rock':
        lathe(ink,[(470,0,0,65,53),(492,0,0,56,45)])
        for j in range(-3,4): oval(trim,j*13,-54+.95*j*j,480,4,3,5)
skirt_wall=[]
camera(0)
face()
hair()
body()
style()
if mode!='portrait': props()
obs=meshes()
if mode=='portrait':
    for k in mouths: obs[k].hide_render=k!='mouth'
    R.resolution_x=R.resolution_y=1024
    S.eevee.taa_render_samples=12
    cam.data.ortho_scale=.407
    cam.location=(0,-5,1.501)
    cam.rotation_euler=(pi/2,0,0)
    render(out/'cara')
    for key in mouths[1:]:
        for k in mouths: obs[k].hide_render=k!=key
        render(out/f'cara-{key}')
    for k in mouths: obs[k].hide_render=k!='mouth'
    sys.exit(0)
A=D.armatures.new('Lily FK')
rig=D.objects.new('Lily',A)
S.collection.objects.link(rig)
bpy.context.view_layer.objects.active=rig
rig.select_set(True)
assert bpy.ops.object.mode_set(mode='EDIT')=={'FINISHED'}
def bone(name,parent,xyz):
    b=A.edit_bones.new(name)
    b.head=Vector(xyz)*unit
    b.tail=b.head+Vector((0,.045,0))
    if parent: b.parent=A.edit_bones[parent]
bone('root',None,(0,0,0))
bone('pelvis','root',(0,0,448))
bone('chest','pelvis',(0,0,486))
bone('head','chest',(0,0,672))
bone('mane','chest',(0,32,733))
bone('locks','chest',(0,-36,695))
for key in mouths: bone(key,'head',(0,-63,681))
bone('skirt','pelvis',(0,0,482))
bone('lap','pelvis',(0,0,482))
bone('seat','root',(0,0,0))
bone('phones','head',(0,0,735))
bone('mic','chest',(0,-125,595))
for s in sides:
    k=side(s)
    bone('lid'+k,'head',(s*25,-61,714))
    bone('iris'+k,'lid'+k,(s*25,-65,714))
    bone('arm'+k,'chest',(s*65,0,611))
    bone('elbow'+k,'arm'+k,(s*96,-3,516))
    bone('hand'+k,'elbow'+k,(s*154,-25,400))
    bone('thigh'+k,'pelvis',(s*36,0,448))
    bone('shin'+k,'thigh'+k,(s*40,-6,235))
    bone('foot'+k,'shin'+k,(s*44,0,44))
assert bpy.ops.object.mode_set(mode='OBJECT')=={'FINISHED'}
for name,o in obs.items():
    o.vertex_groups.new(name=name).add(list(range(len(o.data.vertices))),1,'REPLACE')
    o.modifiers.new('FK','ARMATURE').object=rig
    o.parent=rig
B=rig.pose.bones
clips={'quieta':36,'baila-suave':24,'baila':24,'baila-fuerte':24,'sentada':24,'dormida':36,
       'se-pone-auriculares':30,'canta':24,'saluda-manana':24,'saluda-tarde':24,'saluda-noche':24,
       'asoma':24,'clic-risa':18,'clic-sorpresa':18,'clic-giro':24,'mirada':9}
def pose(name,i,n):
    u=i/n
    t=tau*u
    e=sin(t/2)**2
    g=min(1,2*e)
    a=sin(t)
    b=sin(2*t)
    beat=sin(4*t)
    power={'baila-suave':.38,'baila':.7,'baila-fuerte':1}.get(name,0)
    sit=name in ('sentada','dormida')
    sleep=name=='dormida'
    sing=name=='canta'
    phones=name=='se-pone-auriculares'
    laugh=name=='clic-risa'
    surprise=name=='clic-sorpresa'
    spin=name=='clic-giro'
    peek=name=='asoma'
    hello=name.startswith('saluda')
    for p in B:
        p.matrix_basis=Matrix.Identity(4)
        p.rotation_mode='QUATERNION'
    def move(key,x=0,y=0,z=0):
        B[key].location=Vector((x,y,z))*unit
    def turn(key,x=0,y=0,z=0):
        B[key].rotation_quaternion=Euler((x,y,z)).to_quaternion()
    def show(key,v):
        B[key].scale=(max(.00001,v),)*3
    show('lap',sit)
    show('seat',sit)
    show('skirt',not sit)
    show('mic',g if sing else 0)
    show('phones',1 if mode=='auriculares' else g if phones else 0)
    if mode!='auriculares': move('phones',0,-10*(1-g),55*sin(pi*g))
    move('mic',0,0,-140*(1-g))
    if spin: turn('root',z=t-.76*sin(t))
    if peek: move('root',z=-e*448)
    strong=name=='baila-fuerte'
    if strong: turn('root',z=t-.84*sin(t))
    pulse=-cos(4*t+(.99 if name=="baila-suave" else .58))
    weight=sin(2*t)
    rest=0 if power or sit else 1-g*spin
    sway=power*(39*weight+10*a)+17*rest
    jump=strong*37*max(0,pulse)**2
    drop=power*(14-11*pulse)+4*rest
    move('pelvis',sway,0,-187 if sit else jump-drop)
    turn('pelvis',0,power*.057*weight-.048*rest,power*.16*sin(t+.32)+.048*rest)
    breath=a*(2 if name in ('quieta','dormida','sentada') else 0)
    move('chest',z=breath+g*(9*surprise+4*beat*laugh))
    turn('chest',-.18*sleep-.14*g*(name=='saluda-noche'),-.17*power*weight+.075*rest+.08*g*hello+.07*g*laugh,-.27*power*a+.16*g*g*sing*b)
    gaze=name=='mirada'
    dx=(i%3-1) if gaze else 0
    dz=(1-i//3) if gaze else 0
    turn('head',-.14*dz+.28*sleep+.07*power*beat-.09*g*surprise,.18*sleep-.118*rest+.23*power*sin(2*t-.74)-.22*g*hello+.11*g*sing*a+.22*peek*e+.023*breath,.28*dx+.34*power*a+.09*g*laugh)
    turn('mane',-.06*power*(1+sin(4*t-.8)),.10*power*sin(2*t-1.1)+.18*spin*e,.19*power*sin(t-.7)-.23*strong*e)
    turn('locks',-.052*power,.09*power*sin(2*t-.82))
    turn('skirt',-.066*power*(1-.34*pulse),-.072*power*sin(2*t-1.1),.18*power*sin(t-.6)+.19*spin*e-.17*strong*e)
    B['skirt'].scale.x=1+.10*power
    B['skirt'].scale.y=1+.19*power
    close=max(0,1-abs(i-int(n*.71))/1.65) if not gaze else 0
    if sleep: close=1
    if laugh: close=g
    if surprise: close=0
    expression='mouth'
    if g>.27:
        if hello or power: expression='smile'
        if surprise: expression='round'
        if laugh or sing: expression='vowel' if laugh or beat>-.55 else 'round'
    for key in mouths: show(key,key==expression)
    if expression=='vowel': B['vowel'].scale.z=.83+.23*beat
    for s in sides:
        k=side(s)
        B['lid'+k].scale=(1,1,max(.055,1-.945*close+.19*g*surprise))
        move('iris'+k,dx*3.3,0,dz*2.5)
        if sit:
            turn('thigh'+k,-1.42)
            turn('shin'+k,1.42)
            move('foot'+k,z=0)
        else:
            # El pie de apoyo permanece en el suelo y el libre describe un arco.
            phase=max(0,-s*weight)
            stride=phase**3*power
            heel=87*stride
            goal=Vector((s*(44+25*stride),139*stride,44+heel+jump))
            hip=Vector((36*s,0,448))
            rot=B['pelvis'].rotation_quaternion
            delta=rot.inverted()@(goal-B['pelvis'].location/unit-hip)
            d1=Vector((4*s,-6,-213))
            d2=Vector((4*s,6,-191))
            length=min(delta.length,d1.length+d2.length-.01)
            axis=delta.normalized()
            pole=Vector((s*.065,-1,0))
            pole=(pole-axis*axis.dot(pole)).normalized()
            along=(length**2+d1.length_squared-d2.length_squared)/(2*length)
            knee=axis*along+pole*sqrt(max(0,d1.length_squared-along**2))
            upper=d1.rotation_difference(knee)
            lower=d2.rotation_difference(axis*length-knee)
            B['thigh'+k].rotation_quaternion=upper
            B['shin'+k].rotation_quaternion=upper.inverted()@lower
            B['foot'+k].rotation_quaternion=(rot@lower).inverted()@Euler((.7*stride,0,s*.23*stride)).to_quaternion()
        turn('hand'+k,-.15-.28*g*(hello or sing),s*(.12+.31*power*sin(2*t+.6)+.23*g*hello),-.24*s*power)
        # En reposo se juntan las manos delante del delantal.
        working=phones or (hello and (s==1 or name=='saluda-manana')) or (sing and s==1) or (laugh and s==-1)
        loosen=g if working or surprise or spin else 0
        arm=.08 if sit else .035+.26*loosen
        turn('arm'+k,-.47+.18*loosen,-s*arm)
        target=(s*19,-143,429)
        if name=='baila-suave':
            turn('arm'+k,-.40-.10*s*b,-s*(.04+.09*s*b))
            target=(s*32+34*sin(t),-147,470+17*beat)
        if name=='baila':
            turn('arm'+k,-.22-.20*s*b,-s*(.33+.26*s*b))
            target=(s*(76+22*s*b),-143,568+70*s*b+18*beat)
        if strong:
            reach=(1+sin(2*t+s*.64))*.5
            turn('arm'+k,-.32-.17*s*a,-s*(.29+1.57*reach))
            target=(s*(94+38*reach),-105,525+272*reach)
        if hello and (s==1 or name=='saluda-manana'):
            turn('arm'+k,-.47+.21*g,-s*(.035+g*(.985 if name=='saluda-manana' else .815)))
            target=(s*(164+41*beat),-80,696 if name!='saluda-noche' else 643)
        if phones:
            turn('arm'+k,-.47+.28*g,-s*(.035+.395*g))
            target=(s*83,-51,708)
        if sing and s==1: target=(0,-127,601)
        if laugh and s==-1: target=(-31,-98,651)
        if sit: target=(s*65,-170,461)
        if target:
            rot=B['arm'+k].rotation_quaternion
            pivot=Vector((s*65,0,611))
            joint=Vector((s*96,-3,516))
            rest_target=Vector((s*19,-143,429))
            if working: target=rest_target.lerp(Vector(target),g)
            if surprise or spin: target=rest_target.lerp(Vector((s*173,-104,503)),g)
            v=rot.inverted()@(Vector(target)-pivot)-(joint-pivot)
            q=Vector((s*65,-24,-132)).rotation_difference(v)
            B['elbow'+k].rotation_quaternion=q
def animate():
    rig.animation_data_create()
    for name,n in clips.items():
        act=D.actions.new(name)
        act.use_fake_user=True
        rig.animation_data.action=act
        for i in range(n+(name!='mirada')):
            pose(name,i%n,n)
            for p in B:
                for channel in ('location','rotation_quaternion','scale'):
                    p.keyframe_insert(channel,frame=i+1,group=p.name)
def select(name):
    rig.animation_data.action=D.actions[name]
    rig.animation_data.action_slot=D.actions[name].slots[0]
    S.frame_end=clips[name]
    S.frame_set(1)
animate()
select('quieta')
if mode=='views':
    S.eevee.taa_render_samples=12
    for i,a in enumerate([0,.62,pi/2,pi]):
        camera(a)
        render(out/f'v{i}')
    sys.exit(0)
if mode=='qa':
    from mathutils.bvhtree import BVHTree
    # Probar cada pose en coordenadas del hueso de falda. Cada pieza es rígida.
    wall=BVHTree.FromPolygons(groups['skirt'][0],skirt_wall)
    def transform(bone):
        return B[bone].matrix @ B[bone].bone.matrix_local.inverted()
    crossings={}
    for clip,count in clips.items():
        if clip in ('sentada','dormida'): continue
        select(clip)
        for i in range(count):
            S.frame_set(i+1)
            space=transform('skirt').inverted()
            for key in ('thigh.L','thigh.R','shin.L','shin.R'):
                v,f,_=groups[key]
                matrix=space@transform(key)
                limb=BVHTree.FromPolygons([matrix@Vector(p) for p in v],f)
                if wall.overlap(limb):
                    crossings.setdefault(clip+' '+key,[]).append(i)
    (out/'cruces.json').write_text(json.dumps(crossings))
    if crossings: raise ValueError(f'Cruces con la falda: {crossings}')
    select('quieta')
    skills=Path.home()/'.codex/skills'
    sys.path.extend(str(skills/('blender-'+s)/'scripts') for s in ('asset-qa','animation'))
    import qa_check,loop_check,review_shots
    visible=[k for k in obs if k not in ('lap','seat','phones','mic','round','vowel','smile')]
    for name,keys in [('modelo',visible),('utileria',['lap','seat','phones','mic'])]+[(k,[k]) for k in mouths[1:]]:
        result=qa_check.run(objects=keys,profile='render',eps=.00004,tol=.004,uv=False,no_modifiers=True)
        (out/(name+'.json')).write_text(json.dumps(result,default=str,indent=1))
    loops={k:loop_check.run(object=rig.name,action=k) for k in clips if k!='mirada'}
    (out/'loops.json').write_text(json.dumps(loops,default=str,indent=1))
    select('quieta')
    for m in ['random','wire']:
        print(review_shots.run(objects=visible,mode=m,out=str(out/(m+'.png')),res=360))
    sys.exit(0)
if mode=='base':
    bpy.context.preferences.filepaths.save_version=0
    bpy.ops.wm.save_as_mainfile(filepath=str(src/'lily.blend'),compress=True)
    (out/'clips.json').write_text(json.dumps(clips))
cache={}
for name,n in clips.items():
    if spin_only and name!="clic-giro": continue
    if dance_only and not name.startswith("baila"): continue
    select(name)
    for i in range(n):
        if mode=='test' and i not in (0,n//4,n//2,n*3//4): continue
        S.frame_set(i+1)
        key=tuple(round(v,6) for p in B for row in p.matrix_basis for v in row)
        path=out/mode/f'{name}_{i:02}'
        if key in cache:
            shutil.copyfile(cache[key],path.with_suffix('.png'))
        else:
            render(path)
            cache[key]=path.with_suffix('.png')
