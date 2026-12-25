//! `lily-engine.exe`: el motor de música de DisCol. Sin ventana, sin
//! navegador, sin anuncios y sin cuentas. La app le habla por stdin y él
//! contesta por stdout, según el contrato de `lily-proto`.
//!
//! ```text
//! lily-engine [--datos <carpeta>] [--mock] [--mudo] [--nulo] [--grabar <x.wav>]
//! ```
//! - `--datos`: dónde van la biblioteca y las carátulas. Por defecto,
//!   `%LOCALAPPDATA%\DiscordLigero\musica`.
//! - `--mock`: sin red, sin disco y sin sonido, con datos de prueba.
//! - `--mudo`: usa la salida de sonido de verdad, pero solo le da silencio.
//! - `--nulo`: ni siquiera abre la salida de sonido.
//! - `--grabar`: diagnóstico. No abre la salida de sonido: escribe en ese WAV
//!   (32 bits con coma, 48 kHz, 60 s como mucho) lo que iría a los altavoces.
#![cfg_attr(not(test), windows_subsystem = "windows")]

mod art;
mod beat;
mod catalog;
mod db;
mod deck;
mod decode;
mod dsp;
mod engine;
mod import;
mod lists;
mod local;
mod lyrics;
mod mock;
mod net;
mod out;
mod output;
mod player;
#[cfg(test)]
mod red;
mod resample;
mod sources;
mod stream;
mod text;
mod wasapi;
mod wave;

use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;

use lily_proto::MAX_LINE;

use crate::engine::{Engine, Options};
use crate::output::Mode;

/// Memoria que puede llegar a pedir el proceso antes de caer. En uso normal
/// está muy lejos; es la red por si un archivo hostil la dispara.
const MEMORY_CAP: usize = 96 << 20;

fn options() -> Options {
    let mut options = Options {
        data: None,
        mode: Mode::Speaker,
        mock: false,
        record: None,
    };
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--datos") => options.data = args.next().map(PathBuf::from),
            Some("--mock") => (options.mock, options.mode) = (true, Mode::Null),
            Some("--mudo") => options.mode = Mode::Muted,
            Some("--nulo") => options.mode = Mode::Null,
            Some("--grabar") => {
                options.record = args.next().map(PathBuf::from);
                // Aunque falte el nombre: nunca debe sonar.
                options.mode = Mode::Null;
            }
            _ => {}
        }
    }
    if options.record.is_some() {
        // Vaya donde vaya en la orden: grabando, nunca suena.
        options.mode = Mode::Null;
    }
    if options.data.is_none() {
        let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
        options.data = base.map(|b| b.join("DiscordLigero").join("musica"));
    }
    options
}

fn main() {
    wasapi::cap_memory(MEMORY_CAP);
    // Un fallo en un hilo ya se convierte en aviso; el texto por stderr
    // podría llevar rutas o direcciones.
    std::panic::set_hook(Box::new(|_| {}));
    let Some(engine) = Engine::start(options(), out::Out::new(std::io::stdout())) else {
        std::process::exit(1);
    };
    let mut input = BufReader::with_capacity(8 * 1024, std::io::stdin());
    let mut line = Vec::new();
    loop {
        line.clear();
        line.shrink_to(16 * 1024);
        match (&mut input)
            .take(MAX_LINE as u64 + 1)
            .read_until(b'\n', &mut line)
        {
            // La app se cerró: el motor también.
            Ok(0) | Err(_) => break,
            Ok(_) if line.last() != Some(&b'\n') && line.len() > MAX_LINE => {
                // Demasiado larga: se tira hasta el final de la línea.
                loop {
                    let mut rest = Vec::new();
                    match (&mut input).take(64 * 1024).read_until(b'\n', &mut rest) {
                        Ok(n) if n > 0 && rest.last() != Some(&b'\n') => {}
                        _ => break,
                    }
                }
            }
            Ok(_) => {
                if !engine.line(&line) {
                    break;
                }
            }
        }
    }
    engine.quit();
    // Sin esperar a peticiones a medias.
    std::process::exit(0);
}
