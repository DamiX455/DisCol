"""Los fondos vivos incluidos en DisCol, dibujados por código: originales y
casi negros. Los crea `python tools/bucles.py propios crates/app/res/fondos`."""
import numpy as np
from scipy import ndimage as ndi

from bucles import nubes, suave
from escenas import Escena

W, H = 2560, 1440
# Las medidas de los dibujos son para 576 de ancho.
Q = W / 576
Y, X = np.mgrid[0:H, 0:W].astype(np.float32)
TAU = 2 * np.pi


def rgb(*c):
    return np.array(c, np.float32)


def borroso(a, s):
    """Gaussiana ancha, calculada en pequeño."""
    k = max(1, int(s // 3))
    if k == 1:
        return ndi.gaussian_filter(a, (s, s) + (0,) * (a.ndim - 2))
    resto = (1,) * (a.ndim - 2)
    p = ndi.uniform_filter(a, (k, k) + resto, mode="nearest")[k // 2::k, k // 2::k]
    p = ndi.gaussian_filter(p, (s / k, s / k) + (0,) * (a.ndim - 2), mode="nearest")
    f = [a.shape[0] / p.shape[0], a.shape[1] / p.shape[1]] + list(resto)
    return ndi.zoom(p, f, order=1, mode="nearest", grid_mode=True)


def mancha(semilla, s, *, beta=2.2):
    """Nubes quietas de 0 a 1."""
    return nubes(1, H, W, beta, 1, semilla, s)[0]


def cielo(semilla, cuantas, hasta=1.0):
    """Estrellas: cada una, un punto redondo de su tamaño."""
    g = np.random.default_rng(semilla)
    o = np.zeros((H, W), np.float32)
    for x, y, luz, s in zip(g.uniform(8, W - 8, cuantas), g.uniform(8, H * hasta - 8, cuantas),
                            g.random(cuantas) ** 3 * 0.9 + 0.10, g.uniform(0.75, 1.5, cuantas)):
        s = s * (0.8 + luz * 0.9)
        r = int(s * 7 + 2)
        a, b = int(y), int(x)
        yy, xx = np.mgrid[a - r:a + r + 1, b - r:b + r + 1]
        d = (xx - x) ** 2 + (yy - y) ** 2
        z = luz * (np.exp(-d / (2 * s * s)) + 0.10 * np.exp(-d / (2 * (s * 2.8) ** 2)))
        ya, xa = max(a - r, 0), max(b - r, 0)
        yb, xb = min(a + r + 1, H), min(b + r + 1, W)
        o[ya:yb, xa:xb] += z[ya - a + r:yb - a + r, xa - b + r:xb - b + r]
    return o


def a_su_aire(semilla):
    """Una fase distinta en cada zona del cielo."""
    return np.random.default_rng(semilla).random((H // 8, W // 8), np.float32)


def aclara(f, k):
    """Sube las sombras y no quema las luces."""
    f = np.clip(f, 0, 1)
    return f * k / (1 + f * (k - 1))


def rayos(cx, cy, esc, filas):
    """Sigue cada rayo de esas filas por la curvatura de un agujero negro
    (geodésicas de Schwarzschild) y apunta dónde cruza el disco."""
    x, y = X[filas], Y[filas]
    n = x.size
    u, v = (x - cx) * esc, (cy - y) * esc
    inc = np.radians(8)
    ojo = np.array([0, np.sin(inc), -np.cos(inc)]) * 26.0
    frente = -ojo / 26
    der, arr = np.array([1.0, 0, 0]), np.cross(frente, [1.0, 0, 0])
    if arr[1] < 0:
        arr = -arr
    pos = np.broadcast_to(ojo, x.shape + (3,)).reshape(-1, 3).astype(np.float32)
    d = (frente * 26 + der * u[..., None] + arr * v[..., None]).reshape(-1, 3).astype(np.float32)
    d /= np.linalg.norm(d, axis=-1, keepdims=True)
    h2 = (np.cross(pos, d) ** 2).sum(-1)
    quien, vivo = np.arange(n), np.ones(n, bool)
    cruces, veces = [], np.zeros(n, int)
    while len(quien):
        r = np.linalg.norm(pos, axis=-1)
        dt = np.clip(r * 0.04, 0.02, 0.6)[:, None]
        d = d - 1.5 * pos * (h2 / r**5)[:, None] * dt
        nueva = pos + d * dt
        corta = np.flatnonzero(pos[:, 1] * nueva[:, 1] < 0)
        if len(corta):
            k = pos[corta, 1] / (pos[corta, 1] - nueva[corta, 1])
            p = pos[corta] + (nueva[corta] - pos[corta]) * k[:, None]
            rp = np.hypot(p[:, 0], p[:, 2])
            # A partir del tercer cruce la imagen es un hilo de puntos: lo
            # sustituye `anillo`.
            veces[quien[corta]] += 1
            en = (rp > 2.6) & (rp < 9.2) & (veces[quien[corta]] < 3)
            if en.any():
                cruces.append((quien[corta[en]], rp[en], np.arctan2(p[en, 2], p[en, 0])))
        r = np.linalg.norm(nueva, axis=-1)
        vivo[quien[r < 1.03]] = False
        sigue = (r >= 1.03) & ((r < 28) | ((nueva * d).sum(-1) < 0))
        pos, d, h2, quien = nueva[sigue], d[sigue], h2[sigue], quien[sigue]
    pix, r, fi = (np.concatenate(c) for c in zip(*cruces)) if cruces else (np.zeros(0, int), np.zeros(0), np.zeros(0))
    return pix, r, fi, vivo.reshape(x.shape)


def agujero():
    """Disco alrededor de un agujero negro."""
    cx, cy, esc = W * 0.5, H * 0.47, 15.5 / H
    paso = 90
    partes = [rayos(cx, cy, esc, slice(y, y + paso)) for y in range(0, H, paso)]
    pix = np.concatenate([p[0] + i * paso * W for i, p in enumerate(partes)])
    r, fi = (np.concatenate([p[k] for p in partes]) for k in (1, 2))
    vivo = np.concatenate([p[3] for p in partes])
    sombra = np.sqrt((~vivo).sum() / np.pi)
    dist = np.hypot(X - cx, Y - cy)
    anillo = np.exp(-((dist - sombra - 0.6 * Q) / (0.55 * Q)) ** 2) * (0.75 - 0.35 * (X - cx) / sombra)
    filas, cols = 480, 4096

    def textura(s, alto, ancho, k):
        a = np.random.default_rng(s).standard_normal((filas, cols)).astype(np.float32)
        a = ndi.gaussian_filter(a, (alto, ancho), mode="wrap")
        return a / a.std() * k

    vetas_ = textura(11, 1.3, 60, 0.45) + textura(12, 4, 130, 0.5) + textura(13, 14, 260, 0.55)
    q = (r - 2.6) / 6.6
    vetas = ndi.map_coordinates(vetas_, [q * (filas - 1), (fi / TAU % 1) * cols], order=1, mode="grid-wrap")
    base = np.exp(-q * 2.6) * suave(q * 9) * suave((1 - q) * 2.2)
    doppler = (1 + 0.55 * np.cos(fi + np.pi)) ** 1.6
    b = base * np.clip(0.55 + 0.5 * vetas, 0.05, 2.2) * doppler
    tono = rgb(1.0, 0.50, 0.17) * (1 - np.exp(-b * 2))[..., None] + rgb(0.9, 0.75, 0.55) * (b**2)[..., None] * 0.35
    luz = np.stack([np.bincount(pix, tono[:, k], H * W) for k in range(3)], -1).reshape(H, W, 3).astype(np.float32) * 0.8
    luz = ndi.gaussian_filter(luz, (0.6, 0.6, 0))
    # El disco pasa por delante del anillo.
    luz += (anillo * (1 - suave(luz.max(-1) * 3)))[..., None] * rgb(1.0, 0.66, 0.36) * 0.42
    halo = sum(borroso(luz, s * Q) * k for s, k in ((3, 0.25), (14, 0.35)))
    estrellas = cielo(21, 420) * ndi.gaussian_filter(vivo.astype(np.float32), 1)
    img = 1 - np.exp(-(luz + halo + estrellas[..., None] * rgb(0.75, 0.85, 1) * 0.9))
    e = Escena(aclara(img, 1.3))
    # Hacia dónde lleva el giro del disco cada punto de la imagen: el primer
    # cruce manda, y la velocidad sale de cómo cambian su radio y su ángulo.
    primero = np.unique(pix, return_index=True)[1]
    campo = np.zeros((3, H * W), np.float32)
    campo[:, pix[primero]] = r[primero], np.cos(fi[primero]), np.sin(fi[primero])
    hay = np.zeros(H * W, bool)
    hay[pix] = True
    hay = hay.reshape(H, W)[::4, ::4]
    rr, co, se = campo.reshape(3, H, W)[:, ::4, ::4]
    (ry, rx), (cy_, cx_), (sy, sx) = (np.gradient(c) for c in (rr, co, se))
    fx, fy = co * sx - se * cx_, co * sy - se * cy_
    det = fx * ry - fy * rx
    det = np.where(np.abs(det) < 1e-5, 1e-5, det)
    giro = (3.2 / np.maximum(rr, 2.6)) ** 1.5 * 0.05
    vx, vy = ry / det * giro, -rx / det * giro
    v = np.hypot(vx, vy) + 1e-6
    tope = np.minimum(v, 9) / v / 9 * ndi.binary_erosion(hay, iterations=2)
    vx, vy = (ndi.gaussian_filter(ndi.median_filter(c * tope, 5), 2) for c in (vx, vy))
    e.fluir(vx, vy, 110, 0.22)
    disco = ndi.gaussian_filter(hay.astype(np.float32), 6)
    e.manchas(disco, 0.30, 2.2, 0.10, 0.03)
    e.latir((1 - suave(disco * 4)) * ndi.gaussian_filter(vivo.astype(np.float32), 2)[::4, ::4], 0.55, 0.23, a_su_aire(5))
    return e


def agua():
    """Mar de noche con el reflejo roto de la luna."""
    hz = int(H * 0.40)
    g = np.random.default_rng(8)
    prof = 1 / np.clip((Y - hz + 1.5 * Q) / (H - hz), 0.004, 1)
    px, pz = (X - W * 0.62) / W * 9 * prof, prof * 5.2
    nx = np.zeros((H, W), np.float32)
    nz = np.zeros((H, W), np.float32)
    for i in range(96):
        k = g.uniform(0.6, 13) if i < 46 else g.uniform(10, 46)
        a = g.normal(np.pi / 2, 0.75)
        kx, kz = k * np.cos(a), k * np.sin(a)
        c = np.cos(kx * px + kz * pz + g.random() * TAU) * 0.30 / k**0.62 / (1 + (prof * k / 34 / Q * 1.6) ** 2)
        nx, nz = nx + c * kx * (1 if i < 46 else 0.5), nz + c * kz * (1 if i < 46 else 0.5)
    lejos = suave(1 - (prof - 1) / 60)
    luna = np.hypot(X - W * 0.62, Y - H * 0.15) / Q
    lado = (X - W * 0.62) / W * 5.2
    # Reflejo especular: la pendiente que enviaría la luna al ojo.
    brillo = np.exp(-((nx * 0.42 + lado) ** 2) * 5.5 - ((nz * 0.30 - 0.12) ** 2) * 2.2)
    destello = (brillo**2.6 * 0.95 + suave((brillo - 0.72) * 3) * 0.25) * (0.30 + 0.70 * lejos)
    mar = rgb(0.010, 0.022, 0.034) * (1 + nz * 0.55).clip(0.2, 3)[..., None]
    mar = mar + rgb(0.55, 0.70, 0.82) * (destello * (0.85 / (1 + (Y - hz).clip(0) / 90 / Q)))[..., None]
    nube = suave((mancha(5, 4, beta=2.0) - 0.36) * 2.0)
    mares = borroso(np.random.default_rng(6).standard_normal((H, W)).astype(np.float32), 3.2 * Q)
    mares = mares / mares.std()
    aire = rgb(0.013, 0.024, 0.038) * (0.5 + Y / hz)[..., None]
    aire = aire + rgb(0.30, 0.40, 0.50) * ((np.exp(-luna / 60) * 0.5 + np.exp(-luna / 13) * 0.6) * (0.35 + 0.9 * nube) * 0.95)[..., None]
    disco = suave((15 - luna) * 2)[..., None]
    aire = aire * (1 - disco) + rgb(0.78, 0.86, 0.92) * disco * ((1.0 - 0.30 * suave(0.5 + mares * 0.35)) * (1 - 0.25 * nube))[..., None]
    aire = aire + (cielo(31, 260, 0.39) * (1 - nube) * suave((luna - 30) / 60))[..., None] * 0.7
    k = suave((Y - hz + 2) / 4)[..., None]
    e = Escena(aclara(aire * (1 - k) + mar * k, 1.6))
    hondo = ((Y - hz) / (H - hz)).clip(0, 1)[::4, ::4]
    en_mar = suave((Y - hz) / 14)[::4, ::4]
    x = X[::4, ::4] / W
    fondo = np.sqrt(hondo + 0.05)
    rizo = mancha(71, 8)[::4, ::4]
    e.mecer(en_mar * (0.10 + 0.90 * hondo), 11, 3.5, 0.30, fondo * 9 + x * 2.0 + rizo)
    e.mecer(en_mar * (0.10 + 0.90 * hondo), 6, 2.5, -0.43, fondo * 14 - x * 3.1 + rizo * 2, 0.2)
    # Cada destello se enciende a su aire.
    via = borroso(destello, 5 * Q)[::4, ::4]
    e.latir(en_mar * suave(via * 8) * 0.9, 0.55, 0.55, fondo * 12 + mancha(72, 8, beta=1.0)[::4, ::4] * 4)
    alto = (1 - suave((Y - hz + 60) / 50))[::4, ::4]
    e.manchas(alto * suave((luna - 17) / 12)[::4, ::4], 0.75, 2.4, 0.07, 0.015)
    return e


def humo():
    """Humo de verdad: un fluido pequeño (advección, presión por FFT y
    remolinos) que sube desde abajo, y la corriente con la que sigue subiendo."""
    h, w = 450, 800
    y, x = np.mgrid[0:h, 0:w].astype(np.float32)
    vx, vy, den = (np.zeros((h, w), np.float32) for _ in range(3))
    mx, my = np.zeros((h, w), np.float32), np.zeros((h, w), np.float32)
    ky, kx = np.fft.fftfreq(h)[:, None] * TAU, np.fft.rfftfreq(w)[None] * TAU
    k2 = kx**2 + ky**2
    k2[0, 0] = 1
    aire = nubes(60, h, w, 2.0, 1.5, 45, 2)
    boca = np.exp(-(((y - h) / 22) ** 2))
    pasos, ultimos = 620, 40
    for i in range(pasos):
        t = i / 60
        chorro = sum(np.exp(-(((x - w * (c + 0.035 * np.sin(TAU * (v * t + c)))) / r) ** 2)) * f
                     for c, v, r, f in ((0.62, 1, 25, 1.0), (0.38, 2, 18, 0.6), (0.80, 1, 20, 0.7)))
        lleva = [y - vy, x - vx]
        den = (np.clip(ndi.map_coordinates(den, lleva, order=3, mode="grid-wrap"), 0, 2) * 0.994 + boca * chorro * 0.12) * suave(y / 80)
        vx, vy = (ndi.map_coordinates(c, lleva, order=1, mode="grid-wrap") * 0.995 for c in (vx, vy))
        vy -= den * 0.055
        n = aire[i % 60]
        vx += (np.roll(n, -2, 0) - np.roll(n, 2, 0)) * 0.9
        vy -= (np.roll(n, -2, 1) - np.roll(n, 2, 1)) * 0.9
        # Devuelve los remolinos pequeños que la advección borra.
        rot = np.gradient(vy, axis=1) - np.gradient(vx, axis=0)
        gy, gx = np.gradient(np.abs(rot))
        g = np.hypot(gx, gy) + 1e-4
        vx += gy / g * rot * 0.11
        vy -= gx / g * rot * 0.11
        fx, fy = np.fft.rfft2(vx), np.fft.rfft2(vy)
        div = (kx * fx + ky * fy) / k2
        vx = np.fft.irfft2(fx - kx * div, (h, w)).astype(np.float32)
        vy = np.fft.irfft2(fy - ky * div, (h, w)).astype(np.float32)
        freno = 1 / np.sqrt(1 + (vx**2 + vy**2) / 90)
        vx, vy = vx * freno, vy * freno
        if i >= pasos - ultimos:
            mx, my = mx + vx / ultimos, my + vy / ultimos
    # La boca queda fuera: el humo sale de la oscuridad.
    den = den * suave((h * 0.99 - y) / 110)
    d = ndi.zoom(ndi.gaussian_filter(den, 0.9), (H / h, W / w), order=3, mode="nearest", grid_mode=True).clip(0)
    # Luz desde la izquierda: se gasta al atravesar el humo.
    sombra = ndi.shift(borroso(d, 5 * Q), (4 * Q, 9 * Q), order=1, mode="nearest")
    luz = np.exp(-sombra * 1.7)
    o = 1 - np.exp(-d * 1.9)
    c = rgb(0.46, 0.55, 0.66) * (o * luz)[..., None] + rgb(0.17, 0.10, 0.26) * (o * (1 - luz))[..., None]
    e = Escena(aclara(c * 0.85 + rgb(0.006, 0.007, 0.010), 3.2))
    mx, my = (ndi.gaussian_filter(v, 5) for v in (mx, my))
    tope = np.percentile(np.hypot(mx, my), 99)
    k = np.minimum(1, tope / (np.hypot(mx, my) + 1e-6)) / tope * suave(ndi.gaussian_filter(den, 12) * 25)
    e.fluir(mx * k, my * k, 190, 0.17)
    sube = suave(ndi.gaussian_filter(den, 18) * 3) * suave(y / 120)
    e.humo(sube * 0.55, (17, 20, 25), 3.2, 0.03, -0.16, 1.5, 0.46, 0.45)
    return e


def brasas():
    """Chispas que suben de un fuego que queda fuera de la imagen."""
    alto = Y / H
    calor = mancha(52, 4, beta=1.2)
    c = (0.55 + 0.6 * (calor - 0.5)) * suave((alto - 0.42) / 0.75) ** 1.6
    img = rgb(0.34, 0.075, 0.016) * c[..., None] * 0.9 + rgb(0.008, 0.005, 0.005)
    e = Escena(aclara(1 - np.exp(-img), 1.4))
    y = alto[::8, ::8]
    e.humo(suave((y - 0.38) / 0.62) ** 1.4, (40, 11, 3), 2.6, 0.04, -0.22, 1.3, 0.40, 0.45)
    e.brillar(suave((y - 0.80) / 0.35), (17, 5, 1), 0.35, 0.21, X[::8, ::8] / W)
    abajo = 1 - suave((0.42 - y) / 0.40) * 0.75
    e.motas(110, (-0.1, 0.25, 1.0, 1.15), (76, 34, 9), (1.6, 3.6), (70, 150), 26, 18, 7.5, 1, abajo)
    e.motas(46, (-0.1, 0.35, 1.0, 1.2), (76, 46, 18), (2.6, 5.0), (110, 220), 40, 30, 5.5, 2, abajo)
    # Cerca de la cámara, desenfocadas.
    e.motas(12, (-0.1, 0.3, 1.0, 1.2), (30, 11, 3), (16, 34), (120, 230), 60, 40, 7, 3)
    return e


def niebla():
    """Pinar entre niebla, con la luz de la luna filtrada."""
    g = np.random.default_rng(61)
    lx, ly = W * 0.66, H * 0.20
    d = np.hypot(X - lx, Y - ly) / Q
    ang = np.arctan2(Y - ly, X - lx)
    frio = rgb(0.42, 0.56, 0.62)
    haces = sum(np.interp(ang / TAU % 1 * 2880, np.arange(2880), ndi.gaussian_filter1d(np.random.default_rng(70 + k).standard_normal(2880), s, mode="wrap") * np.sqrt(s) * 1.5)
                for k, s in enumerate((14, 34)))
    # Solo hacia abajo, entre los árboles.
    haz = suave(0.42 + haces * 0.24) * np.exp(-d / 230) * suave(d / 110) * suave((Y - ly) / Q / (d + 1) * 1.5 - 0.2)
    luz = np.exp(-d / 110) * 0.62 * 0.8 + np.exp(-((d / 15) ** 2)) * 0.40
    out = frio * (luz * 0.62 + haz * 0.24)[..., None] + rgb(0.008, 0.012, 0.015)
    brumas = []
    for k, (prof, alto, sep) in enumerate(((0.30, 70, 13), (0.55, 115, 25), (1.0, 190, 58))):
        suelo = H * (0.66 + 0.30 * prof) + ndi.gaussian_filter1d(g.standard_normal(W), 40 * Q, mode="wrap") * 60 * prof * Q * 2
        m = suave((Y - suelo) / 3 + 0.5)
        x = -10.0 * Q
        while x < W + 20 * Q:
            a = alto * g.uniform(0.55, 1.15) * Q
            pie = suelo[int(np.clip(x, 0, W - 1))] + 6 * Q
            ya, yb = max(0, int(pie - a) - 3), min(H, int(pie + 4 * Q))
            xa, xb = max(0, int(x - a * 0.30)), min(W, int(x + a * 0.30))
            if ya < yb and xa < xb:
                yy, xx = Y[ya:yb, xa:xb], X[ya:yb, xa:xb]
                q = np.clip((yy - (pie - a)) / a, 0, 1)
                lado = np.sign(xx - x)
                # Ramas: pisos que cuelgan, cada uno con puntas irregulares.
                pisos = a / Q / (4.2 + 4.5 * prof)
                piso = q * pisos + 0.16 * np.sin(q * 41 + x + lado)
                diente = 0.50 + 0.50 * (piso % 1) ** 0.8
                punta = np.interp(yy.ravel() + lado.ravel() * 997, np.arange(-1000, H + 1000), ndi.gaussian_filter1d(g.standard_normal(H + 2000), 1.6) * 2).reshape(yy.shape)
                ancho = a * 0.19 * q**0.9 * diente * (1 + 0.16 * punta) + 0.7 * Q * suave(q * 8)
                eje = x + 1.5 * Q * np.sin(q * 5 + x)
                m[ya:yb, xa:xb] = np.maximum(m[ya:yb, xa:xb], suave((ancho - np.abs(xx - eje)) / 2.2 + 0.5) * (yy > pie - a) * (yy < pie + 3 * Q))
            x += sep * g.uniform(0.55, 1.5) * Q
        m = ndi.gaussian_filter(m, 0.5 + (1 - prof) * 2)
        arbol = frio * (0.055 * (1 - prof) ** 1.2 * np.exp(-d / 260))[..., None] + 0.004
        out = out * (1 - m[..., None]) + arbol * m[..., None]
        bruma = np.exp(-(((Y - H * (0.62 + 0.14 * k)) / (H * 0.20)) ** 2)) * (0.35 + np.exp(-d / 220)) * (0.40 - 0.16 * prof)
        out = out + frio * (bruma * 0.45 * (0.5 + mancha(62 + k, 4)))[..., None]
        brumas.append(bruma)
    e = Escena(aclara(out, 2.1))
    tono = np.array([17, 23, 25.5])
    e.humo(suave(brumas[0] * 2.4)[::8, ::8], tono * 1.5, 2.4, 0.075, 0.0, 0.9, 0.42, 0.5)
    e.humo(suave((brumas[1] + brumas[2]) * 2.0)[::8, ::8], tono * 1.3, 1.6, -0.05, 0.008, 1.0, 0.40, 0.5)
    e.latir(suave(haz * 5)[::8, ::8], 0.32, 0.07, (ang / TAU * 9)[::8, ::8])
    e.latir(suave(haz * 5)[::8, ::8], 0.22, -0.11, (ang / TAU * 17)[::8, ::8])
    e.motas(34, (0.25, 0.2, 1.0, 0.95), (40, 52, 57), (1.8, 4.0), (3, 16), 30, 8, 12, 4, suave(haz * 5 + 0.15)[::8, ::8])
    return e


def aurora():
    """Cortinas de aurora tras una sierra, con su reflejo en un lago."""
    g = np.random.default_rng(81)
    hz = int(H * 0.74)
    perfil = np.zeros(W)
    for o in range(10):
        k = 2**o
        perfil += np.interp(np.arange(W), np.linspace(0, W, 3 * k + 2), g.uniform(-1, 1, 3 * k + 2)) / k**0.95
    cumbre = hz - 8 * Q - (perfil - perfil.min()) / np.ptp(perfil) * 40 * Q
    monte = suave((Y - cumbre + 1) / 2)
    cielo_ = cielo(82, 420, 0.7)
    out = rgb(0.007, 0.012, 0.022) * (0.6 + Y / H)[..., None] + (cielo_ * 0.6)[..., None] * rgb(0.8, 0.9, 1)
    tonos = [(rgb(0.10, 0.62, 0.42), rgb(0.22, 0.16, 0.58)), (rgb(0.08, 0.50, 0.50), rgb(0.35, 0.12, 0.50)), (rgb(0.10, 0.55, 0.34), rgb(0.12, 0.25, 0.55))]
    xs = np.arange(W, dtype=np.float32)
    u = xs / W * TAU
    velo = np.zeros((H, W), np.float32)
    for c in range(3):
        f = g.random(4) * TAU
        raya = 0
        for s, k in ((1.2, 0.30), (2.6, 0.42), (9, 0.50), (30, 0.45)):
            n = ndi.gaussian_filter1d(np.random.default_rng(90 + c * 7 + int(s)).standard_normal(W), s * Q, mode="wrap")
            raya = raya + n / n.std() * k * 0.6
        pie = H * (0.56 - 0.10 * c) + 26 * Q * np.sin(u * 1.2 + f[0]) + 11 * Q * np.sin(u * 3 + f[1]) + 5 * Q * np.sin(u * 7 + f[2])
        fuerza = np.clip(0.55 + 0.42 * raya, 0.05, 1.6) * (0.62 + 0.38 * np.sin(u + f[3]))
        q = (pie - Y) / (H * 0.40)
        v = np.where(q > 0, np.exp(-q * 3.1) * suave(q * 9 + 0.25), suave(1 + q * 14) * 0.15) * fuerza
        bajo, alto = tonos[c]
        m = suave(q * 1.35)[..., None]
        out = out + (bajo * (1 - m) + alto * m) * v[..., None] * (0.92 - 0.16 * c)
        velo += v
    out = out * (1 - monte[..., None]) + rgb(0.004, 0.009, 0.013) * monte[..., None]
    # Lago: el cielo al revés, ondulado y apagado.
    hondo = (Y - hz).clip(0) / Q
    rizo = (1 + hondo / 22) * (np.sin(TAU * np.sqrt(hondo) * 1.9 + np.sin(X / 47 / Q) * 1.3) + 0.5 * np.sin(TAU * np.sqrt(hondo) * 4.3 + X / 31 / Q))
    c = [2 * hz - Y + rizo * 0.6 * Q, X + rizo * 1.5 * Q]
    esp = np.stack([ndi.map_coordinates(out[..., k], c, order=1, mode="nearest") for k in range(3)], -1)
    k = suave((Y - hz) / 5)[..., None]
    e = Escena(aclara(out * (1 - k) + esp * k * 0.72, 3.4))
    s = slice(None, None, 4)
    luces = suave(velo * 4)[s, s] * (1 - ndi.maximum_filter(monte[s, s], 5))
    x, y = X[s, s] / W, Y[s, s] / H
    e.mecer(luces, 26, 5, 0.085, x * 2.0 + y * 0.35)
    e.mecer(luces, 11, 3, -0.17, x * 5.0 + y * 0.5)
    e.manchas(luces, 0.38, 2.6, 0.13, 0.01)
    lago = suave((Y[s, s] - hz) / 12)
    prof = np.sqrt(hondo[s, s] / (H - hz) * Q + 0.03)
    e.mecer(lago, 7, 2.5, -0.35, prof * 8 + np.sin(x * 12) * 0.2)
    e.manchas(lago, 0.30, 2.6, 0.13, 0.01)
    # Solo las estrellas: en el cielo difuso, cada una a su aire serían cuadros.
    astros = suave(ndi.maximum_filter(cielo_, 9)[s, s] * 3)
    e.latir(astros * (1 - luces) * (1 - suave(monte[s, s] + lago)), 0.5, 0.21, a_su_aire(6))
    return e


ESCENAS = {f.__name__: f for f in (agujero, agua, humo, brasas, niebla, aurora)}


def todos(carpeta, solo=()):
    carpeta.mkdir(parents=True, exist_ok=True)
    for nombre, escena in ESCENAS.items():
        if not solo or nombre in solo:
            escena().escribir(carpeta / f"{nombre}.bucle", 95)
