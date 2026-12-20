"""Los fondos vivos incluidos en DisCol, dibujados por código: originales y
casi negros. Los crea `python tools/bucles.py propios crates/app/res/fondos`."""
import numpy as np
from scipy import ndimage as ndi

from bucles import escribir, motas, nubes, onda, suave

W, H, N, FPS, CALIDAD = 576, 324, 60, 10, 32
Y, X = np.mgrid[0:H, 0:W].astype(np.float32)
TAU = 2 * np.pi


def rgb(*c):
    return np.array(c, np.float32)


def cielo(semilla, cuantas, hasta=1.0):
    """Estrellas fijas con parpadeo propio: t -> luz."""
    g = np.random.default_rng(semilla)
    x, y = g.integers(2, W - 2, cuantas), g.integers(2, max(3, int(H * hasta)) - 2, cuantas)
    luz, fase, veces = g.random(cuantas) ** 3 * 0.85 + 0.12, g.random(cuantas), g.integers(1, 4, cuantas)

    def pinta(t):
        o = np.zeros((H, W), np.float32)
        np.add.at(o, (y, x), luz * (0.65 + 0.35 * np.sin(TAU * (veces * t + fase))))
        return o + ndi.gaussian_filter(o, 1.1) * 2.2

    return pinta


def agujero():
    """Disco alrededor de un agujero negro: cada rayo se curva de verdad
    (geodésicas de Schwarzschild) y se apunta dónde cruza el disco."""
    cx, cy, esc = W * 0.5, H * 0.47, 15.5 / H
    u, v = (X - cx) * esc, (cy - Y) * esc
    inc = np.radians(8)
    ojo = np.array([0, np.sin(inc), -np.cos(inc)]) * 26.0
    frente = -ojo / 26
    der, arr = np.array([1.0, 0, 0]), np.cross(frente, [1.0, 0, 0])
    if arr[1] < 0:
        arr = -arr
    pos = np.broadcast_to(ojo, (H, W, 3)).reshape(-1, 3).astype(np.float32)
    d = (frente * 26 + der * u[..., None] + arr * v[..., None]).reshape(-1, 3).astype(np.float32)
    d /= np.linalg.norm(d, axis=-1, keepdims=True)
    h2 = (np.cross(pos, d) ** 2).sum(-1)
    quien = np.arange(H * W)
    vivo = np.ones(H * W, bool)
    cruces, veces = [], np.zeros(H * W, int)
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
    vivo = vivo.reshape(H, W)
    # Los cruces de cada rayo, juntos: (píxel, radio, ángulo).
    todo = [np.concatenate(c) for c in zip(*cruces)]
    sombra = np.sqrt((~vivo).sum() / np.pi)
    anillo = np.exp(-((np.hypot(X - cx, Y - cy) - sombra - 0.6) / 0.75) ** 2) * (0.75 - 0.35 * (X - cx) / sombra)
    filas, cols = 96, 512

    def textura(s, m):
        a = np.random.default_rng(s).standard_normal((filas, cols // m))
        a = np.tile(a, (1, m))
        return (ndi.gaussian_filter(a, (1.1, 9), mode="wrap") * 5 + ndi.gaussian_filter(a, (3, 24), mode="wrap") * 14)

    capas = [(textura(11, 4), 2 / 4, 1), (textura(12, 4), 1 / 4, 2)]
    stars = cielo(21, 260)

    def frame(i):
        t = i / N
        pix, r, fi = todo
        q = (r - 2.6) / 6.6
        vetas = 0
        for tex, giro, cual in capas:
            w = 1 - q if cual == 1 else q
            c = [q * (filas - 1), ((fi / TAU + giro * t) % 1) * cols]
            vetas = vetas + w * ndi.map_coordinates(tex, c, order=1, mode="grid-wrap")
        base = np.exp(-q * 2.6) * suave(q * 9) * suave((1 - q) * 2.2)
        doppler = (1 + 0.55 * np.cos(fi + np.pi)) ** 1.6
        b = base * np.clip(0.55 + 0.5 * vetas, 0.05, 2.2) * doppler
        tono = rgb(1.0, 0.50, 0.17) * (1 - np.exp(-b * 2))[..., None] + rgb(0.9, 0.75, 0.55) * (b**2)[..., None] * 0.35
        luz = np.stack([np.bincount(pix, tono[:, k], H * W) for k in range(3)], -1).reshape(H, W, 3) * 0.8
        luz += anillo[..., None] * rgb(1.0, 0.66, 0.36) * 0.42
        halo = sum(ndi.gaussian_filter(luz, (s, s, 0)) * k for s, k in ((3, 0.25), (14, 0.35)))
        return 1 - np.exp(-(luz + halo * (0.95 + 0.12 * onda(t)) + (stars(t) * vivo)[..., None] * rgb(0.75, 0.85, 1) * 0.75))

    return frame


def agua():
    """Mar de noche con el reflejo roto de la luna."""
    hz = int(H * 0.40)
    g = np.random.default_rng(8)
    prof = 1 / np.clip((Y - hz + 1.5) / (H - hz), 0.004, 1)
    px, pz = (X - W * 0.62) / W * 9 * prof, prof * 5.2
    olas = []
    for _ in range(46):
        k = g.uniform(0.6, 13)
        a = g.normal(np.pi / 2, 0.75)
        olas.append((k * np.cos(a), k * np.sin(a), g.random() * TAU, max(1, round(0.9 * np.sqrt(k))), 0.30 / k**0.62))
    stars = cielo(31, 150, 0.39)
    luna = np.hypot(X - W * 0.62, (Y - H * 0.15))
    nub = nubes(N, H, W, 2.6, 0.7, 5)
    mares = ndi.gaussian_filter(np.random.default_rng(6).standard_normal((H, W)), 3.2) * 10
    lejos = suave(1 - (prof - 1) / 60)

    def frame(i):
        t = i / N
        nx = nz = 0
        for kx, kz, f, n, a in olas:
            c = np.cos(kx * px + kz * pz + f + TAU * n * t) * a / (1 + (prof * np.hypot(kx, kz) / 34) ** 2)
            nx, nz = nx + c * kx, nz + c * kz
        # Reflejo especular: la pendiente que enviaría la luna al ojo.
        lado = (X - W * 0.62) / W * 3.4
        brillo = np.exp(-((nx * 0.42 + lado) ** 2) * 5.5 - ((nz * 0.30 - 0.12) ** 2) * 2.2)
        destello = (brillo**2.6 * 0.95 + suave((brillo - 0.72) * 3) * 0.25) * (0.30 + 0.70 * lejos)
        agua_ = rgb(0.010, 0.022, 0.034) * (1 + nz * 0.55).clip(0.2, 3)[..., None]
        agua_ = agua_ + rgb(0.55, 0.70, 0.82) * (destello * (0.85 / (1 + (Y - hz).clip(0) / 90)))[..., None]
        nube = suave((nub[i] - 0.38) * 2.2)
        aire = rgb(0.013, 0.024, 0.038) * (0.5 + Y / hz)[..., None]
        aire = aire + rgb(0.30, 0.40, 0.50) * ((np.exp(-luna / 60) * 0.5 + np.exp(-luna / 13) * 0.6) * (0.35 + 0.9 * nube) * 0.75)[..., None]
        aire = aire + rgb(0.80, 0.84, 0.86) * (suave(15 - luna) * (0.80 - 0.22 * suave(0.5 + mares)) * (1 - 0.5 * nube))[..., None]
        aire = aire + (stars(t) * (1 - nube) * suave((luna - 30) / 60))[..., None] * 0.7
        k = suave((Y - hz + 1) / 2)[..., None]
        return aire * (1 - k) + agua_ * k

    return frame


def humo():
    """Humo de verdad: un fluido pequeño (advección, presión por FFT y
    remolinos) que sube desde abajo. El final se funde con el principio."""
    h, w, cruce, antes = 180, 320, 24, 260
    y, x = np.mgrid[0:h, 0:w].astype(np.float32)
    vx, vy, den = (np.zeros((h, w), np.float32) for _ in range(3))
    ky, kx = np.fft.fftfreq(h)[:, None] * TAU, np.fft.rfftfreq(w)[None] * TAU
    k2 = kx**2 + ky**2
    k2[0, 0] = 1
    aire = nubes(N, h, w, 2.0, 1.5, 45, 1)
    boca = np.exp(-(((y - h * 1.0) / 9) ** 2))

    def lleva(c, orden=1):
        return ndi.map_coordinates(c, [y - vy, x - vx], order=orden, mode="grid-wrap")

    fotos = []
    for i in range(antes + N + cruce):
        t = i / N
        chorro = sum(np.exp(-(((x - w * (c + 0.035 * np.sin(TAU * (v * t + c)))) / r) ** 2)) * f
                     for c, v, r, f in ((0.60, 1, 10, 1.0), (0.40, 2, 7, 0.6), (0.79, 1, 8, 0.7)))
        den = (np.clip(lleva(den, 3), 0, 2) * 0.990 + boca * chorro * 0.16) * suave(y / 34)
        vx, vy = lleva(vx) * 0.994, lleva(vy) * 0.994
        vy -= den * 0.040
        n = aire[i % N]
        vx += (np.roll(n, -2, 0) - np.roll(n, 2, 0)) * 0.40
        vy -= (np.roll(n, -2, 1) - np.roll(n, 2, 1)) * 0.40
        # Devuelve los remolinos pequeños que la advección borra.
        rot = np.gradient(vy, axis=1) - np.gradient(vx, axis=0)
        gy, gx = np.gradient(np.abs(rot))
        g = np.hypot(gx, gy) + 1e-4
        vx += gy / g * rot * 0.08
        vy -= gx / g * rot * 0.08
        fx, fy = np.fft.rfft2(vx), np.fft.rfft2(vy)
        div = (kx * fx + ky * fy) / k2
        vx = np.fft.irfft2(fx - kx * div, (h, w)).astype(np.float32)
        vy = np.fft.irfft2(fy - ky * div, (h, w)).astype(np.float32)
        freno = 1 / np.sqrt(1 + (vx**2 + vy**2) / 40)
        vx, vy = vx * freno, vy * freno
        if i >= antes:
            fotos.append(ndi.zoom(den, (H / h, W / w), order=3, mode="nearest", grid_mode=True).clip(0))

    def frame(i):
        d = fotos[i]
        if i < cruce:
            a = suave((i + 1) / (cruce + 1))
            d = d * a + fotos[N + i] * (1 - a)
        # Luz desde la izquierda: se gasta al atravesar el humo.
        sombra = ndi.shift(ndi.gaussian_filter(d, 5), (4, 9), order=1, mode="nearest")
        luz = np.exp(-sombra * 1.7)
        o = 1 - np.exp(-d * 1.9)
        c = rgb(0.46, 0.55, 0.66) * (o * luz)[..., None] + rgb(0.17, 0.10, 0.26) * (o * (1 - luz))[..., None]
        return c * 0.85 + rgb(0.006, 0.007, 0.010)

    return frame


def brasas():
    """Chispas que suben de un fuego que queda fuera de la imagen."""
    g = np.random.default_rng(51)
    n = 95
    x0, fase, z = g.random(n) * W, g.random(n), g.random(n) ** 1.6
    amp, veces, fi = g.uniform(6, 34, n), g.integers(1, 3, n), g.random(n) * TAU
    viento = g.uniform(10, 80, n)
    calor = nubes(N, H, W, 2.2, 1.6, 52)
    altura = suave((Y / H - 0.35) / 0.75)

    def punto(o, x, y, s, luz):
        r = int(s * 3 + 2)
        xa, xb, ya, yb = max(int(x) - r, 0), min(int(x) + r, W), max(int(y) - r, 0), min(int(y) + r, H)
        if xa < xb and ya < yb:
            o[ya:yb, xa:xb] += luz * np.exp(-((X[ya:yb, xa:xb] - x) ** 2 + (Y[ya:yb, xa:xb] - y) ** 2) / (2 * s * s))

    def frame(i):
        t = i / N
        nit, des = np.zeros((H, W), np.float32), np.zeros((H, W), np.float32)
        for j in range(n):
            for e in range(5):
                p = (t + fase[j] - e * 0.0035) % 1
                y = H * 1.04 - p * H * (0.55 + 0.75 * z[j])
                x = x0[j] + amp[j] * np.sin(TAU * veces[j] * p + fi[j]) * (0.3 + p) + viento[j] * p
                vida = suave(p * 12) * suave((1 - p) * 1.7) * (0.75 + 0.25 * np.sin(TAU * 7 * p + fi[j]))
                punto(des if z[j] > 0.62 else nit, x, y, 0.75 + z[j] * (3.4 if z[j] > 0.62 else 1.1), vida * (0.10 if z[j] > 0.62 else 0.42))
        c = suave((calor[i] - 0.30) * 1.7) * altura
        out = rgb(0.34, 0.075, 0.016) * (c * altura)[..., None] * 0.85
        out = out + rgb(1, 0.42, 0.10) * (nit + ndi.gaussian_filter(nit, 5) * 1.6 + des)[..., None]
        return 1 - np.exp(-(out + rgb(1, 0.85, 0.6) * (nit**2)[..., None] * 0.6 + rgb(0.008, 0.005, 0.005)))

    return frame


def niebla():
    """Pinar entre niebla, con la luz de la luna filtrada."""
    g = np.random.default_rng(61)
    capas = []
    for prof, alto, sep in ((0.30, 70, 15), (0.55, 115, 27), (1.0, 190, 58)):
        m = np.zeros((H, W), np.float32)
        suelo = H * (0.66 + 0.30 * prof) + ndi.gaussian_filter1d(g.standard_normal(W), 40, mode="wrap") * 60 * prof
        m[Y > suelo] = 1
        x = -10.0
        while x < W + 20:
            a = alto * g.uniform(0.55, 1.15)
            pie = suelo[int(np.clip(x, 0, W - 1))] + 6
            # Ramas: el ancho crece hacia abajo a dientes irregulares.
            q = np.clip((Y - (pie - a)) / a, 0, 1)
            dientes = 0.62 + 0.38 * ((q * a / (4 + 5 * prof)) % 1) + 0.10 * np.sin(q * 60 + x)
            m[(np.abs(X - x - 1.5 * np.sin(q * 5 + x)) < a * 0.19 * q**0.9 * dientes + 0.7) & (Y > pie - a) & (Y < pie + 3)] = 1
            x += sep * g.uniform(0.55, 1.5)
        capas.append((prof, ndi.gaussian_filter(m, 0.45 + (1 - prof) * 0.5)))
    lx, ly = W * 0.66, H * 0.20
    d = np.hypot(X - lx, Y - ly)
    ang = np.arctan2(Y - ly, X - lx)
    ns = [nubes(N, H, W, 2.3, 1.5, 62 + k) for k in range(3)]
    rayo = [ndi.gaussian_filter1d(np.random.default_rng(70 + k).standard_normal(720), 7, mode="wrap") * 3.2 for k in (0, 1)]
    polvo = motas(N, H, W, 26, 71, (0.05, 0.22), (0.6, 1.1), 12)
    frio = rgb(0.42, 0.56, 0.62)

    def frame(i):
        t = i / N
        velo = suave((ns[2][i] - 0.2) * 1.5)
        luz = np.exp(-d / 110) * 0.62 * (0.55 + 0.6 * velo) + np.exp(-((d / 15) ** 2)) * 0.40
        rr = sum(np.interp((ang / TAU % 1) * 720 + s * 5 * onda(t, 1, k / 3), np.arange(720), r) for k, (r, s) in enumerate(zip(rayo, (1, -1))))
        # Solo hacia abajo, entre los árboles.
        haz = suave(0.40 + rr * 0.26) * np.exp(-d / 230) * suave(d / 110) * suave((Y - ly) / (d + 1) * 1.5 - 0.2)
        out = frio * (luz * 0.62 + haz * 0.26)[..., None] + rgb(0.008, 0.012, 0.015)
        for k, (prof, m) in enumerate(capas):
            bruma = suave((ns[k][i] - 0.30) * 2.4) * np.exp(-(((Y - H * (0.62 + 0.14 * k)) / (H * 0.20)) ** 2))
            arbol = frio * (0.055 * (1 - prof) ** 1.2 * np.exp(-d / 260))[..., None] + 0.004
            out = out * (1 - m[..., None]) + arbol * m[..., None]
            out = out + frio * (bruma * (0.40 - 0.16 * prof) * (0.35 + np.exp(-d / 220)))[..., None]
        return out + frio * (polvo(t) * (haz + 0.1))[..., None] * 0.7

    return frame


def aurora():
    """Cortinas de aurora tras una sierra, con su reflejo en un lago."""
    g = np.random.default_rng(81)
    hz = int(H * 0.74)
    perfil = np.zeros(W)
    for o in range(7):
        k = 2**o
        perfil += np.interp(np.arange(W), np.linspace(0, W, 3 * k + 2), g.uniform(-1, 1, 3 * k + 2)) / k**0.95
    cumbre = hz - 8 - (perfil - perfil.min()) / np.ptp(perfil) * 40
    monte = suave((Y - cumbre + 0.7) / 1.4)
    stars = cielo(82, 230, 0.7)
    cortinas = []
    for c in range(3):
        cortinas.append((H * (0.56 - 0.10 * c), g.random(4) * TAU, [ndi.gaussian_filter1d(np.random.default_rng(90 + c * 3 + j).standard_normal(W), 2.6 + 5 * j, mode="wrap") * (1.6 + 1.3 * j) for j in (0, 1)]))
    tonos = [(rgb(0.10, 0.62, 0.42), rgb(0.22, 0.16, 0.58)), (rgb(0.08, 0.50, 0.50), rgb(0.35, 0.12, 0.50)), (rgb(0.10, 0.55, 0.34), rgb(0.12, 0.25, 0.55))]
    xs = np.arange(W)

    def frame(i):
        t = i / N
        out = rgb(0.007, 0.012, 0.022) * (0.6 + Y / H)[..., None] + (stars(t) * 0.6)[..., None] * rgb(0.8, 0.9, 1)
        for c, (y0, f, (fino, ancho)) in enumerate(cortinas):
            pie = y0 + 26 * np.sin(xs / W * TAU * 1.2 + f[0] + 0.7 * onda(t, 1, 0.1 * c)) + 11 * np.sin(xs / W * TAU * 3 + f[1] + TAU * t)
            s = 14 * np.sin(xs / W * TAU * 2 + f[2] + TAU * t) + 5 * np.sin(xs / W * TAU * 5 - TAU * t)
            raya = np.interp(xs + s, xs, fino, period=W) * 0.5 + np.interp(xs - 1.6 * s, xs, ancho, period=W) * 0.6
            fuerza = np.clip(0.55 + 0.42 * raya, 0.06, 1.5) * (0.55 + 0.45 * np.sin(xs / W * TAU + f[3] + TAU * t * (1 if c % 2 else -1)))
            q = (pie - Y) / (H * 0.40)
            v = np.where(q > 0, np.exp(-q * 3.1) * suave(q * 9 + 0.25), suave(1 + q * 14) * 0.15)
            bajo, alto = tonos[c]
            m = suave(q * 1.35)[..., None]
            out = out + (bajo * (1 - m) + alto * m) * (v * fuerza)[..., None] * (0.92 - 0.16 * c)
        out = out * (1 - monte[..., None]) + rgb(0.004, 0.009, 0.013) * monte[..., None]
        # Lago: el cielo al revés, ondulado y apagado.
        y = 2 * hz - Y
        rizo = (1 + (Y - hz).clip(0) / 22) * np.sin(TAU * (np.sqrt((Y - hz).clip(0)) * 1.9 - 2 * t) + np.sin(X / 47 + TAU * t) * 1.3)
        esp = np.stack([ndi.map_coordinates(out[..., k], [y + rizo * 0.6, X + rizo * 1.5], order=1, mode="nearest") for k in range(3)], -1)
        k = suave((Y - hz) / 1.5)[..., None]
        return out * (1 - k) + esp * k * 0.72

    return frame


ESCENAS = {"agujero": agujero, "agua": agua, "humo": humo, "brasas": brasas, "niebla": niebla, "aurora": aurora}


# El mar tiene mucho detalle que cambia: más compresión.
CALIDADES = {"agua": 22}
# Luz extra: DisCol los oscurece y encima va el velo de los paneles.
LUZ = {"agujero": 1.3, "agua": 1.6, "humo": 2.4, "brasas": 1.4, "niebla": 2.1, "aurora": 2.0}


def aclara(f, k):
    """Sube las sombras y no quema las luces."""
    f = np.clip(f, 0, 1)
    return f * k / (1 + f * (k - 1))


def todos(carpeta, solo=()):
    carpeta.mkdir(parents=True, exist_ok=True)
    for nombre, escena in ESCENAS.items():
        if not solo or nombre in solo:
            frame = escena()
            escribir(carpeta / f"{nombre}.bucle", (aclara(frame(i), LUZ[nombre]) for i in range(N)), FPS, CALIDADES.get(nombre, CALIDAD))

