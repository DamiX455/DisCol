"""Los fondos de la galería como escenas con movimiento propio.

  python tools/galeria_escenas.py ORIGEN SALIDA [número...]

Por cada `fondo-N.png` escribe `fondo-N.bucle` (lo que usa DisCol) y
`fondo-N.crudo` (para sacar el MP4 con
crates/pixels/examples/exporta_escena.rs).
"""
import struct
import sys
from pathlib import Path

import numpy as np
from PIL import Image, ImageFilter
from scipy import ndimage as ndi

from bucles import elipse, nubes, suave
from escenas import Escena

ANCHO, ALTO = 2560, 1440
# Las zonas se miden en 800x450; U lleva esos píxeles a 1080 de alto.
W, H, U = 800, 450, 1080 / 450
Y, X = np.mgrid[0:H, 0:W].astype(np.float32)
TAU = 2 * np.pi

# Cómo se encuadra cada imagen vertical en una pantalla apaisada:
#   ("corte", y)  una franja 16:9 a todo lo ancho; y = centro, de 0 a 1
#   ("giro",)     girada 90°, llena la pantalla
#   ("lado", x)   entera sobre negro; x = sitio, de 0 a 1
ENCUADRE = {
    2: ("giro",), 3: ("lado", 0.78), 4: ("corte", 0.375), 5: ("lado", 1.0), 6: ("corte", 0.50),
    7: ("giro",), 8: ("corte", 0.475), 9: ("giro",), 10: ("corte", 0.475), 11: ("lado", 0.78),
    12: ("lado", 0.78), 13: ("lado", 1.0), 14: ("giro",), 15: ("lado", 0.78), 16: ("lado", 0.78),
    17: ("lado", 0.62), 18: ("lado", 0.78),
}


def encuadrar(ruta, modo):
    with Image.open(ruta) as f:
        im = f.convert("RGB")
    if modo[0] == "giro":
        im = im.rotate(90, expand=True)
    elif modo[0] == "corte":
        alto = round(im.width * 9 / 16)
        y = round(im.height * modo[1] - alto / 2)
        im = im.crop((0, y, im.width, y + alto))
    k = ALTO / im.height if modo[0] == "lado" else max(ANCHO / im.width, ALTO / im.height)
    im = im.resize((round(im.width * k), round(im.height * k)), Image.Resampling.LANCZOS)
    # Al ampliar mucho se pierde filo: se recupera un poco, sin halos.
    return im.filter(ImageFilter.UnsharpMask(k * 1.1, 55, 2)) if k > 1.5 else im


def abre(origen, n):
    modo = ENCUADRE[n]
    im = encuadrar(origen / f"fondo-{n}.png", modo)
    if modo[0] == "lado":
        a = np.asarray(im, np.float32) / 255
        x = round((ANCHO - im.width) * modo[1])
        img = np.zeros((ALTO, ANCHO, 3), np.float32)
        # Los bordes de la tira se funden con el negro.
        c = np.arange(im.width)
        d = np.minimum(c + (0 if x else 999), c[::-1] + (0 if x + im.width < ANCHO else 999))
        funde = suave(d / (300 if n == 17 else 90))[None, :, None]
        if n == 17:
            # Tiene paisaje: sigue a los lados, borroso y apagándose.
            lejos = im.resize((64, 36), Image.Resampling.BOX).filter(ImageFilter.GaussianBlur(4))
            img[:] = np.asarray(lejos.resize((ANCHO, ALTO), Image.Resampling.BICUBIC), np.float32) / 255
            img *= suave(1.15 - np.abs(np.arange(ANCHO) - x - im.width / 2) / 1500)[None, :, None] * 0.8
        img[:, x:x + im.width] = a[:ALTO] * funde + img[:, x:x + im.width] * (1 - funde)
    else:
        x, y = (im.width - ANCHO) // 2, (im.height - ALTO) // 2
        img = np.asarray(im.crop((x, y, x + ANCHO, y + ALTO)), np.float32) / 255
    if n not in (2, 4, 14, 17):
        # El negro sucio del JPEG, a negro.
        img = img * suave((img.mean(-1, keepdims=True) - 0.012) / 0.05)
    chica = Image.fromarray((img * 255).astype(np.uint8)).resize((W, H), Image.Resampling.BOX)
    return img, np.asarray(chica, np.float32) / 255


# ---------------------------------------------------------- herramientas

# Cuánta luz se suma (brillos, niebla) en cada fondo; los que ya son claros
# se quemarían con la medida general.
LUZ = {7: (0.14, 0.45), 8: (0.14, 0.40), 9: (0.12, 0.35), 11: (0.75, 0.34), 12: (0.55, 0.36), 17: (0.24, 0.30), 18: (0.55, 0.42)}
LUZ_GENERAL = (0.42, 0.36)


class Aire(Escena):
    """Una escena con la luz sumada a la medida de su fondo, la niebla sin
    bordes duros y las motas algo mayores."""

    def __init__(self, img, n):
        super().__init__(img)
        self.brillo, self.niebla = LUZ.get(n, LUZ_GENERAL)

    def brillar(self, donde, color, *a, **k):
        return super().brillar(donde, [c * self.brillo for c in color], *a, **k)

    def humo(self, donde, color, escala, vx, vy, tuerce=1.2, umbral=0.42, blandura=0.4):
        return super().humo(donde, [c * self.niebla for c in color], escala, vx, vy, tuerce, umbral - 0.12, blandura + 0.32)

    def motas(self, cuantas, zona, color, radio, *a, **k):
        return super().motas(cuantas, zona, color, [r * 1.35 for r in radio], *a, **k)


def v(k):
    """Vueltas por segundo que cierran justas en un bucle de 12 s."""
    return k / 12


def nube(semilla, beta=1.4):
    return nubes(1, H, W, beta, 1, semilla)[0]


def a_su_aire(semilla):
    return np.random.default_rng(semilla).random((H // 3, W // 3)).astype(np.float32)


def astros(chica):
    """Los puntos sueltos del cielo, para que parpadeen."""
    luz = chica.mean(-1)
    return suave(ndi.maximum_filter(luz - ndi.median_filter(luz, 9), 3) * 8 - 0.3)


def negro(chica, s=4, k=4):
    return suave(1 - ndi.gaussian_filter(chica.mean(-1), s) * k)


def halo(a, cerca=8, lejos=28):
    return (ndi.gaussian_filter(a, cerca) * 0.6 + ndi.gaussian_filter(a, lejos) * 1.4).clip(0, 1)


def caja(x0, y0, x1, y1, borde=30):
    return (suave((X - x0) / borde + 0.5) * suave((x1 - X) / borde + 0.5)
            * suave((Y - y0) / borde + 0.5) * suave((y1 - Y) / borde + 0.5))


def giro(cx, cy, aspecto=1.0):
    a, b = X - cx, (Y - cy) * aspecto
    r = np.hypot(a, b) + 1e-3
    return r, b / r, -a / r, np.arctan2(b, a)


# --------------------------------------------------------------- fondos
# En las figuras se mueven el pelo, las alas, la ropa suelta, la luz y el
# aire; caras y cuerpos se quedan quietos.


def fondo_2(e, c):
    izq, der = suave((225 - X) / 190), suave((X - 600) / 170)
    alas = np.maximum(izq, der) * suave((430 - Y) / 60)
    e.mecer(alas, 2.5 * U, 10 * U, v(2), np.abs(X - 410) / 900 + Y / 1500)
    e.mecer(alas, 1.5 * U, 3.5 * U, v(5), X / 190 + Y / 260, 0.3)
    pelo = np.maximum(caja(215, 60, 300, 300, 50), caja(462, 180, 520, 330, 40))
    e.mecer(pelo, 6 * U, 1.5 * U, v(3), -Y / 190 + X / 300)
    luna = elipse(H, W, 285, 110, 262, 190, 0.08) * suave((c[..., 0] - c[..., 1] - 0.25) * 5)
    e.latir(luna, 0.16, v(2))
    e.brillar(halo(luna, 6, 20) * 0.5, (34, 4, 4), 0.7, v(2), None, 0.1)
    tinta = caja(0, 330, 800, 470, 60) * (1 - caja(150, 320, 620, 470, 40))
    e.mecer(tinta, 2 * U, 5 * U, v(2), nube(21) * 2)
    e.motas(46, (-0.05, 0.05, 1.05, 1.05), (72, 14, 10), (1.4, 4.2), (16, 62), 30, 14, 9, 2)
    e.motas(26, (-0.05, 0.0, 1.05, 1.0), (30, 29, 28), (2, 6), (-26, -8), 40, 18, 11, 3)


def fondo_3(e, c):
    luz = c.mean(-1)
    for x, k in ((490, 1), (622, -1)):
        cola = caja(x - 34, 120, x + 30, 440, 26) * suave((Y - 110) / 230)
        e.mecer(cola, 7.5 * U, 1.2 * U, v(2), -Y / 330 + 0.1 * k)
        e.mecer(cola, 2.5 * U, 0.6 * U, v(5), -Y / 120 + X / 200, 0.3)
    fuera = negro(c, 4, 5)
    e.brillar(halo(luz, 10, 34) * fuera, (30, 30, 34), 0.6, v(2))
    e.humo(fuera * (0.35 + 0.65 * suave((Y - 60) / 260)), (24, 24, 28), 2.2, 0.05, -0.12, 1.6, 0.42, 0.42)
    e.barrer(suave(luz * 3 - 0.8) * suave((Y - 60) / 30), (Y / H * 0.8 + X / W * 0.2).clip(0, 1), 0.35, 0.10, v(2))
    e.motas(64, (-0.05, 0.05, 1.05, 1.1), (66, 66, 72), (1.2, 3.8), (14, 62), 28, 8, 9, 4, fuera * 0.9 + 0.1)


def fondo_4(e, c):
    cabeza = np.maximum(elipse(H, W, 415, 290, 158, 180, 0.10), caja(110, 128, 310, 470, 26))
    cabeza = np.maximum(cabeza, caja(480, 150, 575, 470, 24))
    palo = suave((26 - np.abs(X - (118 - (Y - 190) * 0.26))) / 12) * suave((Y - 170) / 20)
    cielo = (1 - cabeza) * (1 - palo) * suave(1 - (Y - 300) / 60 * suave((X - 540) / 40))
    e.fluir(cielo, cielo * -0.10, 58 * U, v(1))
    e.manchas(cielo, 0.22, 1.4, 0.06, 0.0)
    izq = caja(205, 140, 292, 270, 30) * suave((262 - X) / 40 + 0.4)
    e.mecer(izq, 4 * U, 3 * U, v(2), Y / 300)
    bajas = np.maximum(caja(120, 330, 268, 470, 36), caja(516, 165, 572, 420, 24) * suave((Y - 160) / 170))
    e.mecer(bajas, 8 * U, 1.4 * U, v(2), -Y / 360 + X / 900)
    e.mecer(bajas, 2.4 * U, 0.6 * U, v(5), -Y / 130, 0.3)
    e.brillar(sum(np.exp(-(((X - x) / 9) ** 2 + ((Y - y) / 9) ** 2)) for x, y in ((350, 286), (458, 316))), (26, 28, 40), 0.9, v(3))
    e.brillar(suave((X - 420) / 380) * suave((Y - 250) / 200) * (1 - cabeza), (26, 13, 6), 0.6, v(1))
    e.motas(52, (-0.1, 0.0, 1.05, 1.05), (70, 58, 52), (1.4, 4.2), (4, 34), 26, 34, 9, 5, (1 - cabeza) * 0.85 + 0.15)


def _fibras(e, c, centro, ojo, semilla):
    """Figura hecha de hilos: tiemblan y se deshacen en humo."""
    luz = c.mean(-1)
    cx, cy, alto = centro
    figura = suave(ndi.gaussian_filter(luz, 5) * 9)
    borde = figura * suave((np.abs(X - cx) - alto * 0.09) / (alto * 0.16))
    bajo = suave((Y - cy) / alto)
    e.mecer(borde * 0.7 + figura * bajo * 0.6, 5 * U, 2.5 * U, v(3), nube(semilla) * 2 - Y / 260)
    e.mecer(borde, 2.4 * U, 2.4 * U, v(7), nube(semilla + 1, 1.0) * 3, 0.3)
    e.manchas(figura, 0.55, 3, 0.10, -0.16)
    e.brillar(halo(luz, 8, 26) * (1 - figura * 0.6), (26, 27, 30), 0.55, v(2))
    aire = negro(c, 3, 5)
    e.humo(aire * halo(figura, 30, 80), (32, 33, 36), 3.0, -0.10, -0.24, 1.9, 0.40, 0.4)
    e.humo(aire * (0.3 + 0.7 * suave((X - 120) / 500)), (15, 15, 18), 1.6, -0.06, -0.07, 1.6, 0.44, 0.42)
    if ojo:
        e.brillar(np.exp(-(((X - ojo[0]) / 9) ** 2 + ((Y - ojo[1]) / 6) ** 2)), (70, 6, 4), 0.8, v(3))
    e.motas(80, (0.25, 0.1, 1.05, 1.1), (60, 60, 64), (1.1, 3.4), (18, 74), 26, -26, 8, semilla + 2, aire * 0.9 + 0.1)


def fondo_5(e, c):
    _fibras(e, c, (712, 250, 320), (702, 156), 51)


def fondo_13(e, c):
    _fibras(e, c, (755, 320, 230), (757, 234), 131)


def fondo_6(e, c):
    luz = c.mean(-1)
    libre = suave((X + 30) / 560)
    rama = 0.25 + 0.75 * libre
    e.mecer(rama, 4.5 * U, 8 * U, v(1), X / 1300 + Y / 1700)
    e.mecer(rama, 3 * U, 4 * U, v(3), X / 420 + nube(61) * 0.8, 0.3)
    e.mecer(suave(ndi.gaussian_filter(luz, 4) * 4), 1.4 * U, 1.6 * U, v(7), nube(62, 1.0) * 4, 0.2)
    e.manchas(suave(luz * 3), 0.42, 1.6, 0.10, 0.03)
    e.humo(negro(c, 6, 4) * suave((X - 250) / 300), (17, 18, 23), 1.7, 0.08, -0.02, 1.5, 0.44, 0.42)
    # Pétalos que caen con el viento.
    e.motas(80, (-0.25, -0.15, 0.95, 0.85), (76, 74, 76), (1.8, 4.6), (-86, -34), 34, 62, 9, 63)
    e.motas(16, (-0.25, -0.15, 0.95, 0.85), (40, 39, 41), (6, 11), (-110, -60), 40, 88, 8, 64)


def fondo_7(e, c):
    luz = c.mean(-1)
    centro = 395 - (X - 100) * 0.62
    banda = suave(ndi.gaussian_filter(luz, 12) * 5) * suave(1.25 - np.abs(Y - centro) / 120)
    e.fluir(banda * 0.85, banda * -0.53, 34 * U, v(1))
    e.manchas(banda, 0.60, 2.2, 0.09, -0.055)
    e.humo(banda, (30, 30, 34), 2.6, 0.10, -0.06, 1.8, 0.44, 0.36)
    estrellas = astros(c) * (1 - banda * 0.7)
    e.latir(estrellas, 0.85, v(3), a_su_aire(71))
    e.latir(estrellas, 0.5, v(5), a_su_aire(72))
    e.motas(70, (-0.05, -0.05, 1.05, 1.05), (74, 74, 78), (1.1, 3.0), (-6, 8), 8, 10, 7, 73)
    e.brillar(halo(luz * banda, 14, 50), (20, 20, 25), 0.6, v(1))


def fondo_8(e, c):
    r, tx, ty, ang = giro(410, 236)
    linea = 330 - (X - 330) * 0.52
    arriba = suave((linea - 8 - Y) / 24) * suave((r - 108) / 14) * suave((270 - r) / 70)
    disco = suave((Y - linea + 22) / 30) * suave((linea + 125 - Y) / 70)
    fuera = suave((r - 106) / 12)
    d = disco * fuera * (1 - arriba)
    e.fluir((tx * arriba + d * 0.88).clip(-1, 1), (ty * arriba - d * 0.46).clip(-1, 1), 62 * U, v(3))
    e.manchas((arriba + d).clip(0, 1), 0.45, 3.2, 0.24, -0.10)
    e.latir(arriba, 0.20, v(3), ang / TAU * 3 + r / 240)
    luz = c.mean(-1) * suave((r - 100) / 10)
    e.brillar(halo(suave(luz * 2.2 - 0.9), 8, 30) * fuera, (34, 34, 36), 0.6, v(2))
    lejos = (1 - (arriba + d).clip(0, 1)) * fuera
    e.humo(lejos, (18, 19, 19), 1.9, 0.09, -0.03, 1.7, 0.44, 0.4)
    e.latir(astros(c) * lejos, 0.8, v(4), a_su_aire(81))
    e.motas(56, (-0.05, 0.0, 1.05, 1.0), (72, 72, 72), (1.1, 3.2), (6, 36), 18, 30, 7, 82, fuera)


def fondo_9(e, c):
    r, tx, ty, ang = giro(392, 205)
    linea = 262 - (X - 300) * 0.42 + 26
    arriba = suave((linea - 34 - Y) / 24) * suave((r - 88) / 12) * suave((205 - r) / 60)
    disco = suave((Y - linea + 38) / 26) * suave((linea + 84 - Y) / 40)
    fuera = suave((r - 84) / 10)
    d = disco * (1 - arriba) * np.maximum(fuera, suave((Y - linea + 10) / 12))
    e.fluir((tx * arriba + d * 0.92).clip(-1, 1), (ty * arriba - d * 0.39).clip(-1, 1), 70 * U, v(3))
    e.manchas((arriba + d).clip(0, 1), 0.42, 3.0, 0.26, -0.10)
    e.latir(arriba, 0.22, v(3), ang / TAU * 3 + r / 220)
    gas = (1 - (arriba + d).clip(0, 1)) * fuera
    e.mecer(gas, 5 * U, 5 * U, v(1), nube(91) * 2, 0.25)
    e.latir(gas, 0.24, v(2), nube(92) * 2)
    e.humo(gas, (26, 24, 24), 2.0, 0.08, -0.05, 1.9, 0.44, 0.38)
    luz = suave(c.mean(-1) * 2 - 0.9) * fuera
    e.brillar(halo(luz, 8, 26) * fuera, (30, 28, 27), 0.6, v(2))
    e.motas(60, (-0.05, 0.0, 1.05, 1.0), (76, 70, 64), (1.1, 3.4), (6, 40), 20, 34, 7, 93, fuera)


def fondo_10(e, c):
    luz = c.mean(-1)
    cara = caja(95, 190, 610, 350, 60) * suave((luz - 0.3) * 3)
    fuera = 1 - ndi.gaussian_filter(cara, 6).clip(0, 1)
    e.mecer(fuera, 3.2 * U, 4 * U, v(5), nube(101, 1.1) * 2.5 + X / 420)
    e.mecer(fuera, 1.8 * U, 2.4 * U, v(8), nube(102, 1.0) * 3.5 + X / 260, 0.3)
    pelo = caja(100, 175, 440, 270, 24) * suave((262 - (Y + (X - 100) * 0.16)) / 40)
    e.mecer(pelo, 3 * U, 0.8 * U, v(2), X / 240)
    for i, (x, y) in enumerate(((216, 292), (530, 238))):
        iris = elipse(H, W, x, y, 34, 24, 0.4)
        e.latir(iris, 0.20, v(3), None, i * 0.1)
        e.brillar(np.exp(-(((X - x) / 16) ** 2 + ((Y - y) / 12) ** 2)), (22, 34, 46), 0.9, v(3), None, i * 0.1)
    claro = suave((luz - 0.55) * 3)
    aire = negro(c, 2, 2.6)
    e.humo(halo(claro, 16, 44) * aire, (34, 34, 38), 3.0, 0.16, -0.20, 1.7, 0.40, 0.4)
    e.barrer(halo(claro, 6, 20) * fuera, ((X + 0.3 * (H - Y)) / 940).clip(0, 1), 1.0, 0.13, v(2), (44, 44, 48))
    e.motas(56, (0.0, 0.05, 1.05, 1.0), (72, 72, 76), (1.2, 3.4), (12, 56), 24, 30, 7, 103, aire * 0.9)


def fondo_11(e, c):
    rojo = suave((c[..., 0] - c[..., 1] - 0.12) * 6)
    alta = suave((168 - Y) / 60) * suave((Y + 60) / 110)
    baja = suave((Y - 236) / 40) * (1 - suave((Y - 330) / 130) * 0.8)
    e.mecer(alta, 3.0 * U, 7 * U, v(1), X / 1800, 0.25)
    e.mecer(baja, 2.6 * U, 7 * U, v(1), None, 0.75)
    dedos = np.maximum(caja(500, 90, 605, 165, 20), caja(505, 245, 605, 320, 20))
    e.mecer(dedos, 2.4 * U, 1.6 * U, v(3), X / 170)
    e.latir(rojo, 0.45, v(3))
    e.brillar(halo(rojo, 9, 34), (70, 8, 5), 0.6, v(3))
    e.brillar(halo(rojo, 40, 90), (26, 3, 2), 0.7, v(3))
    aire = negro(c, 4, 4)
    e.humo(aire, (17, 15, 16), 1.8, 0.05, -0.11, 1.7, 0.44, 0.42)
    e.humo(aire * halo(rojo, 50, 90), (40, 8, 6), 3.0, 0.03, -0.20, 1.8, 0.42, 0.4)
    e.motas(46, (0.5, 0.2, 0.9, 0.8), (76, 18, 8), (1.2, 3.4), (24, 84), 30, 6, 7, 111)
    e.motas(44, (-0.05, 0.05, 1.05, 1.1), (54, 52, 52), (1.1, 3.2), (12, 54), 26, 8, 9, 112, aire * 0.9)


def fondo_12(e, c):
    r, _, _, ang = giro(549, 319)
    rojo = suave((c[..., 0] - c[..., 1] - 0.10) * 6)
    e.latir(rojo, 0.60, v(3), ang / TAU * 2)
    e.latir(rojo, 0.35, -v(5), ang / TAU * 3 + r / 160)
    e.brillar(halo(rojo, 6, 22), (54, 5, 4), 0.55, v(3), ang / TAU * 2)
    e.brillar(halo(rojo, 40, 80), (22, 2, 2), 0.7, v(2))
    tela = np.maximum(caja(478, 330, 545, 470, 26), caja(548, 300, 630, 470, 26)) * suave((Y - 300) / 130)
    e.mecer(tela, 6 * U, 1.0 * U, v(2), -Y / 280 + X / 260)
    e.mecer(tela, 2.2 * U, 0.6 * U, v(5), -Y / 110 + X / 120, 0.3)
    e.mecer(caja(518, 265, 542, 325, 10) * suave((Y - 262) / 50), 5 * U, 0.4 * U, v(3), None)
    aire = negro(c, 4, 4)
    e.humo(aire * (0.3 + 0.7 * suave((Y - 120) / 260)), (22, 10, 11), 1.9, 0.05, -0.12, 1.7, 0.43, 0.42)
    e.motas(70, (0.35, 0.3, 1.0, 1.1), (74, 14, 8), (1.2, 3.6), (22, 84), 30, 6, 8, 121, aire * 0.85 + 0.15)


def fondo_14(e, c):
    luz = c.mean(-1)
    # La onda recorre el cuerpo; las patas van detrás, más rápidas.
    lomo = suave(ndi.gaussian_filter(suave(luz * 3 - 0.8), 9) * 3.2 - 0.9)
    todo = np.ones((H, W), np.float32)
    e.mecer(todo, 6 * U, 7 * U, v(2), X / 420 + Y / 520)
    patas = 1 - lomo * 0.85
    e.mecer(patas, 6 * U, 4 * U, v(6), X / 120 + Y / 150, 0.25)
    e.latir(suave(luz * 3 - 0.8), 0.20, v(3), X / 300 + Y / 380)
    e.humo(negro(c, 5, 2.2), (15, 15, 16), 2.0, 0.07, -0.06, 1.7, 0.43, 0.42)
    e.barrer(suave(luz * 3 - 0.8), (X / W).clip(0, 1), 0.45, 0.12, v(2))
    e.motas(46, (-0.05, 0.0, 1.05, 1.1), (50, 50, 52), (1.2, 3.8), (8, 44), 26, 12, 9, 141)


def fondo_15(e, c):
    figura = elipse(H, W, 625, 340, 62, 122, 0.12)
    cielo = 1 - figura
    puntos = astros(c) * cielo
    e.latir(puntos, 0.9, v(3), a_su_aire(151))
    e.latir(puntos, 0.6, v(5), a_su_aire(152))
    e.mecer(cielo, 6 * U, 5 * U, v(1), X / 900 + Y / 700)
    e.mecer(caja(574, 262, 592, 312, 12) * suave((Y - 255) / 45), 3 * U, 0.4 * U, v(2), -Y / 200)
    e.humo(cielo, (15, 13, 20), 1.5, 0.05, -0.04, 1.7, 0.45, 0.42)
    e.motas(120, (-0.05, -0.05, 1.05, 1.05), (72, 70, 80), (1.0, 2.8), (4, 30), 16, 8, 8, 153, cielo)
    e.motas(10, (0.0, 0.0, 0.7, 1.0), (30, 27, 40), (6, 13), (2, 14), 30, 6, 11, 154, cielo)


def fondo_16(e, c):
    luz = c.mean(-1)
    cara = elipse(H, W, 568, 190, 42, 40, 0.3)
    pelo = elipse(H, W, 566, 150, 125, 80, 0.12) * suave((235 - Y) / 40) * (1 - cara)
    lejos = suave((np.hypot(X - 568, Y - 185) - 40) / 80)
    e.mecer(pelo * lejos, 5 * U, 5 * U, v(3), X / 300 + Y / 200)
    e.mecer(pelo * lejos, 2 * U, 2.6 * U, v(7), X / 90 + Y / 130, 0.3)
    figura = suave(ndi.gaussian_filter(luz, 5) * 7)
    aura = halo(figura, 10, 30) * (1 - figura * 0.9)
    e.brillar(aura, (46, 48, 54), 0.55, v(4), nube(161) * 1.5)
    e.humo(halo(figura, 26, 60) * negro(c, 3, 4), (44, 46, 52), 3.4, 0.02, -0.46, 1.8, 0.40, 0.38)
    e.humo(negro(c, 3, 4) * 0.8, (13, 13, 16), 1.6, 0.04, -0.12, 1.5, 0.44, 0.42)
    e.barrer(figura * suave(luz * 2), (1 - Y / H), 0.40, 0.10, v(3))
    e.motas(84, (0.45, 0.2, 0.95, 1.15), (76, 76, 80), (1.1, 3.4), (50, 170), 18, 0, 5, 162, negro(c, 3, 4) * 0.8 + 0.2)


def fondo_17(e, c):
    figura = elipse(H, W, 467, 240, 32, 70, 0.2)
    aire = 1 - figura
    columna = np.exp(-((X - 467) / 34) ** 2) * suave((205 - Y) / 40) * suave((Y + 10) / 60)
    e.fluir(columna * 0, -columna, 64 * U, v(5))
    e.brillar(np.exp(-((X - 467) / 46) ** 2) * suave((250 - Y) / 90) * suave(Y / 120), (30, 36, 44), 0.6, v(4))
    e.brillar(np.exp(-(((X - 467) / 44) ** 2 + ((Y - 185) / 34) ** 2)), (40, 46, 54), 0.6, v(5))
    rocas = caja(355, 225, 585, 355, 40) * aire
    e.mecer(rocas, 4 * U, 11 * U, v(1), nube(171) * 2.4, 0.2)
    suelo = suave((Y - 290) / 90)
    e.fluir(suelo * aire * 0.95, suelo * aire * 0.18, 60 * U, v(2))
    e.humo(aire * (0.4 + 0.6 * suave((Y - 120) / 220)), (30, 35, 42), 1.6, 0.13, -0.03, 1.8, 0.40, 0.42)
    e.humo(aire * suave((Y - 220) / 150), (34, 40, 48), 2.8, 0.26, -0.05, 1.6, 0.44, 0.38)
    aro = suave((9 - np.abs(np.hypot(X - 467, Y - 215) - 178)) / 9) * suave(c.mean(-1) * 4 - 0.6)
    e.barrer(aro, (np.arctan2(Y - 215, X - 467) / TAU + 0.5).clip(0, 1), 1.0, 0.12, v(2), (54, 60, 68))
    e.motas(74, (0.0, 0.2, 1.0, 1.15), (64, 72, 82), (1.2, 3.8), (36, 130), 24, 14, 6, 172, aire)


def fondo_18(e, c):
    luz = c.mean(-1)
    venas = suave(luz * 2.4 - 0.9)
    e.latir(venas, 0.32, v(5), nube(181) * 2)
    e.latir(venas, 0.24, v(8), nube(182, 1.0) * 3)
    e.barrer(venas, (1 - Y / H), 0.9, 0.10, v(4), (30, 40, 70))
    lejos = suave((np.hypot(X - 575, Y - 125) - 45) / 80)
    pelo = elipse(H, W, 565, 55, 95, 75, 0.15) * lejos
    e.mecer(pelo, 5 * U, 5 * U, v(3), X / 300 + Y / 180)
    e.mecer(pelo, 2 * U, 2.6 * U, v(8), X / 80 + Y / 120, 0.3)
    e.mecer(caja(600, 320, 660, 375, 14), 4 * U, 3 * U, v(3), X / 160)
    figura = suave(ndi.gaussian_filter(luz, 5) * 6)
    aire = negro(c, 3, 4)
    e.brillar(halo(venas, 10, 36), (16, 24, 60), 0.55, v(5), nube(183) * 1.5)
    e.humo(halo(figura, 26, 60) * aire, (20, 32, 76), 3.4, 0.02, -0.48, 1.8, 0.40, 0.38)
    e.humo(aire * 0.8, (5, 7, 17), 1.6, 0.04, -0.12, 1.5, 0.44, 0.42)
    e.motas(92, (0.42, 0.15, 0.95, 1.15), (40, 56, 76), (1.1, 3.6), (56, 190), 20, 0, 5, 184, aire * 0.8 + 0.2)


def volcar(e, ruta):
    """La escena sin comprimir, para exporta_escena."""
    h, w, _ = e.img.shape
    mw, mh = e.tam
    ruta.write_bytes(struct.pack("<7I", w, h, 0, len(e.mapas), len(e.efectos), mw, mh)
                     + b"".join(e.efectos) + b"".join(m.tobytes() for m in e.mapas) + e.img.tobytes())


def escena(origen, n):
    """La escena del fondo `n` y su imagen a 800x450."""
    img, chica = abre(origen, n)
    e = Aire(img, n)
    globals()[f"fondo_{n}"](e, chica)
    return e, chica


def generar(origen, salida, solo=()):
    salida.mkdir(parents=True, exist_ok=True)
    for n in ENCUADRE:
        if solo and n not in solo:
            continue
        e, _ = escena(origen, n)
        e.escribir(salida / f"fondo-{n}.bucle", 88)
        volcar(e, salida / f"fondo-{n}.crudo")


if __name__ == "__main__":
    generar(Path(sys.argv[1]), Path(sys.argv[2]), {int(n) for n in sys.argv[3:]})
