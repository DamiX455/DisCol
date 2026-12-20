"""Separador de piezas mínimo para .slint y .rs: cadenas, comentarios, nombres y signos."""

import re
from collections import namedtuple

# tipo: cad, com, nom, num, sig (y en Rust: cru, car, vid)
Pieza = namedtuple("Pieza", "tipo texto ini fin")

_SLINT = re.compile(
    r"""(?P<com>//[^\n]*|/\*.*?\*/)
    |(?P<cad>"(?:\\.|[^"\\])*")
    |(?P<num>\#[0-9A-Fa-f]+|\d+(?:\.\d+)?(?:[a-z%]+)?)
    |(?P<nom>@?[A-Za-z_][A-Za-z0-9_]*(?:-[A-Za-z0-9_]+)*)
    |(?P<sig><=>|=>|==|!=|<=|>=|&&|\|\||:=|->|\+=|-=|\*=|/=|[^\s])""",
    re.X | re.S,
)

_RUST = re.compile(
    r"""(?P<com>//[^\n]*|/\*.*?\*/)
    |(?P<cru>b?r(?P<alm>\#*)".*?"(?P=alm))
    |(?P<byt>b"(?:\\.|[^"\\])*"|c"(?:\\.|[^"\\])*")
    |(?P<cad>"(?:\\.|[^"\\])*")
    |(?P<car>b?'(?:\\(?:u\{[0-9A-Fa-f_]+\}|x[0-9A-Fa-f]{2}|.)|[^'\\])')
    |(?P<vid>'[A-Za-z_]\w*)
    |(?P<num>\d[\w]*(?:\.\d\w*)?)
    |(?P<nom>[A-Za-z_]\w*)
    |(?P<sig>=>|==|!=|<=|>=|&&|\|\||::|->|\+=|\.\.=|\.\.|[^\s])""",
    re.X | re.S,
)


def _piezas(expresion, texto):
    salida = []
    for m in expresion.finditer(texto):
        tipo = m.lastgroup if m.lastgroup != "alm" else "cru"
        if m.group("com") is None:
            salida.append(Pieza(tipo, m.group(), m.start(), m.end()))
    return salida


def slint(texto):
    return _piezas(_SLINT, texto)


def rust(texto):
    return _piezas(_RUST, texto)


_ESC = re.compile(r"\\(?:u\{([0-9A-Fa-f_]+)\}|x([0-9A-Fa-f]{2})|\n\s*|(.))", re.S)
_SIMPLES = {"n": "\n", "t": "\t", "r": "\r", "0": "\0"}


def valor(literal):
    """Contenido real de una cadena entre comillas."""

    def uno(m):
        if m.group(1) or m.group(2):
            return chr(int((m.group(1) or m.group(2)).replace("_", ""), 16))
        if m.group(3):
            return _SIMPLES.get(m.group(3), m.group(3))
        return ""

    return _ESC.sub(uno, literal[1:-1])


def linea(texto, pos):
    return texto.count("\n", 0, pos) + 1
