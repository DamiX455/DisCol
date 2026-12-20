"""Prepara las fuentes de crates/names/fuentes a partir de las originales.

Uso: python -I tools/fuentes.py <carpeta con las originales> <crates/names>

Las originales salen de https://github.com/google/fonts (carpetas ofl/ y
apache/), cada una en su carpeta con su licencia. Se recortan al latín, se
quedan sin instrucciones de ajuste y cambian de nombre interno: varias
licencias OFL reservan el nombre original («Reserved Font Name») para la
versión sin modificar, y así tampoco chocan con una copia instalada.
Necesita fonttools y skia-pathops.
"""

import shutil
import sys
from io import BytesIO
from pathlib import Path

from fontTools import subset
from fontTools.ttLib.removeOverlaps import removeOverlaps
from fontTools.ttLib import TTFont
from fontTools.varLib import instancer

LATIN = [*range(0x20, 0x7F), *range(0xA0, 0x180), 0x2026]
PUNCT = [*range(0x2010, 0x2016), *range(0x2018, 0x201F), 0x2020, 0x2021, 0x2022, 0x2026,
         0x202F, 0x2030, 0x2032, 0x2033, 0x2039, 0x203A, 0x2044, 0x20AC, 0x2122,
         *range(0x2190, 0x2194), 0x2212, 0x2248, 0x2260, 0x2264, 0x2265]

# archivo de salida, carpeta original, nombre interno, ejes
APP = [
    ("inter", "inter", "DisCol Inter", {"opsz": 14, "wght": (400, 700)}),
    ("nunito", "nunito", "DisCol Nunito", {"wght": (400, 700)}),
    ("atkinson", "atkinsonhyperlegiblenext", "DisCol Atkinson", {"wght": (400, 700)}),
    ("lexend", "lexend", "DisCol Lexend", {"wght": (400, 700)}),
    ("rubik", "rubik", "DisCol Rubik", {"wght": (400, 700)}),
    ("grotesk", "spacegrotesk", "DisCol Grotesk", {"wght": (400, 700)}),
]
NAMES = [
    ("eclipse", "metalmania", "DisCol Eclipse", {}),
    ("void", "chakrapetch", "DisCol Void", {}),
    ("horizon", "montserrat", "DisCol Horizon", {"wght": 800}),
    ("ashes", "bangers", "DisCol Ashes", {}),
    ("storm", "anton", "DisCol Storm", {}),
    ("blade", "germaniaone", "DisCol Blade", {}),
    ("phantom", "cinzel", "DisCol Phantom", {"wght": 600}),
]


def rename(font, name):
    table = font["name"]
    keep = {0, 13, 14}  # derechos de autor y licencia
    table.names = [n for n in table.names if n.nameID in keep and n.platformID == 3]
    for i, text in [(1, name), (2, "Regular"), (3, name), (4, name), (6, name.replace(" ", ""))]:
        table.setName(text, i, 3, 1, 0x409)


def build(source, out, name, axes, codes, features):
    font = TTFont(source)
    if axes and "fvar" in font:
        font = instancer.instantiateVariableFont(font, axes)
        # Guardar y releer: las tablas de variación quedan completas.
        data = BytesIO()
        font.save(data)
        data.seek(0)
        font = TTFont(data)
    options = subset.Options()
    options.hinting = False
    options.layout_features = features
    options.name_IDs = ["*"]
    options.notdef_outline = True
    options.glyph_names = False
    options.drop_tables += ["DSIG", "MVAR", "meta", "STAT"]
    sub = subset.Subsetter(options)
    sub.populate(unicodes=codes)
    sub.subset(font)
    if "gvar" not in font:
        removeOverlaps(font)
    rename(font, name)
    font.save(out)
    return out.stat().st_size


def main(source, crate):
    source, crate = Path(source), Path(crate)
    total = 0
    for group, codes, features in [
        (APP, LATIN + PUNCT, ["kern", "mark", "ccmp", "locl"]),
        (NAMES, LATIN, []),
    ]:
        for out, folder, name, axes in group:
            original = next((source / folder).glob("*.ttf"))
            size = build(original, crate / "fuentes" / f"{out}.ttf", name, axes, codes, features)
            total += size
            license_file = next((source / folder).glob("*.txt"))
            shutil.copyfile(license_file, crate / "licencias" / f"{folder}-{license_file.name}")
            print(f"{out:10} {size:7}")
    print("total", total)


main(*sys.argv[1:])
