"""Envuelve con t!(...) y tf!(...) los textos visibles de un .rs. Idempotente.

- "texto"              -> t!("texto")
- format!("a {b}", c)  -> tf!("a {}", b, c)   (la plantilla se traduce y luego se rellena)
- const X: &str = "…"  -> se queda igual y cada uso pasa a t!(X)
- tablas const         -> se quedan igual; quien lee la celda usa t!(…) a mano (reglas.TABLAS)
"""

import re
from lexer import rust as piezas, valor, linea

ABRE, CIERRA = {"(", "[", "{"}, {")", "]", "}"}
LETRA = re.compile(r"[^\W\d_]")
HUECO = re.compile(r"\{\{|\}\}|\{([^{}:]*)(:[^{}]*)?\}")


class Contexto:
    def __init__(self, texto):
        self.ps = piezas(texto)
        self.par, self.padre, pila = {}, [], []
        for i, p in enumerate(self.ps):
            if p.tipo == "sig" and p.texto in CIERRA and pila:
                a = pila.pop()
                self.par[a], self.par[i] = i, a
            self.padre.append(pila[-1] if pila else -1)
            if p.tipo == "sig" and p.texto in ABRE:
                pila.append(i)
        self.fuera = self._sin_mirar()

    def _sin_mirar(self):
        """Piezas de los atributos, de `use …;` y de lo marcado con #[test] o #[cfg(test)]."""
        ps, fuera, i = self.ps, set(), 0
        while i < len(ps) - 2:
            if ps[i].texto == "#" and ps[i + 1].texto in ("[", "!"):
                a = i + 1 if ps[i + 1].texto == "[" else i + 2
                f = self.par.get(a, a)
                dentro = [p.texto for p in ps[a + 1 : f]]
                fuera.update(range(i, f + 1))
                if "test" in dentro and "not" not in dentro:
                    k = f + 1
                    while k < len(ps) and ps[k].texto not in (";", "{", ","):
                        k = self.par[k] + 1 if ps[k].texto in ("(", "[") else k + 1
                    if k < len(ps) and ps[k].texto == "{":
                        k = self.par.get(k, k)
                    fuera.update(range(i, k + 1))
                    i = k
                else:
                    i = f
            elif ps[i].texto == "use" and (i == 0 or ps[i - 1].texto in (";", "}", "{", "]", ")", "pub")):
                k = i
                while k < len(ps) and ps[k].texto != ";":
                    k += 1
                fuera.update(range(i, k + 1))
                i = k
            i += 1
        return fuera

    def llamada(self, abre):
        """(nombre, es_macro) de lo que abre ese paréntesis."""
        ps, i = self.ps, abre - 1
        macro = i >= 0 and ps[i].texto == "!"
        if macro:
            i -= 1
        if i >= 0 and ps[i].tipo == "nom":
            return ps[i].texto, macro
        return "", macro

    def constante(self, i):
        """Nombre del const o static en cuyo valor está la pieza i, o None."""
        nivel, k = self.padre[i], i
        while True:
            while k - 1 > nivel:
                k -= 1
                if self.padre[k] != nivel:
                    continue
                t = self.ps[k].texto
                if t == ";" or (t == "}" and nivel >= 0):
                    break
                if t in ("const", "static") and self.ps[k + 1].tipo == "nom":
                    n = self.ps[k + 1].texto
                    if n == "fn":
                        break
                    return self.ps[k + 2].texto if n == "mut" else n
            if nivel < 0:
                return None
            k, nivel = nivel, self.padre[nivel]

    def primer_argumento(self, abre, i):
        return not any(
            self.ps[k].texto == "," and self.padre[k] == abre for k in range(abre + 1, i))


def sin_huecos(v):
    return HUECO.sub(lambda m: m.group() if m.group() in ("{{", "}}") else " ", v)


def textos(ctx, reglas, archivo):
    """Da (i, qué) de cada cadena: 'tabla:NOMBRE', 'const:NOMBRE', 'format', 'suelta' o 'duda'."""
    ps = ctx.ps
    for i, p in enumerate(ps):
        if p.tipo != "cad" or i in ctx.fuera:
            continue
        v = valor(p.texto)
        ant, sig = ps[i - 1].texto if i else "", ps[i + 1].texto if i + 1 < len(ps) else ""
        if ant in ("==", "!=") or sig in ("==", "!=") or (sig in ("=>", "|") and ant != "("):
            continue
        abre, dentro, fuera, formato = ctx.padre[i], None, False, -1
        nivel = abre
        while nivel >= 0 and not fuera:
            if ps[nivel].texto != "{":
                nombre, macro = ctx.llamada(nivel)
                primero = ctx.primer_argumento(nivel, i)
                if macro and nombre in ("format", "tf") and primero:
                    if nombre == "tf":
                        fuera = True
                    elif nivel == abre:
                        formato = nivel
                elif macro and nombre in ("format", "tf"):
                    pass
                elif nombre in reglas.funciones_ocultas or (macro and nombre not in reglas.macros_tabla):
                    fuera = True
                nivel = ctx.padre[nivel]
            else:
                break
        if fuera:
            continue
        w = sin_huecos(v) if formato >= 0 else v
        if not LETRA.search(w) or reglas.igual(w) or v in reglas.ocultos(archivo):
            continue
        que = "si" if v in reglas.palabras(archivo) else reglas.rust_visible(w, archivo)
        if que == "no":
            continue
        c = ctx.constante(i)
        if c:
            tabla = ps[i - 1].texto != "="
            if f"{archivo}:{c}" in reglas.tablas_ocultas:
                continue
            if que == "duda" and f"{archivo}:{c}" not in reglas.tablas and c not in reglas.constantes:
                yield i, "duda"
            else:
                yield i, ("tabla:" if tabla else "const:") + c
        elif que == "duda":
            yield i, "duda"
        else:
            yield i, f"format:{formato}" if formato >= 0 else "suelta"


def _format(ctx, texto, abre, i):
    """El texto nuevo de un format!(…) completo, o None si tiene argumentos con nombre."""
    ps = ctx.ps
    fin = ctx.par[abre]
    cortes = [k for k in range(abre + 1, fin) if ps[k].texto == "," and ctx.padre[k] == abre]
    args = []
    for n, k in enumerate(cortes):
        hasta = cortes[n + 1] if n + 1 < len(cortes) else fin
        if hasta > k + 1:
            if ps[k + 2].texto == "=" and ps[k + 1].tipo == "nom":
                return None
            args.append(texto[ps[k + 1].ini : ps[hasta - 1].fin])
    libres, salida = iter(range(len(args))), []

    def hueco(m):
        if m.group() in ("{{", "}}"):
            return m.group()
        que, forma = m.group(1) or "", m.group(2) or ""
        if not que:
            que = args[next(libres)]
        elif que.isdigit():
            que = args[int(que)]
        salida.append(f'format_args!("{{{forma}}}", {que})' if forma else que)
        return "{}"

    plantilla = HUECO.sub(hueco, ps[i].texto)
    return "tf!(" + ", ".join([plantilla] + salida) + ")"


def marca(texto, archivo, reglas, constantes):
    """Devuelve (texto nuevo, dudas). `constantes`: nombres cuyo uso pasa a t!(NOMBRE)."""
    ctx = Contexto(texto)
    ps, cambios, dudas = ctx.ps, [], []
    for i, que in textos(ctx, reglas, archivo):
        p = ps[i]
        if que == "duda":
            dudas.append((linea(texto, p.ini), p.texto, "¿se lee en pantalla?"))
        elif que.startswith("tabla:"):
            if f"{archivo}:{que[6:]}" not in reglas.tablas:
                dudas.append((linea(texto, p.ini), p.texto, "tabla sin revisar: " + que[6:]))
        elif que.startswith("format:"):
            abre = int(que[7:])
            nuevo = _format(ctx, texto, abre, i)
            if nuevo is None:
                dudas.append((linea(texto, p.ini), p.texto, "format! con argumentos con nombre"))
            else:
                cambios.append((ps[abre - 2].ini, ps[ctx.par[abre]].fin, nuevo))
        elif que == "suelta":
            cambios.append((p.ini, p.fin, "t!(" + p.texto + ")"))
    for i, p in enumerate(ps):
        if p.tipo != "nom" or p.texto not in constantes or i in ctx.fuera:
            continue
        a = i
        while ps[a - 1].texto == "::" and ps[a - 2].tipo == "nom":
            a -= 2
        if ps[a - 1].texto in ("const", "static", "==", "!=", ".") or ps[i + 1].texto in ("==", "!=", "!", "=>", ":"):
            continue
        if ctx.padre[a] >= 0 and ctx.llamada(ctx.padre[a])[0] in {"t", "matches"} | reglas.funciones_ocultas:
            continue
        if ctx.constante(a):
            continue
        cambios.append((ps[a].ini, p.fin, "t!(" + texto[ps[a].ini : p.fin] + ")"))
    # Un cambio dentro de otro espera a la vuelta siguiente.
    cambios = [c for c in cambios if not any(o is not c and o[0] <= c[0] and c[1] <= o[1] for o in cambios)]
    for a, b, nuevo in sorted(cambios, reverse=True):
        texto = texto[:a] + nuevo + texto[b:]
    if cambios:
        return marca(texto, archivo, reglas, constantes)
    return texto, dudas


def constantes_de(texto, archivo, reglas):
    ctx = Contexto(texto)
    return {q[6:] for _, q in textos(ctx, reglas, archivo) if q.startswith("const:")}


def extrae(texto, archivo, reglas):
    """[(línea, plantilla)] de t!("…"), tf!("…"), constantes y tablas."""
    ctx = Contexto(texto)
    salida = []
    for i, p in enumerate(ctx.ps):
        if p.tipo == "cad" and i >= 3 and i not in ctx.fuera and ctx.ps[i - 1].texto == "(" and ctx.ps[i - 2].texto == "!" and ctx.ps[i - 3].texto in ("t", "tf"):
            salida.append((linea(texto, p.ini), valor(p.texto)))
    for i, que in textos(ctx, reglas, archivo):
        if que.startswith(("tabla:", "const:")):
            salida.append((linea(texto, ctx.ps[i].ini), valor(ctx.ps[i].texto)))
    return salida


def sueltas(texto, archivo, reglas):
    """[(línea, texto)] de un archivo que solo se cataloga."""
    ctx = Contexto(texto)
    return [(linea(texto, ctx.ps[i].ini), valor(ctx.ps[i].texto))
            for i, q in textos(ctx, reglas, archivo) if q == "suelta" or q.startswith(("tabla:", "const:"))]
