#!/usr/bin/env python3
"""Los fondos en vídeo de DisCol: del máster al paquete de la galería.

El paquete no va en el .exe ni en este repositorio: está en la carpeta `fondos`
de los datos del usuario (`%LOCALAPPDATA%\\DiscordLigero\\fondos`), o en la que
diga la variable `DISCOL_FONDOS`. Publica solo arte que puedas repartir.

Añadir uno: deja el máster (`nombre.mp4`) en una carpeta, escribe su línea en
`lista.json`, dentro del paquete,

    {"id": "marea", "nombre": "Horizonte", "archivo": "marea.mp4",
     "acento": "#D6D9E0", "tema": "oscuro"}

y ejecuta

    python tools/fondos/fondos.py publicar CARPETA [id…]

Comprueba el máster (tamaño, ritmo, color y que el bucle cierre), lo codifica
como lo quiere el reproductor (`crates/pixels/src/h264.rs`), saca la miniatura
y completa la línea con la luz que pasa por detrás del texto. DisCol lo lee al
abrirse. `validar CARPETA` solo mira los másteres; `comprobar`, lo que ya
está en el paquete.

Necesita ffmpeg, ffprobe, numpy y Pillow.
"""

import json
import os
import re
import subprocess
import sys
from pathlib import Path

import numpy as np

FONDOS = Path(os.environ.get("DISCOL_FONDOS")
              or Path(os.environ["LOCALAPPDATA"]) / "DiscordLigero/fondos")
LISTA = FONDOS / "lista.json"

ANCHO, ALTO, FPS = 1920, 1080, 30
FOTOGRAMAS = range(150, 361, 2)
# Entre todos, para no llenar el disco.
PESO_MB = 250
MINIATURA = (320, 180)
FRANJAS = 16
# El salto del último fotograma al primero frente a los demás pasos.
SALTO = 2.0

# CAVLC, sin filtro de bordes, un fotograma de referencia y vectores de hasta
# 32 filas: lo que el reproductor descodifica con 3,3 MB y 2 ms por fotograma.
X264 = ("keyint=infinite:min-keyint=1:scenecut=0:bframes=0:ref=1:cabac=0:slices=1:"
        "weightp=0:mvrange=32:no-deblock=1:aq-mode=3:no-psy=1")
CRF = 22


class Mal(Exception):
    pass


def corre(*orden):
    r = subprocess.run([str(o) for o in orden], capture_output=True, stdin=subprocess.DEVNULL)
    if r.returncode:
        raise Mal(r.stderr.decode(errors="replace").strip()[-400:])
    return r.stdout


def datos(video):
    d = json.loads(corre("ffprobe", "-v", "error", "-show_streams", "-of", "json", video))
    v = [s for s in d["streams"] if s["codec_type"] == "video"]
    if len(v) != 1:
        raise Mal("tiene que haber una sola pista de vídeo")
    v[0]["otras"] = len(d["streams"]) - 1
    return v[0]


def leer(video, ancho, alto):
    """Todos los fotogramas en pequeño, RGB."""
    crudo = corre("ffmpeg", "-v", "error", "-i", video, "-vf",
                  f"scale={ancho}:{alto}:flags=area,format=rgb24", "-f", "rawvideo", "-")
    return np.frombuffer(crudo, np.uint8).reshape(-1, alto, ancho, 3)


def cierre(cuadros):
    """Cuánto cambia la imagen al volver al principio y cuánto en los demás pasos."""
    gris = cuadros.astype(np.int16).mean(axis=3)
    paso = np.abs(np.diff(gris, axis=0)).mean(axis=(1, 2))
    vuelta = float(np.abs(gris[0] - gris[-1]).mean())
    # Los que se mueven a saltos (animación por dibujos) tienen pasos casi quietos:
    # se comparan con el mayor, no con la media.
    a_saltos = float(np.median(paso)) < 0.5 * float(paso.max())
    normal = float(paso.max()) if a_saltos else float(np.median(paso))
    return vuelta, max(normal, 0.02), a_saltos


def validar(video):
    v = datos(video)
    fallos = []
    if v["codec_name"] != "h264" or v["otras"]:
        fallos.append("H.264 y nada más: sin audio ni subtítulos")
    if (v["width"], v["height"]) != (ANCHO, ALTO):
        fallos.append(f"mide {v['width']}×{v['height']}, no {ANCHO}×{ALTO}")
    if v["r_frame_rate"] != f"{FPS}/1" or v["avg_frame_rate"] != f"{FPS}/1":
        fallos.append(f"no va a {FPS} fps constantes")
    if v["pix_fmt"] != "yuv420p" or v.get("color_range", "tv") != "tv":
        fallos.append("no es yuv420p de rango limitado")
    if v.get("color_space", "bt709") != "bt709":
        fallos.append("no es BT.709")
    cuadros = leer(video, 480, 270)
    if len(cuadros) not in FOTOGRAMAS:
        fallos.append(f"tiene {len(cuadros)} fotogramas")
    vuelta, normal, a_saltos = cierre(cuadros)
    if vuelta > normal * SALTO:
        fallos.append(f"el bucle no cierra: cambia {vuelta:.2f} y lo normal es {normal:.2f}")
    if float(np.abs(np.diff(cuadros[::4].astype(np.int16), axis=0)).mean()) < 0.05:
        fallos.append("no se mueve")
    if fallos:
        raise Mal("; ".join(fallos))
    return f"cierre {vuelta:.2f} frente a {normal:.2f}" + (" (a saltos)" if a_saltos else "")


def luz(video):
    """Lo más claro y lo más oscuro de cada franja en todo el bucle: el gris con
    la misma luminancia que cada cuadro de 16×16 (`veil.rs` mide igual)."""
    columnas = ANCHO // 16
    c = leer(video, columnas, ALTO // 16).astype(np.float32) / 255
    lineal = np.where(c <= 0.04045, c / 12.92, ((c + 0.055) / 1.055) ** 2.4)
    lum = lineal @ np.array([0.2126, 0.7152, 0.0722], np.float32)
    gris = np.where(lum <= 0.0031308, lum * 12.92, 1.055 * lum ** (1 / 2.4) - 0.055) * 255
    franja = np.arange(columnas) * FRANJAS // columnas
    alto = [int(round(float(gris[:, :, franja == f].max()))) for f in range(FRANJAS)]
    bajo = [int(round(float(gris[:, :, franja == f].min()))) for f in range(FRANJAS)]
    return alto, bajo


def codificar(master, destino, crf):
    corre("ffmpeg", "-v", "error", "-y", "-i", master, "-an", "-map_metadata", "-1",
          "-c:v", "libx264", "-preset", "veryslow", "-profile:v", "baseline", "-crf", crf,
          "-x264-params", X264, "-colorspace", "bt709", "-color_primaries", "bt709",
          "-color_trc", "bt709", "-color_range", "tv", "-movflags", "+faststart", destino)


def miniatura(video, destino, segundo):
    corre("ffmpeg", "-v", "error", "-y", "-ss", segundo, "-i", video, "-frames:v", 1, "-vf",
          f"scale={MINIATURA[0]}:{MINIATURA[1]}:flags=lanczos", "-pix_fmt", "yuvj444p",
          "-q:v", 3, destino)


def leer_lista():
    lista = json.loads(LISTA.read_text(encoding="utf-8"))
    ids = [f["id"] for f in lista]
    for f in lista:
        if not re.fullmatch(r"[a-z0-9-]{1,40}", f["id"]):
            raise Mal(f"id imposible: {f['id']}")
        if f["archivo"] != f["id"] + ".mp4" or not f["nombre"].strip():
            raise Mal(f"{f['id']}: el archivo tiene que ser {f['id']}.mp4 y llevar nombre")
        if not re.fullmatch(r"#[0-9A-Fa-f]{6}", f["acento"]) or f["tema"] not in ("claro", "oscuro"):
            raise Mal(f"{f['id']}: acento «#RRGGBB» y tema «claro» u «oscuro»")
    if len(set(ids)) != len(ids):
        raise Mal("hay ids repetidos")
    return lista


def guardar_lista(lista):
    filas = ",\n".join("  " + json.dumps(f, ensure_ascii=False) for f in lista)
    LISTA.write_text(f"[\n{filas}\n]\n", encoding="utf-8", newline="\n")


def publicar(carpeta, solo):
    lista = leer_lista()
    for f in lista:
        if solo and f["id"] not in solo:
            continue
        master = Path(carpeta) / f["archivo"]
        final = FONDOS / f["archivo"]
        nota = validar(master)
        parcial = final.with_suffix(".parte.mp4")
        try:
            codificar(master, parcial, f.get("crf", CRF))
            f["luz"], f["sombra"] = luz(parcial)
            miniatura(parcial, final.with_suffix(".jpg"), f.get("miniatura", 2))
            parcial.replace(final)
        finally:
            parcial.unlink(missing_ok=True)
        guardar_lista(lista)
        print(f"{f['id']}: {final.stat().st_size / 1e6:.1f} MB, {nota}")
    comprobar()


def comprobar():
    lista = leer_lista()
    peso = 0
    for f in lista:
        video = FONDOS / f["archivo"]
        for parte in (video, video.with_suffix(".jpg")):
            if not parte.is_file():
                raise Mal(f"falta {parte.name}: usa «publicar»")
            peso += parte.stat().st_size
        v = datos(video)
        if v["profile"] != "Constrained Baseline" or v["has_b_frames"]:
            raise Mal(f"{video.name} no está codificado para el reproductor: usa «publicar»")
        for clave in ("luz", "sombra"):
            if len(f.get(clave, [])) != FRANJAS:
                raise Mal(f"{f['id']}: falta «{clave}»: usa «publicar»")
    nombres = {f["archivo"] for f in lista} | {f["id"] + ".jpg" for f in lista} | {LISTA.name}
    sobran = sorted(p.name for p in FONDOS.iterdir()
                    if p.suffix in (".mp4", ".jpg") and p.name not in nombres)
    if sobran:
        raise Mal("sobran en el paquete: " + ", ".join(sobran))
    if peso > PESO_MB * 1e6:
        raise Mal(f"pesan {peso / 1e6:.1f} MB: el tope son {PESO_MB}")
    print(f"{len(lista)} fondos, {peso / 1e6:.1f} MB")


def main(args):
    match args:
        case ["validar", carpeta]:
            malos = 0
            for video in sorted(Path(carpeta).glob("*.mp4")):
                try:
                    print(f"{video.name}: bien, {validar(video)}")
                except Mal as e:
                    malos += 1
                    print(f"{video.name}: MAL, {e}")
            return malos > 0
        case ["publicar", carpeta, *solo]:
            publicar(carpeta, solo)
        case ["comprobar"]:
            comprobar()
        case _:
            print(__doc__)
            return 2
    return 0


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    try:
        sys.exit(main(sys.argv[1:]))
    except Mal as e:
        sys.exit(f"error: {e}")
