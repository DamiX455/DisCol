"""Textos de DisCol en español, inglés y portugués de Brasil. Ver README.md.

  python tools/idiomas/idiomas.py marca      marca, regenera y comprueba
  python tools/idiomas/idiomas.py comprueba  solo comprueba (código 1 si algo falta)
  python tools/idiomas/idiomas.py faltan     textos sin traducir, para pegar en catalogo.tsv
"""

import json
import pathlib
import re
import shutil
import subprocess
import sys

import marca_rust
import marca_slint
import reglas

RAIZ = pathlib.Path(__file__).resolve().parents[2]
IDIOMAS = ("en", "pt-BR")


class Proyecto:
    """Los archivos con textos y los que genera la herramienta."""

    def __init__(self, raiz=RAIZ):
        self.raiz = pathlib.Path(raiz)
        self.catalogo = self.raiz / "tools/idiomas/catalogo.tsv"
        self.tabla = self.raiz / "crates/core/src/idioma_tabla.rs"
        self.lang = self.raiz / "crates/app/lang"

    def slint(self):
        return sorted((self.raiz / "crates/app/ui").rglob("*.slint"))

    def rust(self):
        """(ruta corta, ruta) de cada .rs que puede enseñar algo."""
        for f in sorted((self.raiz / "crates").glob("*/src/**/*.rs")):
            if f.stem == "tests" or f.stem.endswith("_tests"):
                continue  # Las pruebas no enseñan nada.
            corta = f.relative_to(self.raiz / "crates").as_posix()
            if corta in reglas.SOLO_CATALOGO or not (
                corta in reglas.ARCHIVOS_FUERA or corta.startswith(reglas.CARPETAS_FUERA)
            ):
                yield corta, f


def lee(f):
    return f.read_text(encoding="utf-8").replace("\r\n", "\n")


def escribe(f, texto):
    f.parent.mkdir(parents=True, exist_ok=True)
    if not f.exists() or lee(f) != texto:
        f.write_text(texto, encoding="utf-8", newline="\n")
        return True
    return False


# ------------------------------------------------------------------ catálogo


def _esc(s):
    return s.replace("\\", "\\\\").replace("\n", "\\n").replace("\t", "\\t")


def _des(s):
    return re.sub(r"\\(.)", lambda m: {"n": "\n", "t": "\t"}.get(m.group(1), m.group(1)), s)


def lee_catalogo(f):
    """{español: (inglés, portugués)}; lo que no se pudo leer, en la lista de errores."""
    textos, errores = {}, []
    if not f.exists():
        return textos, [f"no existe {f}"]
    for n, l in enumerate(lee(f).split("\n"), 1):
        if not l or l.startswith("# "):
            continue
        celdas = [_des(c) for c in l.split("\t")]
        if len(celdas) != 3:
            errores.append(f"catalogo.tsv:{n}: hacen falta 3 columnas y hay {len(celdas)}")
        elif celdas[0] in textos:
            errores.append(f"catalogo.tsv:{n}: repetido «{celdas[0]}»")
        else:
            textos[celdas[0]] = (celdas[1], celdas[2])
    return textos, errores


def huecos(s):
    """Los huecos de una plantilla como índices: «{} {}» y «{1} {0}» valen lo mismo."""
    salida, turno = [], 0
    for m in re.finditer(r"\{\{|\}\}|\{(\d*)\}", s):
        if m.group(1) is None:
            continue
        salida.append(int(m.group(1)) if m.group(1) else turno)
        turno += not m.group(1)
    return sorted(salida)


def revisa(usados, textos):
    """Errores del catálogo frente a lo que usa el código."""
    errores = []
    for es, donde in sorted(usados.items()):
        if es not in textos:
            errores.append(f"{donde}: sin traducir «{es}»")
            continue
        for idioma, otro in zip(IDIOMAS, textos[es]):
            if not otro.strip():
                errores.append(f"{donde}: falta {idioma} de «{es}»")
            elif huecos(otro) != huecos(es):
                errores.append(f"{donde}: huecos distintos en {idioma}: «{es}» / «{otro}»")
            elif (es[:1] == " ", es[-1:] == " ") != (otro[:1] == " ", otro[-1:] == " "):
                errores.append(f"{donde}: espacios distintos en {idioma}: «{es}» / «{otro}»")
    errores += [f"catalogo.tsv: sobra «{es}»" for es in sorted(textos) if es not in usados]
    return errores


# ------------------------------------------------------------ marcar y extraer


def marca_todo(p, escribir):
    """(archivos que cambian, dudas, textos de .slint, textos de .rs)."""
    cambian, dudas, de_slint, de_rust = [], [], {}, {}

    def anota(f, viejo, nuevo, lista):
        corto = f.relative_to(p.raiz).as_posix()
        if viejo != nuevo:
            cambian.append(corto)
            if escribir:
                escribe(f, nuevo)
        dudas.extend(f"{corto}:{l}: {t}  [{m}]" for l, t, m in lista)
        return corto

    for f in p.slint():
        viejo = lee(f)
        nuevo, lista = marca_slint.marca(viejo, reglas.Slint)
        corto = anota(f, viejo, nuevo, lista)
        for l, _, es in marca_slint.extrae(nuevo):
            de_slint.setdefault(es, f"{corto}:{l}")

    archivos = {corta: (f, lee(f)) for corta, f in p.rust()}
    propias = {
        corta: marca_rust.constantes_de(texto, corta, reglas.Rust)
        for corta, (_, texto) in archivos.items() if corta not in reglas.SOLO_CATALOGO
    }
    todas = set().union(*propias.values()) if propias else set()
    for corta, (f, viejo) in archivos.items():
        if corta in reglas.SOLO_CATALOGO:
            for l, es in marca_rust.sueltas(viejo, corta, reglas.Rust):
                de_rust.setdefault(es, f"crates/{corta}:{l}")
            continue
        declaradas = set(re.findall(r"\b(?:const|static)\s+(\w+)\s*:", viejo))
        nuevo, lista = marca_rust.marca(
            viejo, corta, reglas.Rust, propias[corta] | (todas - declaradas))
        corto = anota(f, viejo, nuevo, lista)
        for l, es in marca_rust.extrae(nuevo, corta, reglas.Rust):
            de_rust.setdefault(es, f"{corto}:{l}")
    # Los nombres de los fondos que trae la app (`src/animated_bg/catalog.rs`).
    fondos = p.raiz / "crates/app/res/fondos/lista.json"
    if fondos.exists():
        for f in json.loads(lee(fondos)):
            de_rust.setdefault(f["nombre"], "crates/app/res/fondos/lista.json")
    # Un .slint que compara con lo que Rust enseña deja de acertar al traducirlo.
    for f in p.slint():
        for l, linea in enumerate(lee(f).split("\n"), 1):
            for v in re.findall(r'[=!]= "([A-ZÁÉÍÓÚÑ¿¡][^"]*)"', linea):
                if v in de_rust:
                    dudas.append(f"{f.relative_to(p.raiz).as_posix()}:{l}: {v}  [compara con un texto traducido: usa @tr]")
    return cambian, dudas, de_slint, de_rust


# ----------------------------------------------------------------- generados


def _cita(s):
    return '"' + s.replace("\\", "\\\\").replace('"', '\\"').replace("\n", "\\n").replace("\t", "\\t") + '"'


def po(idioma, n, de_slint, textos):
    plural = "n != 1" if idioma == "en" else "n > 1"
    out = [
        "# Generado por tools/idiomas/idiomas.py desde catalogo.tsv: no se edita a mano.",
        'msgid ""', 'msgstr ""', '"Content-Type: text/plain; charset=UTF-8\\n"',
        f'"Language: {idioma}\\n"', f'"Plural-Forms: nplurals=2; plural=({plural});\\n"', "",
    ]
    for es in sorted(de_slint):
        out += [f"msgid {_cita(es)}", f"msgstr {_cita(textos[es][n])}", ""]
    return "\n".join(out)


def tabla(de_rust, textos):
    """Una sola cadena «es\\0en\\0pt\\0» ordenada y dónde empieza cada entrada (en bytes)."""
    lineas, inicios, pos = [], [], 0
    for es in sorted(de_rust, key=lambda s: s.encode()):
        entrada = es + "\0" + textos[es][0] + "\0" + textos[es][1] + "\0"
        inicios.append(pos)
        pos += len(entrada.encode())
        lineas.append("    " + _cita(entrada).replace("\0", "\\0") + ",")
    cifras, filas = [str(i) for i in inicios], []
    for c in cifras:
        if filas and len(filas[-1]) + len(c) + 2 <= 99:
            filas[-1] += f" {c},"
        else:
            filas.append(f"    {c},")
    return "\n".join([
        "//! Generado por `tools/idiomas/idiomas.py` desde `catalogo.tsv`: no se",
        "//! edita a mano. Cada entrada: español, inglés y portugués, con `\\0` detrás.",
        "",
        "#[rustfmt::skip]",
        "pub static TEXTOS: &str = concat!(", *lineas, ");", "",
        "#[rustfmt::skip]",
        f"pub static INICIOS: [u32; {len(inicios)}] = [", *filas, "];", "",
    ])


def generados(p, de_slint, de_rust, textos):
    salida = {
        p.lang / i / "LC_MESSAGES/app.po": po(i, n, de_slint, textos) for n, i in enumerate(IDIOMAS)
    }
    salida[p.tabla] = tabla(de_rust, textos)
    return salida


# ------------------------------------------------------------------- órdenes


def comprueba(p):
    cambian, dudas, de_slint, de_rust = marca_todo(p, escribir=False)
    textos, errores = lee_catalogo(p.catalogo)
    errores += [f"{f}: tiene textos sin marcar (pasa «marca»)" for f in cambian]
    errores += [f"por revisar: {d}" for d in dudas]
    malos = revisa(de_slint | de_rust, textos)
    errores += malos
    if not malos:
        for f, texto in generados(p, de_slint, de_rust, textos).items():
            if not f.exists() or lee(f) != texto:
                errores.append(f"{f.relative_to(p.raiz).as_posix()}: no está al día (pasa «marca»)")
    return errores, len(de_slint | de_rust)


def da_formato(archivos):
    """rustfmt por la entrada estándar: así no sigue los `mod` de cada archivo."""
    programa = shutil.which("rustfmt") or shutil.which(str(pathlib.Path.home() / ".cargo/bin/rustfmt"))
    for f in archivos if programa else []:
        r = subprocess.run([programa, "--edition", "2024"], input=lee(f).encode(), capture_output=True)
        if r.returncode == 0:
            escribe(f, r.stdout.decode().replace("\r\n", "\n"))
        else:
            print(f"AVISO rustfmt no pudo con {f.name}: {r.stderr.decode(errors='replace')[:300]}")


def marca(p):
    cambian, dudas, de_slint, de_rust = marca_todo(p, escribir=True)
    da_formato([p.raiz / c for c in cambian if c.endswith(".rs")])
    textos, errores = lee_catalogo(p.catalogo)
    errores += revisa(de_slint | de_rust, textos)
    if all(all(textos.get(es, ("", ""))) for es in de_slint | de_rust):
        for f, texto in generados(p, de_slint, de_rust, textos).items():
            if escribe(f, texto):
                cambian.append(f.relative_to(p.raiz).as_posix())
    for c in cambian:
        print("cambia", c)
    return errores + [f"por revisar: {d}" for d in dudas], len(de_slint | de_rust)


def main(args):
    sys.stdout.reconfigure(encoding="utf-8")
    p = Proyecto()
    orden = args[0] if args else ""
    if orden == "faltan":
        _, _, de_slint, de_rust = marca_todo(p, escribir=False)
        textos, _ = lee_catalogo(p.catalogo)
        for es in sorted(de_slint | de_rust):
            if not all(textos.get(es, ("", ""))):
                print(_esc(es) + "\t\t")
        return 0
    if orden not in ("marca", "comprueba"):
        print(__doc__)
        return 2
    errores, total = (marca if orden == "marca" else comprueba)(p)
    for e in errores:
        print("ERROR", e)
    print(f"{total} textos, {len(errores)} errores")
    return 1 if errores else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
