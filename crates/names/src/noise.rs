//! Ruido determinista: la misma entrada da siempre el mismo dibujo.

pub fn hash(x: i32, y: i32, seed: i32) -> f32 {
    let mut h = (x as u32).wrapping_mul(0x9E37_79B1)
        ^ (y as u32).wrapping_mul(0x85EB_CA77)
        ^ (seed as u32).wrapping_mul(0xC2B2_AE3D);
    h = (h ^ (h >> 15)).wrapping_mul(0x2C1B_3C6D);
    h = (h ^ (h >> 12)).wrapping_mul(0x297A_2D39);
    h ^= h >> 15;
    (h >> 8) as f32 / (1u32 << 24) as f32
}

/// Ruido de valores suave, 0–1.
pub fn value(x: f32, y: f32, seed: i32) -> f32 {
    let (fx, fy) = (x.floor(), y.floor());
    let (ix, iy) = (fx as i32, fy as i32);
    let (tx, ty) = (x - fx, y - fy);
    let (tx, ty) = (tx * tx * (3.0 - 2.0 * tx), ty * ty * (3.0 - 2.0 * ty));
    let a = mix(hash(ix, iy, seed), hash(ix + 1, iy, seed), tx);
    let b = mix(hash(ix, iy + 1, seed), hash(ix + 1, iy + 1, seed), tx);
    mix(a, b, ty)
}

/// Tres octavas de `value`, 0–1.
pub fn fbm(x: f32, y: f32, seed: i32) -> f32 {
    0.54 * value(x, y, seed)
        + 0.29 * value(x * 2.03 + 7.1, y * 2.03 + 3.7, seed + 1)
        + 0.17 * value(x * 4.1 + 1.3, y * 4.1 + 9.2, seed + 2)
}

/// Hebras finas y curvas, 0–1: humo.
pub fn wisps(x: f32, y: f32, t: f32, seed: i32) -> f32 {
    let wx = fbm(x * 0.7, y * 0.7 + t * 0.5, seed + 10) - 0.5;
    let wy = fbm(x * 0.7 + 5.0, y * 0.7 + t * 0.5, seed + 20) - 0.5;
    let n = fbm(x + wx * 3.2, y + wy * 2.2 + t, seed + 30);
    let far = (n - 0.5).abs();
    let thread = (1.0 - far * 8.0).max(0.0);
    let veil = (1.0 - far * 4.0).max(0.0);
    // A ratos, nada: el humo va a jirones.
    let gaps = step(
        0.34,
        0.66,
        value(x * 0.8 + 9.0, y * 0.6 - t * 0.6, seed + 40),
    );
    (thread * thread * 0.85 + veil * 0.15) * gaps
}

pub fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// 0 por debajo de `a`, 1 por encima de `b`; también con `a` > `b`.
pub fn step(a: f32, b: f32, v: f32) -> f32 {
    let t = ((v - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}
