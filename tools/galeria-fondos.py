"""Uso: python tools/galeria-fondos.py ORIGEN catalogo-fondos
Después: cargo run --manifest-path tools/firmar/Cargo.toml -- fondos catalogo-fondos
Publicar la carpeta en la raíz de main. No se incorpora al instalador.
"""
import argparse
import hashlib
import json
import re
from pathlib import Path

import bucles
import galeria_escenas
import numpy as np
from PIL import Image, ImageOps
from scipy.ndimage import gaussian_filter1d


def archivo(path, limite):
    size = path.stat().st_size
    if not 0 < size <= limite:
        raise ValueError(f"Tamaño no admitido: {path}")
    with path.open("rb") as stream:
        return dict(bytes=size, sha256=hashlib.file_digest(stream, "sha256").hexdigest())


def fuentes(origen):
    entradas = []
    for ruta in origen.iterdir():
        m = re.fullmatch(r"fondo-([1-9][0-9]*)\.png", ruta.name)
        if m and ruta.is_file():
            entradas.append((int(m[1]), ruta))
    if not entradas:
        raise ValueError("No hay imágenes fondo-N.png.")
    return sorted(entradas)


def componer(ruta, w=bucles.W, h=bucles.H):
    with Image.open(ruta) as original:
        im = ImageOps.exif_transpose(original).convert("RGB")
    if im.width >= im.height:
        return bucles.componer(ruta, w, h)
    ancho = max(1, round(im.width * h / im.height))
    x = round((w - ancho) * 0.78)
    figura = im.resize((ancho, h), Image.Resampling.LANCZOS)
    img = np.empty((h, w, 3), np.float32)
    img[:, x:x + ancho] = np.asarray(figura, np.float32) / 255
    # La primera columna repite el borde exacto. Hacia fuera se pierde
    # primero el detalle y luego la luz, sin oscurecer la figura.
    for lado, borde in ((img[:, :x][:, ::-1], img[:, x]),
                        (img[:, x + ancho:], img[:, x + ancho - 1])):
        d = np.arange(lado.shape[1], dtype=np.float32)[None, :, None]
        difuso = gaussian_filter1d(borde, h / 12, axis=0)
        mezcla = bucles.suave(np.clip(d / (h * 0.022), 0, 1))
        # Difuminar también el detalle fino para evitar rayas horizontales.
        cercano = gaussian_filter1d(borde, h / 90, axis=0)
        detalle = np.exp(-d / (h / 300))
        base = cercano[:, None] + (borde - cercano)[:, None] * detalle
        ambiente = np.median(borde, axis=0)
        fondo = ambiente + (difuso[:, None] - ambiente) * np.exp(-d / (h * 0.24))
        lado[:] = (base * (1 - mezcla) + fondo * mezcla) * np.exp(-(d / h) ** 2)
        if lado.shape[1]:
            lado[:, 0] = borde
    return img


def animar(img, numero):
    h, w = img.shape[:2]
    luz = img.mean(axis=2)
    oscuro = luz.mean() < 0.22
    polvo = bucles.motas(0, h, w, 26 if oscuro else 16, semilla=numero,
                         sube=(0.08, 0.34), vaiven=6)
    # Pulso desfasado de las luces y partículas suaves en las sombras.
    fase = np.linspace(0, np.pi, w, dtype=np.float32)[None, :]
    intensidad = (0.30 if oscuro else 0.17) * (1 - luz)

    def cuadro(t):
        pulso = 0.97 + 0.03 * np.cos(2 * np.pi * t + fase)
        return img * pulso[..., None] + (intensidad * polvo(t))[..., None]

    return cuadro


def generar(origen, salida, segundos=6):
    entradas = fuentes(origen)
    # El lector Rust admite hasta 64 entradas con identificadores u8.
    if len(entradas) > 64 or entradas[-1][0] > 255:
        raise ValueError("El catálogo admite 64 fondos con números del 1 al 255.")
    salida.mkdir(parents=True, exist_ok=True)
    catalogo = salida / "catalogo.json"
    serie = json.loads(catalogo.read_bytes())["serie"] if catalogo.exists() else 0
    fondos = []
    for numero, fuente in entradas:
        # Con receta propia, una escena: se mueve igual a cualquier cadencia.
        escena = numero in galeria_escenas.ENCUADRE
        if escena:
            datos, img = galeria_escenas.escena(origen, numero)
        else:
            img = componer(fuente)
        mini = salida / f"fondo-{numero}.jpg"
        Image.fromarray((img * 255).astype(np.uint8)).resize(
            (160, 90), Image.Resampling.LANCZOS).save(mini, quality=82)
        cuadro = None if escena else animar(img, numero)
        variantes = []
        for fps in (15, 30, 60):
            ruta = salida / f"fondo-{numero}-{fps}.bucle"
            if escena:
                datos.escribir(ruta, 88)
            else:
                n = segundos * fps
                bucles.escribir(ruta, (cuadro(i / n) for i in range(n)), fps)
            variantes.append(dict(fps=fps, **archivo(ruta, 48 << 20)))
        fondos.append(dict(id=numero, mini=archivo(mini, 32 << 10), variantes=variantes))
    datos = dict(serie=serie, fondos=fondos)
    catalogo.write_text(json.dumps(datos, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("origen", type=Path)
    parser.add_argument("salida", type=Path)
    args = parser.parse_args()
    generar(args.origen, args.salida)
