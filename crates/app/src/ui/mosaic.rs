//! Reparto de las imágenes de un mensaje en un mosaico. Prueba las formas que
//! admite cada número de imágenes y se queda con la que menos recorta: así se
//! ven más y no se descodifica lo que luego no cabe. Solo cuentas, sin ventana
//! ni red; el dibujo está en `components/mosaic.slint`.

/// Ancho del mosaico y hueco entre casillas, en px lógicos.
pub const WIDTH: u32 = 400;
pub const GAP: u32 = 5;
/// Casillas a la vista como mucho; el resto cuenta en el «+N».
pub const SHOWN: usize = 4;
/// Ancho y alto mínimos de una casilla, salvo que no quepan todas.
const NARROW: f64 = 92.0;
const LOW: f64 = 72.0;
/// Diferencia de recorte, en px, que no justifica cambiar de forma.
const EVEN: f64 = 1500.0;

/// Casilla de una imagen dentro del mosaico, en px lógicos. Con `w` 0 la
/// imagen no cabe: solo cuenta en el «+N» de la última.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Tile {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
    pub more: u16,
}

/// Una forma: filas de arriba abajo o columnas de izquierda a derecha, con
/// cuántas imágenes seguidas lleva cada una.
enum Shape {
    Rows(&'static [usize]),
    Columns(&'static [usize]),
}
use Shape::{Columns, Rows};

/// Formas y alto mínimo y máximo de 2, 3 y 4 imágenes. A igual recorte gana la
/// primera: la grande a la izquierda, como en la maqueta.
fn shapes(shown: usize) -> (&'static [Shape], f64, f64) {
    match shown {
        2 => (&[Rows(&[2]), Rows(&[1, 1])], 132.0, 240.0),
        3 => (&[Columns(&[1, 2]), Rows(&[1, 2]), Rows(&[3])], 200.0, 240.0),
        _ => (
            &[Columns(&[1, 3]), Rows(&[2, 2]), Rows(&[1, 3])],
            226.0,
            264.0,
        ),
    }
}

/// Ancho entre alto; sin medidas, 4:3.
fn ratio(&(w, h): &(u32, u32)) -> f64 {
    if w == 0 || h == 0 {
        4.0 / 3.0
    } else {
        f64::from(w) / f64::from(h)
    }
}

/// Corta `total` en trozos proporcionales a `weights`, con el hueco entre
/// ellos y sin que ninguno baje de `least`. Devuelve dónde empieza y cuánto
/// mide cada uno; juntos llegan justo al final.
fn cut(total: u32, weights: &[f64], least: f64) -> Vec<(u32, u32)> {
    let n = weights.len();
    let room = f64::from(total - GAP * (n as u32 - 1));
    let least = least.min(room / n as f64);
    let mut size = vec![0.0; n];
    // Quien no llega al mínimo lo recibe; el resto se reparte lo que queda.
    for _ in 0..n {
        let fixed = size.iter().filter(|s| **s > 0.0).count() as f64;
        let free: f64 = (0..n).filter(|i| size[*i] == 0.0).map(|i| weights[i]).sum();
        let left = room - fixed * least;
        let short = (0..n).find(|&i| size[i] == 0.0 && left * weights[i] / free < least);
        match short {
            Some(i) => size[i] = least,
            None => {
                for i in 0..n {
                    if size[i] == 0.0 {
                        size[i] = left * weights[i] / free;
                    }
                }
                break;
            }
        }
    }
    let (mut at, mut out) = (0.0, Vec::with_capacity(n));
    for (i, s) in size.iter().enumerate() {
        let (from, to) = (at, at + s);
        at = to;
        let gap = GAP * i as u32;
        out.push((
            from.round() as u32 + gap,
            to.round() as u32 - from.round() as u32,
        ));
    }
    out
}

/// Las casillas de una forma para estas proporciones.
fn place(shape: &Shape, ratios: &[f64], low: f64, high: f64) -> Vec<Tile> {
    let (groups, rows) = match shape {
        Rows(g) => (*g, true),
        Columns(g) => (*g, false),
    };
    let mut rest = ratios;
    let parts: Vec<&[f64]> = groups
        .iter()
        .map(|n| {
            let (now, later) = rest.split_at(*n);
            rest = later;
            now
        })
        .collect();
    let gaps = |n: usize| f64::from(GAP) * (n as f64 - 1.0);
    let wide = f64::from(WIDTH);
    let tile = |(x, w): (u32, u32), (y, h): (u32, u32)| Tile {
        x: x as u16,
        y: y as u16,
        w: w as u16,
        h: h as u16,
        more: 0,
    };
    if rows {
        // Alto al que cada fila llena el ancho sin recortar.
        let tall: Vec<f64> = parts
            .iter()
            .map(|p| (wide - gaps(p.len())) / p.iter().sum::<f64>())
            .collect();
        let h = (tall.iter().sum::<f64>() + gaps(parts.len())).clamp(low, high);
        cut(h.round() as u32, &tall, LOW)
            .into_iter()
            .zip(&parts)
            .flat_map(|(y, p)| cut(WIDTH, p, NARROW).into_iter().map(move |x| tile(x, y)))
            .collect()
    } else {
        // Ancho de cada columna por px de alto, y el alto que las encaja.
        let lean: Vec<f64> = parts
            .iter()
            .map(|p| 1.0 / p.iter().map(|r| 1.0 / r).sum::<f64>())
            .collect();
        let spent: f64 = parts
            .iter()
            .zip(&lean)
            .map(|(p, k)| gaps(p.len()) * k)
            .sum();
        let h = (wide - gaps(parts.len()) + spent) / lean.iter().sum::<f64>();
        let h = h.clamp(low, high).round() as u32;
        cut(WIDTH, &lean, NARROW)
            .into_iter()
            .zip(&parts)
            .flat_map(|(x, p)| {
                let tall: Vec<f64> = p.iter().map(|r| 1.0 / r).collect();
                cut(h, &tall, LOW).into_iter().map(move |y| tile(x, y))
            })
            .collect()
    }
}

/// Px que hay que descodificar para cubrir la casilla y que no se ven en ella.
fn wasted(tile: Tile, ratio: f64) -> f64 {
    let (w, h) = (f64::from(tile.w), f64::from(tile.h));
    (w * w / ratio).max(h * h * ratio) - w * h
}

/// Casillas para imágenes de estos tamaños (0×0: desconocido), en su orden.
/// Con menos de dos no hay mosaico.
pub fn mosaic(dims: &[(u32, u32)]) -> Vec<Tile> {
    let shown = dims.len().min(SHOWN);
    if shown < 2 {
        return Vec::new();
    }
    let ratios: Vec<f64> = dims[..shown].iter().map(ratio).collect();
    let (shapes, low, high) = shapes(shown);
    let mut best: Option<(f64, Vec<Tile>)> = None;
    for shape in shapes {
        let tiles = place(shape, &ratios, low, high);
        let lost: f64 = tiles.iter().zip(&ratios).map(|(t, r)| wasted(*t, *r)).sum();
        if best.as_ref().is_none_or(|(least, _)| lost < least - EVEN) {
            best = Some((lost, tiles));
        }
    }
    let mut out = best.map(|(_, tiles)| tiles).unwrap_or_default();
    if dims.len() > shown {
        out[shown - 1].more = u16::try_from(dims.len() - shown).unwrap_or(u16::MAX);
        out.resize(dims.len(), Tile::default());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDE: (u32, u32) = (1600, 900);
    const TALL: (u32, u32) = (900, 1600);
    const SQUARE: (u32, u32) = (900, 900);
    const STRIP: (u32, u32) = (3000, 1000);

    fn bottom(tiles: &[Tile]) -> u32 {
        tiles.iter().map(|t| u32::from(t.y + t.h)).max().unwrap()
    }

    /// Todo cabe, nada se pisa y no quedan huecos raros: las casillas y los
    /// huecos de 5 px suman el mosaico entero.
    fn check(dims: &[(u32, u32)]) {
        let tiles = mosaic(dims);
        assert_eq!(tiles.len(), dims.len());
        let seen: Vec<Tile> = tiles.iter().copied().filter(|t| t.w > 0).collect();
        assert_eq!(seen.len(), dims.len().min(SHOWN));
        let h = bottom(&seen);
        assert!((132..=264).contains(&h), "{dims:?} {h}");
        for (i, a) in seen.iter().enumerate() {
            assert!(u32::from(a.x + a.w) <= WIDTH);
            assert!(a.w >= 92 && a.h >= 63, "{dims:?} {a:?}");
            for b in &seen[i + 1..] {
                assert!(
                    a.x + a.w <= b.x || b.x + b.w <= a.x || a.y + a.h <= b.y || b.y + b.h <= a.y,
                    "{dims:?} {a:?} {b:?}"
                );
            }
        }
        // Cada esquina de fuera es de una sola casilla: ahí se redondea.
        let corner = |right: bool, low: bool| {
            seen.iter()
                .filter(|t| {
                    let x = if right {
                        u32::from(t.x + t.w) == WIDTH
                    } else {
                        t.x == 0
                    };
                    let y = if low {
                        u32::from(t.y + t.h) == h
                    } else {
                        t.y == 0
                    };
                    x && y
                })
                .count()
        };
        for (right, low) in [(false, false), (true, false), (false, true), (true, true)] {
            assert_eq!(corner(right, low), 1, "{dims:?}");
        }
        let more: usize = tiles.iter().map(|t| usize::from(t.more)).sum();
        assert_eq!(more, dims.len().saturating_sub(SHOWN));
    }

    #[test]
    fn tiles_fill_the_mosaic_for_any_mix_of_pictures() {
        let kinds = [
            WIDE,
            TALL,
            SQUARE,
            STRIP,
            (100, 4000),
            (4000, 100),
            (0, 0),
            (1, 1),
        ];
        for n in 2..=6 {
            for pick in 0..kinds.len().pow(n.min(4)) {
                let dims: Vec<_> = (0..n)
                    .map(|i| kinds[pick / kinds.len().pow(i % 4) % kinds.len()])
                    .collect();
                check(&dims);
            }
        }
        assert!(mosaic(&[]).is_empty() && mosaic(&[SQUARE]).is_empty());
    }

    #[test]
    fn three_pictures_keep_the_big_one_on_the_left() {
        for kind in [WIDE, SQUARE, (640, 480)] {
            let t = mosaic(&[kind; 3]);
            assert!(t[0].h > t[1].h && t[0].h == t[1].h + t[2].h + GAP as u16);
            assert!(t[0].w > 2 * t[1].w - 10, "{t:?}");
            assert!(t[1].x == t[2].x && t[1].x > t[0].w);
        }
        // Tres verticales, en fila; una panorámica, arriba.
        let t = mosaic(&[TALL; 3]);
        assert!(t.iter().all(|t| t.y == 0) && bottom(&t) == 231);
        let t = mosaic(&[STRIP, WIDE, WIDE]);
        assert_eq!((t[0].w, t[1].y, t[2].y), (400, t[0].h + 5, t[0].h + 5));
    }

    #[test]
    fn each_shape_shows_as_much_as_it_can() {
        // Dos apaisadas, juntas; dos panorámicas, una sobre otra.
        assert!(mosaic(&[WIDE; 2]).iter().all(|t| t.y == 0));
        assert!(mosaic(&[STRIP; 2]).iter().all(|t| t.x == 0 && t.w == 400));
        // Una apaisada y una vertical se ven enteras.
        let t = mosaic(&[WIDE, TALL]);
        assert!(wasted(t[0], 16.0 / 9.0) < 400.0 && wasted(t[1], 9.0 / 16.0) < 400.0);
        // Cuatro apaisadas, dos y dos y enteras; cuatro cuadradas, la primera
        // grande y las otras en columna.
        let t = mosaic(&[WIDE; 4]);
        assert!(t[0].y == t[1].y && t[2].y == t[3].y && t[2].y > 0);
        assert!(t.iter().all(|t| wasted(*t, 16.0 / 9.0) < 400.0));
        let t = mosaic(&[SQUARE; 7]);
        assert!(t[0].h == 264 && t[1..4].iter().all(|b| b.x == t[1].x));
        assert_eq!((t[3].more, t[4].w), (3, 0));
    }

    /// Lo que se descodifica es la imagen que cubre su casilla: con menos
    /// recorte hay menos px que guardar que con el reparto fijo de antes.
    #[test]
    fn decoded_pixels_stay_under_the_old_fixed_layout() {
        let covered = |tiles: &[(f64, f64)], dims: &[(u32, u32)]| -> f64 {
            tiles
                .iter()
                .zip(dims)
                .map(|(&(w, h), d)| (w * w / ratio(d)).max(h * h * ratio(d)))
                .sum()
        };
        let old = |n: usize, dims: &[(u32, u32)]| -> Vec<(f64, f64)> {
            match n {
                2 => {
                    let mean = dims.iter().map(ratio).sum::<f64>() / 2.0;
                    vec![(198.0, (198.0 / mean).clamp(120.0, 260.0)); 2]
                }
                3 => vec![(264.0, 264.0), (132.0, 130.0), (132.0, 130.0)],
                _ => vec![(198.0, 148.0); 4],
            }
        };
        let (mut before, mut now) = (0.0, 0.0);
        let (mut worst_before, mut worst_now) = (0.0_f64, 0.0_f64);
        let kinds = [WIDE, TALL, SQUARE, (4000, 3000), (1080, 2400)];
        for n in 2..=4_usize {
            for pick in 0..kinds.len().pow(n as u32) {
                let dims: Vec<_> = (0..n)
                    .map(|i| kinds[pick / kinds.len().pow(i as u32) % kinds.len()])
                    .collect();
                let new: Vec<_> = mosaic(&dims)
                    .iter()
                    .map(|t| (f64::from(t.w), f64::from(t.h)))
                    .collect();
                let (px, was) = (covered(&new, &dims), covered(&old(n, &dims), &dims));
                (before, now) = (before + was, now + px);
                worst_before = worst_before.max(was);
                worst_now = worst_now.max(px);
            }
        }
        assert!(now < before * 0.7 && worst_now < worst_before * 0.8);
    }
}
