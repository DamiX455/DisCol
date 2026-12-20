"""Crea y revisa fondos vivos (`.bucle`) de DisCol.

  python tools/bucles.py imagen foto.png salida.bucle --efecto respirar humo
  python tools/bucles.py video clip.mp4 salida.bucle --desde 2 --segundos 8
  python tools/bucles.py propios crates/app/res/fondos
  python tools/bucles.py hoja salida.bucle hoja.png

Copia el resultado en la carpeta `fondos` de los datos de DisCol, o
elígelo en Ajustes > Temas > «Elegir archivo…».

`imagen` y `propios` hacen escenas (escenas.py): una imagen nítida y su
movimiento, calculado por DisCol. Es lo más suave y lo que menos cuesta: mejor
que un vídeo siempre que se pueda. Una imagen más pequeña que la pantalla gana
si antes se amplía con una herramienta de superresolución.

Formato de los vídeos (enteros en little endian):
  8 bytes «DCBUCLE1» · u16 ancho · u16 alto · u16 fotogramas · u8 fps · u8 0
  (fotogramas + 1) × u32: dónde empieza cada fotograma; el último es el
  tamaño del archivo · los fotogramas, cada uno un JPEG RGB completo.
Los límites son los de crates/app/src/animated_bg/bucle.rs.

Necesita numpy, scipy y Pillow; para vídeos, ffmpeg en el PATH.
"""
import argparse
import io
import struct
import subprocess
from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw, ImageOps
from scipy import ndimage as ndi

MAGIC = b"DCBUCLE1"
MAX_PIXELS = 1280 * 720
MAX_SIDE, MAX_FRAMES, MAX_FPS, MAX_JPEG = 1280, 1800, 60, 512 << 10
W, H = 800, 450

# ------------------------------------------------------------- archivo


def escribir(salida, frames, fps, calidad=80):
    """`frames`: arreglos (alto, ancho, 3) de 0 a 1 o en uint8."""
    datos, tam = [], None
    for f in frames:
        if f.dtype != np.uint8:
            # Una trama mínima evita franjas en los degradados oscuros.
            ruido = np.random.default_rng(1).random(f.shape[:2], np.float32)[..., None]
            f = (np.clip(f, 0, 1) * 255 + ruido * 0.9).clip(0, 255).astype(np.uint8)
        if tam not in (None, f.shape):
            raise SystemExit("Todos los fotogramas deben medir lo mismo.")
        tam = f.shape
        b = io.BytesIO()
        Image.fromarray(f, "RGB").save(b, "JPEG", quality=calidad, subsampling=2, optimize=True)
        datos.append(b.getvalue())
    h, w, _ = tam
    if (w * h > MAX_PIXELS or max(w, h) > MAX_SIDE or len(datos) > MAX_FRAMES
            or not 1 <= fps <= MAX_FPS or max(map(len, datos)) > MAX_JPEG):
        raise SystemExit("El bucle supera los límites de DisCol.")
    pos = 16 + 4 * (len(datos) + 1)
    idx = [pos]
    for d in datos:
        idx.append(idx[-1] + len(d))
    Path(salida).write_bytes(MAGIC + struct.pack("<HHHBB", w, h, len(datos), fps, 0)
                             + struct.pack(f"<{len(idx)}I", *idx) + b"".join(datos))
    print(f"{Path(salida).name}: {w}x{h}, {len(datos)} fotogramas a {fps} fps, {idx[-1] / 1024:.0f} KB")


def leer(ruta):
    b = Path(ruta).read_bytes()
    assert b[:8] == MAGIC, "no es un .bucle"
    w, h, n, fps, _ = struct.unpack_from("<HHHBB", b, 8)
    idx = struct.unpack_from(f"<{n + 1}I", b, 16)
    return fps, [np.asarray(Image.open(io.BytesIO(b[a:z]))) for a, z in zip(idx, idx[1:])]


def hoja(ruta, salida, cuantos=4):
    if Path(ruta).read_bytes()[:8] == b"DCBUCLE2":
        from escenas import leer_imagen
        im = leer_imagen(ruta)
        im.thumbnail((1600, 1600))
        im.save(salida)
        print(f"{Path(ruta).name}: escena; el movimiento se ve en DisCol")
        return
    fps, fr = leer(ruta)
    elegidos = [fr[i * len(fr) // cuantos] for i in range(cuantos)]
    h, w, _ = fr[0].shape
    out = Image.new("RGB", (w * 2 + 6, (h + 6) * ((cuantos + 1) // 2)), (60, 60, 60))
    for i, f in enumerate(elegidos):
        out.paste(Image.fromarray(f), ((i % 2) * (w + 6), (i // 2) * (h + 6)))
        ImageDraw.Draw(out).text(((i % 2) * (w + 6) + 8, (i // 2) * (h + 6) + 6),
                                 f"{i * len(fr) / cuantos / fps:.1f} s", fill=(255, 210, 90))
    out.save(salida)
    a = [f.astype(int) for f in fr]
    paso = [float(np.abs(a[i] - a[i - 1]).mean()) for i in range(1, len(a))]
    cierre = float(np.abs(a[0] - a[-1]).mean())
    print(f"{Path(ruta).name}: cambio medio por paso {np.mean(paso):.2f} (máx. {max(paso):.2f}); en el cierre {cierre:.2f}")


# ---------------------------------------------------------- herramientas


def nubes(n, h, w, beta=2.2, vel=1.0, semilla=0, escala=2):
    """Ruido de nubes (n, h, w) de 0 a 1, periódico en tiempo y espacio."""
    hh, ww = max(8, h // escala), max(8, w // escala)
    r = np.random.default_rng(semilla).standard_normal((n, hh, ww)).astype(np.float32)
    f = np.fft.rfftn(r)
    kt = np.fft.fftfreq(n)[:, None, None] * n * 1.6 / vel
    ky = np.fft.fftfreq(hh)[None, :, None] * hh
    kx = np.fft.rfftfreq(ww)[None, None, :] * ww * hh / ww
    k = np.sqrt(kt**2 + ky**2 + kx**2)
    k[0, 0, 0] = 1
    f *= k ** -(beta + 1)
    f[0, 0, 0] = 0
    v = np.fft.irfftn(f, s=r.shape, axes=(0, 1, 2)).astype(np.float32)
    v = (v / v.std() * 0.2 + 0.5).clip(0, 1)
    return np.stack([ndi.zoom(x, (h / hh, w / ww), order=1, mode="grid-wrap", grid_mode=True) for x in v])


def mover(img, dx, dy):
    """La imagen con cada píxel tomado de (x - dx, y - dy)."""
    h, w = img.shape[:2]
    y, x = np.mgrid[0:h, 0:w].astype(np.float32)
    c = [y - dy, x - dx]
    if img.ndim == 2:
        return ndi.map_coordinates(img, c, order=1, mode="nearest")
    return np.stack([ndi.map_coordinates(img[..., k], c, order=1, mode="nearest") for k in range(3)], -1)


def fluir(img, vx, vy, t, ciclos=2):
    """Corriente continua sobre una imagen fija: dos copias que avanzan por
    (vx, vy) y se relevan cuando la otra vuelve a empezar, sin salto."""
    out = 0
    for fase in (0.0, 0.5):
        p = (t * ciclos + fase) % 1
        out = out + mover(img, vx * (p - 0.5), vy * (p - 0.5)) * (1 - abs(2 * p - 1))
    return out


def onda(t, veces=1, fase=0.0):
    return np.sin(2 * np.pi * (veces * t + fase))


def elipse(h, w, cx, cy, rx, ry, borde=0.25):
    """Máscara suave: 1 dentro, 0 fuera."""
    y, x = np.mgrid[0:h, 0:w].astype(np.float32)
    d = np.sqrt(((x - cx) / rx) ** 2 + ((y - cy) / ry) ** 2)
    return suave((1 + borde - d) / (2 * borde))


def suave(x):
    x = np.clip(x, 0, 1)
    return x * x * (3 - 2 * x)


def motas(n, h, w, cuantas, semilla=0, sube=(0.3, 1.0), talla=(0.7, 1.8), vaiven=10):
    """Polvo o chispas: suben y se apagan. Cada una hace un viaje por bucle."""
    g = np.random.default_rng(semilla)
    x0, y0, fase, tam = g.random(cuantas) * w, g.random(cuantas) * h, g.random(cuantas), g.uniform(*talla, cuantas)
    alto, des, luz = g.uniform(*sube, cuantas) * h, g.uniform(-1, 1, cuantas) * vaiven, g.uniform(0.35, 1, cuantas)

    def pinta(t):
        out = np.zeros((h, w), np.float32)
        for i in range(cuantas):
            p = (t + fase[i]) % 1
            x = x0[i] + des[i] * np.sin(2 * np.pi * p + i)
            y = y0[i] - alto[i] * (p - 0.5)
            a = luz[i] * np.sin(np.pi * p) ** 2 * (0.75 + 0.25 * np.sin(6 * np.pi * p + i))
            r = int(tam[i] * 3 + 2)
            ix, iy = int(x), int(y)
            xa, xb, ya, yb = max(ix - r, 0), min(ix + r + 1, w), max(iy - r, 0), min(iy + r + 1, h)
            if xa >= xb or ya >= yb:
                continue
            yy, xx = np.mgrid[ya:yb, xa:xb]
            out[ya:yb, xa:xb] += a * np.exp(-((xx - x) ** 2 + (yy - y) ** 2) / (2 * tam[i] ** 2))
        return out

    return pinta


def estrellas(img, zona, semilla=0):
    """Puntos brillantes ya presentes en `zona`: devuelve t -> ganancia."""
    lum = img.mean(-1)
    punto = np.clip((lum - ndi.median_filter(lum, 9)) * 5 - 0.15, 0, 1) * zona
    et, n = ndi.label(punto > 0.08)
    g = np.random.default_rng(semilla)
    fase, veces = g.random(n + 1), g.integers(1, 4, n + 1)
    masa = ndi.gaussian_filter((et > 0).astype(np.float32), 0.8).clip(0, 1)
    cerca = ndi.distance_transform_edt(et == 0, return_distances=False, return_indices=True)
    et = et[cerca[0], cerca[1]]
    return lambda t: 1 + masa * 0.75 * np.sin(2 * np.pi * (veces[et] * t + fase[et]))


def componer(ruta, w=W, h=H, recorte=None, girar=0, x=0.5):
    """La imagen a w×h. Apaisada: cubre. Vertical: entera, sobre negro."""
    im = ImageOps.exif_transpose(Image.open(ruta)).convert("RGB")
    if girar:
        im = im.rotate(girar, expand=True)
    if recorte:
        im = im.crop(recorte)
    if im.width / im.height > 1.3:
        im = ImageOps.fit(im, (w, h), Image.Resampling.LANCZOS)
    else:
        im = im.resize((round(im.width * h / im.height), h), Image.Resampling.LANCZOS)
        a = np.asarray(im).astype(np.float32)
        lado = np.clip(np.minimum(np.arange(im.width), np.arange(im.width)[::-1]) / 24, 0, 1)
        fondo = Image.new("RGB", (w, h))
        fondo.paste(Image.fromarray((a * suave(lado)[None, :, None]).astype(np.uint8)), (round((w - im.width) * x), 0))
        im = fondo
    return np.asarray(im).astype(np.float32) / 255


# ------------------------------------------------------- imagen y vídeo

EFECTOS = ["respirar", "humo", "polvo", "agua", "estrellas", "vaiven", "brillo"]


def de_imagen(entrada, salida, efectos, girar=0, calidad=90):
    """Efectos generales; `agua` ondula el tercio inferior y `vaiven` mece
    todo muy poco (mejor sin caras en la imagen)."""
    from escenas import Escena
    im = ImageOps.exif_transpose(Image.open(entrada)).rotate(girar, expand=True)
    ancho = min(2560, im.width) if im.width / im.height > 1.3 else 2560
    ancho = max(ancho, 1280)
    img = componer(entrada, ancho, ancho * 9 // 16, girar=girar)
    e = Escena(img)
    h, w = 360, 640
    y, x = np.mgrid[0:h, 0:w].astype(np.float32)
    lum = np.asarray(Image.fromarray(img.mean(-1)).resize((w, h), Image.Resampling.BOX))
    oscuro = suave(1 - ndi.gaussian_filter(lum, 5) * 4)
    todo = np.ones((h, w), np.float32)
    if "vaiven" in efectos:
        e.mecer(todo, 5, 3, 0.125, y / h + x / w * 0.5)
    if "agua" in efectos:
        e.mecer(suave((y / h - 0.62) / 0.12) * y / h, 12, 3, 0.3, np.sqrt((y / h - 0.6).clip(0) + 0.05) * 12 + x / w * 2)
    if "estrellas" in efectos:
        e.latir(todo * oscuro, 0.6, 0.25, np.random.default_rng(7).random((90, 160)).astype(np.float32))
    if "respirar" in efectos:
        e.latir(todo, 0.14, 0.12)
    if "brillo" in efectos:
        e.manchas(todo, 0.6, 2, 0.08, 0.04)
    if "humo" in efectos:
        e.humo(oscuro, (16, 16, 18), 2.4, 0.05, -0.10)
    if "polvo" in efectos:
        e.motas(60, (0, 0, 1, 1), (60, 60, 64), (1.2, 3.4), (5, 30))
    e.escribir(salida, calidad)


def de_video(entrada, salida, desde=0.0, segundos=8.0, fps=30, calidad=80, cruce=1.0, W=1280, H=720):
    """Lee el tramo y `cruce` segundos más: lo que sigue al final se funde
    con el principio, así el cierre no salta."""
    n, k = round(segundos * fps), round(cruce * fps)
    if n + k > MAX_FRAMES:
        raise SystemExit(f"Como mucho {MAX_FRAMES // fps - 1} s a {fps} fps.")
    # Apaisado: cubre. Vertical (ya con su giro aplicado): entero, sobre negro.
    vf = (f"fps={fps},scale=w='if(gt(a,1.3),max({W},{H}*a),{H}*a)':h='if(gt(a,1.3),max({H},{W}/a),{H})':flags=lanczos,"
          f"pad='max(iw,{W})':'max(ih,{H})':(ow-iw)/2:(oh-ih)/2:black,crop={W}:{H},format=rgb24")
    orden = ["ffmpeg", "-v", "error", "-threads", "2", "-ss", str(desde), "-i", str(entrada), "-an", "-vf", vf,
             "-frames:v", str(n + k), "-f", "rawvideo", "-"]
    crudo = subprocess.run(orden, check=True, capture_output=True).stdout
    fr = np.frombuffer(crudo, np.uint8).reshape(-1, H, W, 3)
    if len(fr) < 2:
        raise SystemExit("El vídeo no tiene fotogramas en ese tramo.")
    if len(fr) < n + k:
        k = min(k, len(fr) // 4)
        n = len(fr) - k

    def frame(i):
        if i >= k:
            return fr[i]
        a = suave((i + 1) / (k + 1))
        return (fr[i] * a + fr[n + i] * (1 - a)).astype(np.uint8)

    escribir(salida, (frame(i) for i in range(n)), fps, calidad)


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    s = p.add_subparsers(dest="que", required=True)
    a = s.add_parser("imagen")
    a.add_argument("entrada"), a.add_argument("salida")
    a.add_argument("--efecto", nargs="+", choices=EFECTOS, default=["respirar", "humo", "polvo"])
    a.add_argument("--girar", type=int, default=0, help="grados, en contra del reloj")
    a = s.add_parser("video")
    a.add_argument("entrada"), a.add_argument("salida")
    a.add_argument("--desde", type=float, default=0)
    a.add_argument("--segundos", type=float, default=8)
    a.add_argument("--fps", type=int, default=30)
    a = s.add_parser("propios")
    a.add_argument("carpeta"), a.add_argument("solo", nargs="*")
    a = s.add_parser("hoja")
    a.add_argument("entrada"), a.add_argument("salida")
    o = p.parse_args()
    if o.que == "imagen":
        de_imagen(o.entrada, o.salida, o.efecto, o.girar)
    elif o.que == "video":
        de_video(o.entrada, o.salida, o.desde, o.segundos, o.fps)
    elif o.que == "hoja":
        hoja(o.entrada, o.salida)
    else:
        import bucles_propios
        bucles_propios.todos(Path(o.carpeta), o.solo)


if __name__ == "__main__":
    main()
