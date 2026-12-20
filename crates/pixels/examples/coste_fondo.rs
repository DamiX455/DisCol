//! Cuánto cuesta un paso del fondo a 1920×1080, por partes y sin ventana:
//! `cargo run --release -p dl-pixels --example coste_fondo`.
use dl_pixels::scene::{self, Effect, Maps, PARAMS, Scene};
use dl_pixels::still;
use dl_pixels::tiles::Painter;
use dl_pixels::video::Video;
use std::time::Instant;

const SIZE: (usize, usize) = (1920, 1080);
const STEPS: usize = 300;

fn scene_with(effects: &[(u8, &[f32])], gray: bool) -> Scene {
    let maps = Maps {
        width: 2,
        height: 1,
        data: vec![255, 255, 0, 255],
    };
    let effects = effects
        .iter()
        .map(|(kind, values)| {
            let mut v = [0.; PARAMS];
            v[..values.len()].copy_from_slice(values);
            Effect {
                kind: *kind,
                a: 1,
                b: 0,
                p: 2,
                v,
            }
        })
        .collect();
    let mut s = Scene::new(SIZE, gray, maps, effects);
    let mut planes = vec![0; still::planes_len(SIZE.0, SIZE.1)];
    let mut y = 0;
    still::build(SIZE, SIZE, 70, &mut planes, |raw| {
        raw.extend((0..SIZE.0).flat_map(|x| [(x / 8 + y / 8) as u8, 90, (x ^ y) as u8]));
        y += 1;
        true
    });
    s.set_still(SIZE, 70, Box::new(planes));
    s
}

/// Una interfaz como la del chat: paneles al 30 % y líneas de «texto».
fn ui(w: usize, h: usize) -> Vec<u32> {
    let mut v = vec![0x4c00_0000; w * h];
    for y in 0..h {
        for x in 0..w {
            if y % 22 < 12 && x > 380 && x < 380 + (y / 22 * 137) % 900 && (x * 7 + y * 13) % 5 < 2
            {
                v[y * w + x] = 0x0101_0101 * ((x * 31 + y * 17) % 255) as u32;
            }
        }
    }
    v
}

/// Una escena volcada sin comprimir: siete `u32` (ancho, alto, gris, mapas,
/// efectos, ancho y alto de los mapas), los efectos, los mapas y la imagen.
fn dumped(path: &str) -> Scene {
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
    let mut planes = vec![0; still::planes_len(SIZE.0, SIZE.1)];
    let mut rows = rgb.chunks(n[0] * 3);
    still::build((n[0], n[1]), SIZE, 70, &mut planes, |raw| {
        raw.extend_from_slice(rows.next().unwrap_or_default());
        true
    });
    s.set_still(SIZE, 70, Box::new(planes));
    s
}

fn measure(name: &str, s: &mut Scene) {
    let (w, h) = SIZE;
    let mut p = Painter::default();
    p.resize(w, h);
    p.set_keep(true);
    let mut px = ui(w, h);
    let start = Instant::now();
    p.compose(s, &mut px, w, (0, 0, w, h));
    let compose = start.elapsed().as_secs_f64() * 1e3;
    let (mut line, mut tiles, mut copies) = (Vec::new(), 0, 0);
    let start = Instant::now();
    for i in 0..STEPS {
        s.set_time(i as f64 / 60.);
        let work = p.frame(s, 60, &mut line, &mut |_, _, _, _, _, _| {});
        tiles += work.tiles;
        copies += work.copies;
    }
    let ms = start.elapsed().as_secs_f64() * 1e3 / STEPS as f64;
    println!(
        "{name:20}: {ms:.2} ms/paso, {} baldosas, {} copias; ventana entera {compose:.1} ms; interfaz {} KB",
        tiles / STEPS,
        copies / STEPS,
        p.bytes() / 1024
    );
}

fn main() {
    let (w, h) = SIZE;
    let dumps: Vec<String> = std::env::args().skip(1).collect();
    for path in &dumps {
        let name = path.rsplit('/').next().unwrap_or(path);
        measure(name, &mut dumped(path));
    }
    if !dumps.is_empty() {
        return;
    }
    #[allow(clippy::type_complexity)]
    let cases: [(&str, &[(u8, &[f32])]); 5] = [
        ("solo luz", &[(scene::PULSE, &[0.9, 0., 2.0])]),
        ("vaivén", &[(scene::SWAY, &[9., 5., 0.4, 0.25, 3.])]),
        ("corriente", &[(scene::FLOW, &[90., 0.3])]),
        (
            "humo",
            &[(
                scene::SMOKE,
                &[9., 3., 0.5, -0.5, 1., 10., 10., 10., 0.4, 0.4],
            )],
        ),
        (
            "todo",
            &[
                (scene::FLOW, &[90., 0.3]),
                (scene::SWAY, &[9., 5., 0.4, 0.25, 3.]),
                (scene::DRIFT, &[0.4, 3., 0.2, 0.1]),
                (
                    scene::SMOKE,
                    &[1., 3., 0.1, -0.3, 1., 10., 10., 10., 0.4, 0.4],
                ),
            ],
        ),
    ];
    for gray in [true, false] {
        for (name, effects) in cases {
            let mut s = scene_with(effects, gray);
            measure(
                &format!("{name}{}", if gray { " gris" } else { "" }),
                &mut s,
            );
        }
    }
    for size in [(800, 450), (1280, 720)] {
        let mut v = Video::new(size, 70);
        v.resize(w, h);
        let mut p = Painter::default();
        p.resize(w, h);
        p.set_keep(true);
        p.compose(&mut v, &mut ui(w, h), w, (0, 0, w, h));
        let start = Instant::now();
        for _ in 0..60 {
            p.frame(&mut v, 60, &mut Vec::new(), &mut |_, _, _, _, _, _| {});
        }
        let ms = start.elapsed().as_secs_f64() * 1e3 / 60.;
        println!("vídeo {size:?}: {ms:.2} ms por fotograma, sin descomprimir");
    }
}
