//! Los bucles que tocan cada píxel de un fotograma. Aparte de `app` para
//! compilarlos a toda velocidad (`opt-level = 3`) mientras el resto de la
//! app se compila para ocupar poco (`[profile.release]` del Cargo.toml raíz).

pub mod hole;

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

/// Cambia cada canal por su valor en `table` (el oscurecido del fondo).
#[inline(never)]
pub fn tone(table: &[u8; 256], rgb: &mut [u8]) {
    for v in rgb {
        *v = table[usize::from(*v)];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tone_maps_every_channel() {
        let mut px = [0, 1, 128, 255];
        tone(&std::array::from_fn(|i| 255 - i as u8), &mut px);
        assert_eq!(px, [255, 254, 127, 0]);
    }

    #[test]
    fn i420_row_picks_columns_and_converts() {
        // Blanco, negro y el rojo puro de BT.601, al revés.
        let (y, u, v) = ([235, 235, 16, 16, 81, 81], [128, 128, 90], [128, 128, 240]);
        let mut out = [[7; 3]; 3];
        i420_row(&y, &u, &v, &[4, 2, 1], &mut out);
        assert_eq!(out, [[255, 0, 0], [0, 0, 0], [255, 255, 255]]);
    }
}
