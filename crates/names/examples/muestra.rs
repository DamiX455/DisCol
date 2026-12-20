//! Escribe los ocho estilos en crudo para mirarlos fuera de la app.
//!
//! `cargo run -p dl-names --example muestra -- <carpeta> <alto> <segundos> <nombre>...`
//! Cada imagen es `<estilo>-<n>-<ancho>x<alto>.rgba`, sobre negro. Con el
//! nombre `=` cada estilo escribe el suyo. Al final dice cuánto tardó.

use std::time::Instant;

use dl_names::{Style, prepare, split};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [dir, cap, time, names @ ..] = args.as_slice() else {
        eprintln!("uso: muestra <carpeta> <alto> <segundos> <nombre>...");
        return;
    };
    let cap: f32 = cap.parse().expect("alto");
    let time: f32 = time.parse().expect("segundos");
    std::fs::create_dir_all(dir).expect("carpeta");
    for style in Style::ALL {
        for (n, name) in names.iter().enumerate() {
            let name = if name == "=" { style.label() } else { name };
            let Some((before, core, after)) = split(style, name) else {
                println!("{} {name:?}: letra normal", style.label());
                continue;
            };
            let start = Instant::now();
            let Some(p) = prepare(style, core, cap, 4000.0) else {
                continue;
            };
            let ready = start.elapsed();
            let start = Instant::now();
            let pic = p.paint(time);
            println!(
                "{} {before:?}|{core:?}|{after:?} {}x{} preparar {ready:?} pintar {:?} {} bytes",
                style.label(),
                pic.width,
                pic.height,
                start.elapsed(),
                p.bytes()
            );
            let file = format!("{}-{n}-{}x{}.rgba", style.label(), pic.width, pic.height);
            std::fs::write(std::path::Path::new(dir).join(file), &pic.pixels).expect("escribir");
        }
    }
}
