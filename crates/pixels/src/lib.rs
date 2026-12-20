//! Los bucles que tocan cada píxel de un fotograma. Aparte de `app` para
//! compilarlos a toda velocidad (`opt-level = 3`) mientras el resto de la
//! app se compila para ocupar poco (`[profile.release]` del Cargo.toml raíz).

pub mod hole;
pub mod scene;
pub mod still;
pub mod tiles;
pub mod video;

/// Una fila I420 a RGB (BT.601, rango limitado) por el vecino más cercano:
/// el píxel `i` de `out` sale de la columna `xs[i]` de `y` y de la mitad de
/// esa columna en `u` y `v`.
#[inline(never)]
pub fn i420_row(y: &[u8], u: &[u8], v: &[u8], xs: &[u16], out: &mut [[u8; 3]]) {
    for (px, &x) in out.iter_mut().zip(xs) {
        let x = usize::from(x);
        let c = 298 * (i32::from(y[x]) - 16) + 128;
        let d = i32::from(u[x / 2]) - 128;
        let e = i32::from(v[x / 2]) - 128;
        let channel = |n: i32| (n >> 8).clamp(0, 255) as u8;
        *px = [
            channel(c + 409 * e),
            channel(c - 100 * d - 208 * e),
            channel(c + 516 * d),
        ];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn i420_row_picks_columns_and_converts() {
        // Blanco, negro y el rojo puro de BT.601, al revés.
        let (y, u, v) = ([235, 235, 16, 16, 81, 81], [128, 128, 90], [128, 128, 240]);
        let mut out = [[7; 3]; 3];
        i420_row(&y, &u, &v, &[4, 2, 1], &mut out);
        assert_eq!(out, [[255, 0, 0], [0, 0, 0], [255, 255, 255]]);
    }
}
