//! La imagen fija de una escena, ya al tamaño de la ventana y oscurecida:
//! un plano de luz y otro de color a la mitad (como un JPEG, pero sin
//! comprimir). Se prepara una vez, por tiras, con un filtro bicúbico; al
//! moverla no se vuelve a escalar.

use crate::tiles::grain;
use std::collections::VecDeque;

/// Cómo cubre la ventana una imagen, centrada y recortada.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cover {
    /// Píxeles de ventana por píxel de imagen.
    pub scale: f32,
    /// Dónde cae la esquina de la imagen (cero o negativo).
    pub x: f32,
    pub y: f32,
}

/// Ampliación adicional y ancla del recorte (0 inicio, 1 centro, 2 final).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Framing {
    pub zoom: u8,
    pub x: u8,
    pub y: u8,
    pub blur: u8,
}

impl Default for Framing {
    fn default() -> Self {
        Self {
            zoom: 100,
            x: 1,
            y: 1,
            blur: 0,
        }
    }
}

impl Cover {
    pub fn new((iw, ih): (usize, usize), (w, h): (usize, usize)) -> Cover {
        Self::framed((iw, ih), (w, h), Framing::default())
    }

    pub fn framed((iw, ih): (usize, usize), (w, h): (usize, usize), framing: Framing) -> Cover {
        let (iw, ih, w, h) = (iw as f32, ih as f32, w as f32, h as f32);
        let scale = (w / iw).max(h / ih) * (f32::from(framing.zoom.clamp(100, 200)) / 100.);
        Cover {
            scale,
            x: (w - iw * scale) * f32::from(framing.x.min(2)) / 2.,
            y: (h - ih * scale) * f32::from(framing.y.min(2)) / 2.,
        }
    }
}

/// Ancho de una fila del plano de color, en bytes (U y V alternos).
pub fn chroma_stride(width: usize) -> usize {
    width.div_ceil(2) * 2
}

/// Bytes de los dos planos, con un margen para leer de cuatro en cuatro.
pub fn planes_len(width: usize, height: usize) -> usize {
    width * height + chroma_stride(width) * height.div_ceil(2) + 64
}

/// Lo más claro que deja el oscurecido.
pub fn ceiling(dim: u8) -> f32 {
    (255 * (100 - u32::from(dim.min(95))) / 100) as f32
}

/// Comprime las luces y conserva el detalle de lo que ya es oscuro. Sale de 0
/// a `ceiling`.
pub fn tone(v: f32, ceiling: f32) -> f32 {
    v * ceiling * 255. / (ceiling * (255. - v) + v * 255.)
}

/// Pesos de un eje: para cada píxel de salida, el primero de entrada y sus
/// `taps` pesos (Catmull-Rom, ensanchado al reducir).
struct Axis {
    taps: usize,
    first: Vec<i32>,
    weights: Vec<f32>,
}

impl Axis {
    fn new(len: usize, scale: f32, offset: f32) -> Axis {
        let wide = (1. / scale).max(1.);
        let taps = (4. * wide).ceil() as usize;
        let (mut first, mut weights) = (Vec::new(), Vec::new());
        for i in 0..len {
            let center = (i as f32 + 0.5 - offset) / scale - 0.5;
            let start = (center - 2. * wide).floor() as i32 + 1;
            first.push(start);
            let at = weights.len();
            for k in 0..taps {
                let d = (((start + k as i32) as f32 - center) / wide).abs();
                weights.push(if d < 1. {
                    (1.5 * d - 2.5) * d * d + 1.
                } else if d < 2. {
                    ((-0.5 * d + 2.5) * d - 4.) * d + 2.
                } else {
                    0.
                });
            }
            let sum: f32 = weights[at..].iter().sum();
            weights[at..].iter_mut().for_each(|w| *w /= sum);
        }
        Axis {
            taps,
            first,
            weights,
        }
    }
}

/// Prepara los planos en `out` (`planes_len`). `more` añade filas RGB al
/// final del búfer que recibe; `false`, si no pudo.
pub fn build(
    (iw, ih): (usize, usize),
    (w, h): (usize, usize),
    dim: u8,
    out: &mut [u8],
    more: impl FnMut(&mut Vec<u8>) -> bool,
) -> bool {
    build_framed((iw, ih), (w, h), dim, out, more, Framing::default())
}

pub fn build_framed(
    (iw, ih): (usize, usize),
    (w, h): (usize, usize),
    dim: u8,
    out: &mut [u8],
    mut more: impl FnMut(&mut Vec<u8>) -> bool,
    framing: Framing,
) -> bool {
    if iw == 0 || ih == 0 || w == 0 || h == 0 || out.len() < planes_len(w, h) {
        return false;
    }
    let cover = Cover::framed((iw, ih), (w, h), framing);
    let (ax, ay) = (
        Axis::new(w, cover.scale, cover.x),
        Axis::new(h, cover.scale, cover.y),
    );
    let top = ceiling(dim);
    let (luma, chroma) = out.split_at_mut(w * h);
    let stride = chroma_stride(w);
    // Filas ya escaladas a lo ancho; `base` es la primera.
    let mut lines: VecDeque<Vec<f32>> = VecDeque::new();
    let (mut base, mut raw, mut used) = (0usize, Vec::new(), 0usize);
    let mut sum = vec![0f32; w * 3];
    let mut uv = vec![[0f32; 2]; stride / 2];
    for y in 0..h {
        let first = ay.first[y];
        let last = (first + ay.taps as i32 - 1).clamp(0, ih as i32 - 1) as usize;
        while base + lines.len() <= last {
            if raw.len() - used < iw * 3 {
                raw.drain(..used);
                used = 0;
                if !more(&mut raw) || raw.len() < iw * 3 {
                    return false;
                }
            }
            // Reutiliza la fila que ya no hace falta.
            let spare = (base as i32) < first.min(ih as i32 - 1) && !lines.is_empty();
            let mut line = if spare {
                base += 1;
                lines.pop_front().unwrap_or_default()
            } else {
                Vec::new()
            };
            widen(&raw[used..used + iw * 3], &ax, &mut line);
            used += iw * 3;
            lines.push_back(line);
        }
        sum.fill(0.);
        for k in 0..ay.taps {
            let row = (first + k as i32).clamp(base as i32, last as i32) as usize - base;
            let weight = ay.weights[y * ay.taps + k];
            for (s, v) in sum.iter_mut().zip(&lines[row]) {
                *s += v * weight;
            }
        }
        // El tono ocupa los 8 bits enteros: se baja a `ceiling` al mezclar,
        // ya con decimales, y así un degradado oscuro no pierde pasos.
        let out = &mut luma[y * w..][..w];
        for (x, px) in sum.as_chunks::<3>().0.iter().enumerate() {
            let [r, g, b] = px.map(|v| tone(v.clamp(0., 255.), top) * 255. / top);
            let l = 0.299 * r + 0.587 * g + 0.114 * b;
            out[x] = (l + grain(x + 17, y + 5)) as u8;
            uv[x / 2][0] += (b - l) * 0.564;
            uv[x / 2][1] += (r - l) * 0.713;
        }
        if y % 2 == 1 || y + 1 == h {
            let rows = if y % 2 == 1 { 2. } else { 1. };
            let out = &mut chroma[y / 2 * stride..][..stride];
            for (x, (px, v)) in out
                .as_chunks_mut::<2>()
                .0
                .iter_mut()
                .zip(&mut uv)
                .enumerate()
            {
                let n = rows * if x * 2 + 1 < w { 2. } else { 1. };
                let grain = grain(x + 41, y / 2 + 23);
                *px = v.map(|v| (v / n + 128. + grain).clamp(0., 255.) as u8);
                *v = [0.; 2];
            }
        }
    }
    true
}

fn widen(row: &[u8], ax: &Axis, out: &mut Vec<f32>) {
    let px = row.as_chunks::<3>().0;
    out.clear();
    for (first, weights) in ax.first.iter().zip(ax.weights.chunks_exact(ax.taps)) {
        let mut sum = [0f32; 3];
        for (k, w) in weights.iter().enumerate() {
            let p = px[(first + k as i32).clamp(0, px.len() as i32 - 1) as usize];
            for c in 0..3 {
                sum[c] += f32::from(p[c]) * w;
            }
        }
        out.extend(sum);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(
        iw: usize,
        ih: usize,
        w: usize,
        h: usize,
        pixel: impl Fn(usize, usize) -> [u8; 3],
    ) -> Vec<u8> {
        let mut out = vec![0; planes_len(w, h)];
        let mut y = 0;
        assert!(build((iw, ih), (w, h), 0, &mut out, |raw| {
            for _ in 0..7.min(ih - y) {
                raw.extend((0..iw).flat_map(|x| pixel(x, y)));
                y += 1;
            }
            true
        }));
        out
    }

    #[test]
    fn framing_covers_zoom_and_both_anchors() {
        let full = Cover::new((200, 100), (100, 100));
        assert_eq!(
            full,
            Cover::framed((200, 100), (100, 100), Framing::default())
        );
        let mut edit = Framing {
            zoom: 150,
            x: 0,
            y: 2,
            blur: 0,
        };
        let left = Cover::framed((200, 100), (100, 100), edit);
        assert_eq!((left.scale, left.x, left.y), (1.5, 0., -50.));
        edit.x = 2;
        edit.y = 0;
        let right = Cover::framed((200, 100), (100, 100), edit);
        assert_eq!((right.x, right.y), (-200., 0.));
    }

    #[test]
    fn same_size_keeps_the_pixels() {
        let out = run(9, 20, 9, 20, |x, y| [(x * 20 + y) as u8; 3]);
        for y in 0..20 {
            for x in 0..9 {
                assert!(out[y * 9 + x].abs_diff((x * 20 + y) as u8) <= 1);
            }
        }
        assert!(out[180..180 + 100].iter().all(|v| v.abs_diff(128) <= 1));
    }

    #[test]
    fn grows_and_shrinks_covering_the_window() {
        for (iw, ih, w, h) in [(30, 20, 91, 40), (200, 90, 64, 64), (64, 200, 31, 33)] {
            let out = run(iw, ih, w, h, |_, _| [200, 100, 50]);
            let l = 0.299 * 200. + 0.587 * 100. + 0.114 * 50.;
            assert!(
                out[..w * h]
                    .iter()
                    .all(|v| (f32::from(*v) - l).abs() <= 1.1)
            );
            let uv = &out[w * h..][..chroma_stride(w) * h.div_ceil(2)];
            let want = [(50. - l) * 0.564 + 128., (200. - l) * 0.713 + 128.];
            for (i, v) in uv.iter().enumerate() {
                assert!((f32::from(*v) - want[i % 2]).abs() <= 1.1, "{i} {v}");
            }
        }
        let cover = Cover::new((100, 100), (200, 100));
        assert_eq!((cover.scale, cover.x, cover.y), (2., 0., -50.));
    }

    #[test]
    fn a_short_or_missing_image_is_refused() {
        let mut out = vec![0; planes_len(8, 8)];
        assert!(!build((8, 8), (8, 8), 70, &mut out, |_| false));
        assert!(!build((8, 8), (8, 8), 70, &mut out, |_| true));
        assert!(!build((8, 8), (80, 8), 70, &mut out, |_| true));
        assert!(!build((0, 8), (8, 8), 70, &mut out, |_| true));
    }

    #[test]
    fn tone_keeps_the_dark_and_caps_the_light() {
        let top = ceiling(70);
        assert!((tone(255., top) - 76.).abs() < 0.01 && tone(0., top) == 0.);
        assert!(tone(60., top) >= 30.);
    }
}
