"""Marca con @tr(...) los literales visibles de un .slint. Idempotente."""

import re
from lexer import slint as piezas, valor, linea

FIN_CADENA = {"?", ":", ";", ",", "(", "[", "{", ")", "]", "}", "=>", "=", ":=", "+=",
              "==", "!=", "<", ">", "<=", ">=", "&&", "||", "<=>", "!"}
PALABRAS_FIN = {"return", "if", "else"}
ABRE, CIERRA = {"(": ")", "[": "]", "{": "}"}, {")", "]", "}"}
LETRA = re.compile(r"[^\W\d_]")


class Contexto:
    def __init__(self, ps, emparejado):
        self.ps, self.par = ps, emparejado
        self.padre = [-1] * len(ps)  # apertura que encierra cada pieza
        pila = []
        for i, p in enumerate(ps):
            if p.texto in CIERRA and p.tipo == "sig" and pila:
                pila.pop()
            self.padre[i] = pila[-1] if pila else -1
            if p.texto in ABRE and p.tipo == "sig":
                pila.append(i)

    def funcion(self, abre):
        """Nombre de lo que se llama con ese paréntesis, o ''."""
        if abre <= 0 or self.ps[abre].texto != "(":
            return ""
        i, nombre = abre - 1, ""
        while i >= 0 and (self.ps[i].tipo == "nom" or self.ps[i].texto == "."):
            if nombre and self.ps[i].tipo == "nom" and not nombre.startswith("."):
                break
            nombre = self.ps[i].texto + nombre
            i -= 1
        return "" if nombre in PALABRAS_FIN or nombre in ("in", "for") else nombre

    def duenyo(self, i):
        """Propiedad o clave a la que va a parar la pieza i."""
        ps = self.ps
        abre = self.padre[i]
        while abre >= 0 and ps[abre].texto != "{":
            abre = self.padre[abre]
        j = i
        while j > abre + 1:
            k = j - 1
            if self.padre[k] == abre and ps[k].texto in (";", "}", ",") and ps[k].tipo == "sig":
                if ps[k].texto != "}" or self.padre[k] == abre:
                    break
            j = k
        # Declaración: [in|out|private] property <tipo> nombre:
        for k in range(j, i):
            if self.padre[k] != abre:
                continue
            if ps[k].texto in (":", "=", "=>", "+=") and k > j and ps[k - 1].tipo == "nom":
                return ps[k - 1].texto
            if ps[k].texto in ("return", "if", "for"):
                # Función que devuelve texto: su nombre.
                if ps[k].texto == "return":
                    return "return"
                return ps[k].texto
        return "?"


def _pares(ps):
    pila, par = [], {}
    for i, p in enumerate(ps):
        if p.tipo != "sig":
            continue
        if p.texto in ABRE:
            pila.append(i)
        elif p.texto in CIERRA and pila:
            a = pila.pop()
            par[a], par[i] = i, a
    return par


def _extremos(ctx, i):
    """Primera y última pieza de la suma que contiene la pieza i, sin salir de su grupo."""
    ps, par = ctx.ps, ctx.par
    a = i
    while a > 0:
        q = ps[a - 1]
        if q.tipo == "sig" and q.texto in (")", "]"):
            a = par[a - 1]
            continue
        if (q.tipo == "sig" and q.texto in FIN_CADENA) or q.texto in PALABRAS_FIN:
            break
        a -= 1
    b = i
    while b + 1 < len(ps):
        q = ps[b + 1]
        if q.tipo == "sig" and q.texto in ("(", "["):
            b = par[b + 1]
            continue
        if q.tipo == "sig" and q.texto in FIN_CADENA:
            break
        b += 1
    return a, b


def _operandos(ctx, a, b):
    partes, ini, k = [], a, a
    while k <= b:
        t = ctx.ps[k]
        if t.tipo == "sig" and t.texto in ("(", "["):
            k = ctx.par[k] + 1
            continue
        if t.tipo == "sig" and t.texto == "+":
            partes.append((ini, k - 1))
            ini = k + 1
        k += 1
    partes.append((ini, b))
    return partes


def _trozos(literal):
    """'hola \\{x} y' -> ('hola {} y', ['x']), con las llaves sueltas dobladas."""
    cuerpo, plantilla, args, i = literal[1:-1], "", [], 0
    while i < len(cuerpo):
        if cuerpo.startswith("\\{", i):
            prof, j = 1, i + 2
            while prof:
                prof += {"{": 1, "}": -1}.get(cuerpo[j], 0)
                j += 1
            args.append(cuerpo[i + 2 : j - 1].strip())
            plantilla += "{}"
            i = j
        elif cuerpo.startswith("\\u{", i):
            j = cuerpo.index("}", i) + 1
            plantilla += cuerpo[i:j]
            i = j
        elif cuerpo[i] == "\\":
            plantilla += cuerpo[i : i + 2]
            i += 2
        else:
            plantilla += cuerpo[i] * (2 if cuerpo[i] in "{}" else 1)
            i += 1
    return plantilla, args


def tiene_letras(literal):
    return bool(LETRA.search(valor('"' + _trozos(literal)[0] + '"')))


def _clasifica(ctx, i, reglas):
    """'si', 'no' o 'duda' para la cadena i, y el motivo."""
    ps = ctx.ps
    texto = ps[i].texto
    if not tiene_letras(texto):
        return "no", "sin letras"
    ant = ps[i - 1].texto if i else ""
    sig = ps[i + 1].texto if i + 1 < len(ps) else ""
    if ant in ("==", "!=") or sig in ("==", "!="):
        return "no", "comparación"
    if ant in ("from", "import"):
        return "no", "import"
    dentro_tr = False
    abre = ctx.padre[i]
    while abre >= 0 and ps[abre].texto in ("(", "["):
        f = ctx.funcion(abre)
        if f == "@tr":
            # La plantilla (o su contexto o plural) ya está marcada.
            k, coma = abre + 1, False
            while k < i:
                if ps[k].texto == "," and ctx.padre[k] == abre:
                    coma = True
                k += 1
            if not coma:
                return "no", "ya marcado"
            dentro_tr = True
        elif f.startswith("@"):
            return "no", f
        elif f.endswith(".starts-with") and reglas.igual(valor(texto)):
            return "no", "prefijo de nombre propio"
        elif f and f not in reglas.funciones_visibles:
            return ("no", "argumento de " + f) if not reglas.parece_texto(valor(texto)) else (
                "duda", "argumento de " + f)
        abre = ctx.padre[abre]
    if reglas.igual(valor('"' + _trozos(texto)[0] + '"')):
        return "no", "nombre propio"
    d = ctx.duenyo(i)
    if valor(texto) in reglas.excepciones.get(d, ()):
        return "si", d
    if d in reglas.ocultas:
        return "no", d
    if reglas.dibujo(valor(texto)):
        return "no", "dibujo"
    if d in reglas.visibles or dentro_tr:
        return "si", d
    return ("duda" if reglas.parece_texto(valor(texto)) else "no"), d


def marca(texto, reglas):
    """Devuelve (texto nuevo, dudas) con todo lo visible marcado."""
    while True:
        ps = piezas(texto)
        ctx = Contexto(ps, _pares(ps))
        cambios, dudas = [], []
        for i, p in enumerate(ps):
            if p.tipo != "cad":
                continue
            que, motivo = _clasifica(ctx, i, reglas)
            if que == "duda":
                dudas.append((linea(texto, p.ini), p.texto, motivo))
            if que != "si" or any(a <= p.ini < b for a, b, _ in cambios):
                continue
            a, b = _extremos(ctx, i)
            nuevo = _une(ctx, a, b, texto, reglas)
            if nuevo is None:
                dudas.append((linea(texto, p.ini), texto[ps[a].ini : ps[b].fin], "suma rara"))
                continue
            # Una suma que encierra a otra va primero; la de dentro, en la vuelta siguiente.
            ini, fin = ps[a].ini, ps[b].fin
            cambios = [c for c in cambios if not (ini <= c[0] and c[1] <= fin)]
            cambios.append((ini, fin, nuevo))
        if not cambios:
            return texto, dudas
        for a, b, nuevo in reversed(cambios):
            texto = texto[:a] + nuevo + texto[b:]


def _une(ctx, a, b, texto, reglas):
    ps = ctx.ps
    partes = _operandos(ctx, a, b)
    primera = next(
        (k for k, (x, y) in enumerate(partes) if x == y and ps[x].tipo == "cad"), None)
    if primera is None:
        return None
    # «n + 1 + " más"» es una suma de números antes del texto: va junta.
    if primera > 1 and any(ps[x].tipo == "num" for x, _ in partes[:primera]):
        partes = [(partes[0][0], partes[primera - 1][1])] + partes[primera:]
    plantilla, args = "", []
    for x, y in partes:
        crudo = texto[ps[x].ini : ps[y].fin]
        if x == y and ps[x].tipo == "cad":
            t, mas = _trozos(crudo)
            plantilla += t
            args += mas
        else:
            plantilla += "{}"
            args.append(crudo)
    return '@tr("' + plantilla + '"' + "".join(", " + x for x in args) + ")"


def extrae(texto):
    """[(línea, contexto, plantilla)] de cada @tr del archivo."""
    ps, salida = piezas(texto), []
    for i, p in enumerate(ps):
        if p.texto == "@tr" and ps[i + 1].texto == "(" and ps[i + 2].tipo == "cad":
            c, t = "", ps[i + 2]
            if ps[i + 3].texto == "=>":
                c, t = valor(t.texto), ps[i + 4]
            salida.append((linea(texto, p.ini), c, valor(t.texto)))
    return salida
