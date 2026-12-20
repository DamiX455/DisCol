"""Crea fondos vivos nítidos: una imagen fija de hasta 2560×1440 y cómo se
mueve cada zona. DisCol calcula el movimiento mientras lo pinta, así que es
igual de suave a 15 que a 60 pasos por segundo y el archivo ocupa lo que una
foto. Formato y límites: crates/app/src/animated_bg/escena.rs; cada efecto:
crates/pixels/src/scene.rs.

Las zonas son arreglos de 0 a 1 de cualquier tamaño con la forma de la imagen.
Distancias en píxeles de una imagen de 1080 de alto, tiempos en segundos (o
vueltas por segundo) y colores en niveles de 0 a 76, lo más claro que deja el
oscurecido por defecto.
"""
import io
import struct
from pathlib import Path

import numpy as np
from PIL import Image

MAGIC = b"DCBUCLE2"
MAX_PIXELS, MAX_LADO, MAX_MAPA, MAX_EFECTOS, MAX_MAPAS = 2560 * 1440, 4096, 384, 24, 24
TIRA = 64
FLUJO, VAIVEN, PULSO, MANCHAS, BRILLO, HUMO, MOTAS, BARRIDO = range(1, 9)


def grises(a):
    b = io.BytesIO()
    Image.fromarray(a, "L").save(b, "PNG", optimize=True)
    return b.getvalue()


class Escena:
    def __init__(self, img):
        """`img`: arreglo (alto, ancho, 3) de 0 a 1."""
        ruido = np.random.default_rng(1).random(img.shape[:2], np.float32)[..., None]
        self.img = (np.clip(img, 0, 1) * 255 + ruido * 0.98).clip(0, 255).astype(np.uint8)
        h, w, _ = img.shape
        k = min(320 / w, 320 / h)
        self.tam = (round(w * k), round(h * k))
        self.mapas, self.efectos = [], []

    def _mapa(self, a, clase="luz"):
        a = np.broadcast_to(np.asarray(a, np.float32), np.shape(a) if np.ndim(a) == 2 else self.tam[::-1])
        if clase == "fase":
            # Una vuelta es un círculo: se reduce como tal.
            lee = [np.asarray(Image.fromarray(f(2 * np.pi * a).astype(np.float32)).resize(self.tam, Image.Resampling.BOX)) for f in (np.sin, np.cos)]
            m = np.round(np.arctan2(*lee) / (2 * np.pi) * 256).astype(int) % 256
        else:
            a = np.asarray(Image.fromarray(a.astype(np.float32)).resize(self.tam, Image.Resampling.BOX))
            m = np.round(a * 127 + 128 if clase == "vector" else a * 255)
        m = m.clip(1 if clase == "vector" else 0, 255).astype(np.uint8)
        for i, otro in enumerate(self.mapas):
            if np.array_equal(m, otro):
                return i + 1
        self.mapas.append(m)
        return len(self.mapas)

    def _efecto(self, tipo, a, b, p, *v):
        self.efectos.append(struct.pack("<4B16f", tipo, a, b, p, *v, *[0.0] * (16 - len(v))))
        return self

    def fluir(self, vx, vy, lejos, veces):
        """Corriente continua: avanza `lejos`·(vx, vy) en cada vuelta."""
        return self._efecto(FLUJO, self._mapa(vx, "vector"), self._mapa(vy, "vector"), 0, lejos, veces)

    def mecer(self, donde, dx, dy, veces, fase=None, desfase=0.25):
        p = 0 if fase is None else self._mapa(fase, "fase")
        return self._efecto(VAIVEN, self._mapa(donde), 0, p, dx, dy, veces, desfase, 1)

    def latir(self, donde, fuerza, veces, fase=None, desde=0.0):
        p = 0 if fase is None else self._mapa(fase, "fase")
        return self._efecto(PULSO, self._mapa(donde), 0, p, fuerza, 0, veces, desde, 1)

    def manchas(self, donde, fuerza, escala, vx, vy):
        """Luz desigual que se desplaza: `escala` manchas por alto."""
        return self._efecto(MANCHAS, self._mapa(donde), 0, 0, fuerza, escala, vx, vy)

    def brillar(self, donde, color, vaiven=0.0, veces=0.0, fase=None, desde=0.0):
        """Suma luz de un color, que va y viene."""
        p = 0 if fase is None else self._mapa(fase, "fase")
        return self._efecto(BRILLO, self._mapa(donde), 0, p, vaiven, 0, veces, desde, 1, *color)

    def humo(self, donde, color, escala, vx, vy, tuerce=1.2, umbral=0.42, blandura=0.4):
        return self._efecto(HUMO, self._mapa(donde), 0, 0, 1, escala, vx, vy, tuerce, *color, umbral, blandura)

    def motas(self, cuantas, zona, color, radio, sube, vaiven=10, viento=0, vida=8, semilla=1, donde=None):
        """Polvo, chispas o ceniza. `zona`: x0, y0, x1, y1 de 0 a 1."""
        a = 0 if donde is None else self._mapa(donde)
        # El halo se apaga hacia fuera: a la vista parece de la mitad.
        radio = [r * 1.9 for r in radio]
        return self._efecto(MOTAS, a, 0, 0, cuantas, *zona, *color, *radio, *sube, vaiven, viento, vida, semilla)

    def barrer(self, donde, camino, fuerza, ancho, veces, color=(0, 0, 0)):
        """Un brillo que recorre `camino` de 0 a 1."""
        return self._efecto(BARRIDO, self._mapa(donde), 0, self._mapa(camino), fuerza, ancho, veces, 0, 0, *color)

    def escribir(self, salida, calidad=90):
        h, w, _ = self.img.shape
        gris = bool((np.ptp(self.img.astype(int), -1) < 3).all())
        modo = "L" if gris else "RGB"
        im = Image.fromarray(self.img).convert(modo)
        tiras = []
        for y in range(0, h, TIRA):
            b = io.BytesIO()
            im.crop((0, y, w, min(y + TIRA, h))).save(b, "JPEG", quality=calidad, subsampling=2, optimize=True)
            tiras.append(b.getvalue())
        mapas = grises(np.concatenate(self.mapas)) if self.mapas else b""
        mw, mh = self.tam if self.mapas else (0, 0)
        if (w * h > MAX_PIXELS or max(w, h) > MAX_LADO or max(mw, mh) > MAX_MAPA
                or len(self.efectos) > MAX_EFECTOS or len(self.mapas) > MAX_MAPAS):
            raise SystemExit("La escena supera los límites de DisCol.")
        datos = (MAGIC + struct.pack("<HHHBBBBHHI", w, h, TIRA, gris, len(self.mapas), len(self.efectos), 0, mw, mh, len(mapas))
                 + struct.pack(f"<{len(tiras)}I", *map(len, tiras)) + b"".join(self.efectos) + mapas + b"".join(tiras))
        Path(salida).write_bytes(datos)
        print(f"{Path(salida).name}: {w}x{h}{' gris' if gris else ''}, {len(self.efectos)} efectos, {len(self.mapas)} mapas "
              f"({len(mapas) // 1024} KB), {len(datos) / 1024:.0f} KB")


def leer_imagen(ruta):
    """La imagen fija de una escena."""
    b = Path(ruta).read_bytes()
    assert b[:8] == MAGIC, "no es una escena"
    w, h, tira, gris, _, efectos, _, _, _, largo = struct.unpack_from("<HHHBBBBHHI", b, 8)
    n = -(-h // tira)
    largos = struct.unpack_from(f"<{n}I", b, 26)
    at = 26 + n * 4 + efectos * 68 + largo
    im = Image.new("RGB", (w, h))
    for i, l in enumerate(largos):
        im.paste(Image.open(io.BytesIO(b[at:at + l])), (0, i * tira))
        at += l
    return im
