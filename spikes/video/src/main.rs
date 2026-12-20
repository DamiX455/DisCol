//! Spike de la Task 27: decodificar H.264 720p30 en CPU y medir RAM y CPU.
//!
//! Uso: video-spike <openh264|mf|nada> <fixture.h264> [segundos] [--rgba]
//! Decodifica el fixture en bucle, a ritmo de 30 fps, durante `segundos`
//! (por defecto 20). Con `--rgba` convierte cada fotograma a RGBA en un búfer
//! reutilizado, como haría el panel de vídeo.

mod annexb;
#[cfg(feature = "mf")]
mod mf;
mod yuv;

use std::time::{Duration, Instant};

pub struct Plane<'a> {
    pub data: &'a [u8],
    pub stride: usize,
}

pub struct Frame<'a> {
    pub width: usize,
    pub height: usize,
    pub y: Plane<'a>,
    pub u: Plane<'a>,
    pub v: Plane<'a>,
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let modo = args.get(1).map(String::as_str).unwrap_or("openh264");
    let ruta = args.get(2).expect("falta el fixture");
    let segundos: u64 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(20);
    let rgba = args.iter().any(|a| a == "--rgba");

    let datos = std::fs::read(ruta).expect("no se pudo leer el fixture");
    let unidades = annexb::access_units(&datos);
    println!("fixture {ruta}: {} bytes, {} access units", datos.len(), unidades.len());

    let mut destino = if rgba { vec![0u8; 1280 * 720 * 4] } else { Vec::new() };
    let mut stats = Stats::default();
    let periodo = Duration::from_micros(33_333);
    let inicio = Instant::now();
    let fin = inicio + Duration::from_secs(segundos);
    let cpu0 = cpu_time();

    match modo {
        // Datos corruptos: AUs truncadas y con bytes cambiados. Solo comprueba
        // que el decodificador no se cae; cuenta errores y fotogramas.
        "fuzz-openh264" => {
            let mut dec = openh264::decoder::Decoder::new().expect("openh264");
            let mut rng = 0x2545_f491_4f6c_dd1du64;
            for i in 0..3000 {
                let mut au = unidades[i % unidades.len()].to_vec();
                corromper(&mut au, &mut rng);
                match dec.decode(&au) {
                    Ok(Some(_)) => stats.frames += 1,
                    Ok(None) => stats.vacios += 1,
                    Err(_) => stats.errores += 1,
                }
            }
        }
        #[cfg(feature = "mf")]
        "fuzz-mf" => {
            let mut dec = mf::Decoder::new().expect("Media Foundation");
            let mut rng = 0x2545_f491_4f6c_dd1du64;
            for i in 0..3000 {
                let mut au = unidades[i % unidades.len()].to_vec();
                corromper(&mut au, &mut rng);
                if dec.decode(&au, |_| stats.frames += 1).is_err() {
                    stats.errores += 1;
                }
            }
        }
        "openh264" => {
            let mut dec = openh264::decoder::Decoder::new().expect("openh264");
            let mut siguiente = Instant::now();
            'fuera: loop {
                for au in &unidades {
                    if Instant::now() >= fin {
                        break 'fuera;
                    }
                    let t = Instant::now();
                    match dec.decode(au) {
                        Ok(Some(img)) => {
                            use openh264::formats::YUVSource;
                            let (w, h) = img.dimensions();
                            let (sy, su, sv) = img.strides();
                            let f = Frame {
                                width: w,
                                height: h,
                                y: Plane { data: img.y(), stride: sy },
                                u: Plane { data: img.u(), stride: su },
                                v: Plane { data: img.v(), stride: sv },
                            };
                            stats.frame(&f, &mut destino, rgba);
                        }
                        Ok(None) => stats.vacios += 1,
                        Err(e) => {
                            stats.errores += 1;
                            if stats.errores <= 3 {
                                eprintln!("openh264: {e}");
                            }
                        }
                    }
                    stats.decode += t.elapsed();
                    siguiente += periodo;
                    std::thread::sleep(siguiente.saturating_duration_since(Instant::now()));
                }
            }
        }
        "nada" => std::thread::sleep(fin.saturating_duration_since(Instant::now())),
        #[cfg(feature = "mf")]
        "mf" => {
            let mut dec = mf::Decoder::new().expect("Media Foundation");
            let mut siguiente = Instant::now();
            'fuera2: loop {
                for au in &unidades {
                    if Instant::now() >= fin {
                        break 'fuera2;
                    }
                    let t = Instant::now();
                    let r = dec.decode(au, |f| stats.frame(&f, &mut destino, rgba));
                    if let Err(e) = r {
                        stats.errores += 1;
                        if stats.errores <= 3 {
                            eprintln!("mf: {e}");
                        }
                    }
                    stats.decode += t.elapsed();
                    siguiente += periodo;
                    std::thread::sleep(siguiente.saturating_duration_since(Instant::now()));
                }
            }
        }
        otro => panic!("modo desconocido: {otro}"),
    }

    let pared = inicio.elapsed();
    let cpu = cpu_time().saturating_sub(cpu0);
    println!(
        "modo {modo}: {} fotogramas {}x{}, {} sin salida, {} errores, checksum {:08x}",
        stats.frames, stats.w, stats.h, stats.vacios, stats.errores, stats.checksum
    );
    println!(
        "decodificar{}: media {:.2} ms/fotograma; CPU del proceso {:.1} % de un núcleo ({:.1} s CPU en {:.1} s)",
        if rgba { " + RGBA" } else { "" },
        stats.decode.as_secs_f64() * 1000.0 / stats.frames.max(1) as f64,
        cpu.as_secs_f64() * 100.0 / pared.as_secs_f64(),
        cpu.as_secs_f64(),
        pared.as_secs_f64()
    );
    if let Some(ms) = std::env::var("SPIKE_REPOSO_MS").ok().and_then(|v| v.parse().ok()) {
        println!("Reposo {ms} ms");
        std::thread::sleep(Duration::from_millis(ms));
    }
}

#[derive(Default)]
struct Stats {
    frames: u64,
    vacios: u64,
    errores: u64,
    w: usize,
    h: usize,
    checksum: u32,
    decode: Duration,
}

impl Stats {
    fn frame(&mut self, f: &Frame<'_>, destino: &mut [u8], rgba: bool) {
        self.frames += 1;
        self.w = f.width;
        self.h = f.height;
        // Suma de control barata sobre una fila de luma para comparar decodificadores.
        let fila = &f.y.data[(f.height / 2) * f.y.stride..][..f.width];
        self.checksum = fila
            .iter()
            .fold(self.checksum.rotate_left(5), |a, &b| a.wrapping_mul(31).wrapping_add(u32::from(b)));
        if rgba && f.width * f.height * 4 <= destino.len() {
            yuv::i420_to_rgba(f, destino);
        }
    }
}

fn corromper(au: &mut Vec<u8>, rng: &mut u64) {
    let mut next = || {
        *rng ^= *rng << 13;
        *rng ^= *rng >> 7;
        *rng ^= *rng << 17;
        *rng
    };
    if next() % 2 == 0 {
        let n = (next() as usize) % au.len().max(1);
        au.truncate(n.max(5));
    }
    for _ in 0..(next() % 8) {
        if !au.is_empty() {
            let k = (next() as usize) % au.len();
            au[k] = next() as u8;
        }
    }
}

fn cpu_time() -> Duration {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let (mut a, mut b, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe { GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut k, &mut u).expect("GetProcessTimes") };
    let n = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    Duration::from_nanos((n(k) + n(u)) * 100)
}
