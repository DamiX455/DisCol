//! Pinta una escena volcada (la de `coste_fondo`) como un bucle cerrado y saca
//! los fotogramas BGRA por la salida estándar, para ffmpeg:
//! `exporta_escena escena.crudo ancho alto fps segundos cruce oscurecer [desde hasta]`.
use dl_pixels::scene::{Effect, Maps, Scene};
use dl_pixels::still;
use dl_pixels::tiles::Painter;
use std::io::Write;

fn open(path: &str, size: (usize, usize), dim: u8) -> Scene {
    let b = std::fs::read(path).unwrap();
    let n: [usize; 7] =
        std::array::from_fn(|i| u32::from_le_bytes(b[i * 4..][..4].try_into().unwrap()) as usize);
    let (effects, rest) = b[28..].split_at(n[4] * 68);
    let (maps, rgb) = rest.split_at(n[3] * n[5] * n[6]);
    let effects = effects
        .as_chunks::<68>()
        .0
        .iter()
        .map(|e| Effect {
            kind: e[0],
            a: e[1],
            b: e[2],
            p: e[3],
            v: std::array::from_fn(|i| f32::from_le_bytes(e[4 + i * 4..][..4].try_into().unwrap())),
        })
        .collect();
    let maps = Maps {
        width: n[5],
        height: n[6],
        data: maps.to_vec(),
    };
    let mut s = Scene::new((n[0], n[1]), n[2] != 0, maps, effects);
    let mut planes = vec![0; still::planes_len(size.0, size.1)];
    let mut rows = rgb.chunks(n[0] * 3);
    still::build((n[0], n[1]), size, dim, &mut planes, |raw| {
        raw.extend_from_slice(rows.next().unwrap_or_default());
        true
    });
    s.set_still(size, dim, Box::new(planes));
    s
}

fn paint(s: &mut Scene, p: &mut Painter, (w, h): (usize, usize), time: f64, out: &mut Vec<u32>) {
    out.clear();
    out.resize(w * h, 0);
    s.set_time(time);
    p.compose(s, out, w, (0, 0, w, h));
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let n = |i: usize| args[i].parse::<f64>().unwrap();
    let size = (n(1) as usize, n(2) as usize);
    let (fps, seconds, cross) = (n(3), n(4), n(5));
    let mut s = open(&args[0], size, n(6) as u8);
    let total = (fps * seconds).round() as usize;
    let mix = (fps * cross).round() as usize;
    let from = args.get(7).map_or(0, |_| n(7) as usize);
    let to = args.get(8).map_or(total, |_| n(8) as usize);
    let mut p = Painter::default();
    p.resize(size.0, size.1);
    let (mut a, mut b) = (Vec::new(), Vec::new());
    let mut out = std::io::BufWriter::with_capacity(1 << 22, std::io::stdout().lock());
    // Lejos del cero: las motas ya están repartidas.
    let start = 60.;
    for i in from..to {
        paint(&mut s, &mut p, size, start + i as f64 / fps, &mut a);
        if i < mix {
            // Lo que seguiría al final se funde con el principio.
            let t = (i + 1) as f32 / (mix + 1) as f32;
            let k = (t * t * (3. - 2. * t) * 256.) as u32;
            paint(
                &mut s,
                &mut p,
                size,
                start + (total + i) as f64 / fps,
                &mut b,
            );
            for (x, y) in a.iter_mut().zip(&b) {
                let (rb, g) = (0x00ff_00ff, 0x0000_ff00);
                let one = ((*x & rb) * k + (*y & rb) * (256 - k)) >> 8 & rb;
                let two = ((*x & g) >> 8) * k + ((*y & g) >> 8) * (256 - k);
                *x = 0xff00_0000 | one | (two & g);
            }
        }
        let bytes: Vec<u8> = a.iter().flat_map(|v| v.to_le_bytes()).collect();
        if out.write_all(&bytes).is_err() {
            return;
        }
    }
}
