//! La familia de sonidos de DisCol, hecha con código y sin archivos de nadie:
//! una sola voz (campana suave, entre madera y cristal) y una sola escala (Re)
//! para todo. Subir es «entra» o «se enciende»; bajar, «sale» o «se apaga».
//! Se sintetiza al sonar (menos de 50 KB) y no se guarda.

use std::f32::consts::{PI, TAU};

const RATE: u32 = 48_000;

/// En `eventos-sonoros.ini`, volver a los sonidos de antes. Sin la línea (los
/// guardados viejos), suena la familia de DisCol.
pub const OLD_LINE: &str = "familia=anterior";

pub fn wants_old(saved: &str) -> bool {
    saved.lines().any(|l| l.trim() == OLD_LINE)
}
/// Volumen parejo: la media cuadrática del tramo de 100 ms más fuerte.
const LOUDNESS: f32 = 0.08;
/// Tope de pico, -6 dBFS.
const PEAK: f32 = 0.5;
/// Ataque y cola de cada nota: sin chasquidos.
const ATTACK: usize = RATE as usize * 6 / 1000;
const RELEASE: usize = RATE as usize * 25 / 1000;

/// Empieza en `at` ms, dura `ms` y suena a `hz` con fuerza `level`.
struct Note {
    at: u16,
    hz: f32,
    ms: u16,
    level: f32,
}

const fn note(at: u16, hz: f32, ms: u16, level: f32) -> Note {
    Note { at, hz, ms, level }
}

const D4: f32 = 293.66;
const DS4: f32 = 311.13;
const E4: f32 = 329.63;
const FS4: f32 = 369.99;
const A4: f32 = 440.;
const D5: f32 = 587.33;
const FS5: f32 = 739.99;
const A5: f32 = 880.;
const D6: f32 = 1174.66;

/// Las notas de cada evento (índices de `sound_names.rs`). `None`: ese sigue
/// con el sonido de antes (llamada, enviar, clic e interruptor).
fn notes(event: usize) -> Option<&'static [Note]> {
    Some(match event {
        // Entrar, salir y colgar.
        2 => const { &[note(0, D5, 180, 0.9), note(90, A5, 240, 1.)] },
        3 => const { &[note(0, A5, 180, 0.9), note(90, D5, 240, 0.9)] },
        4 => const { &[note(0, D5, 160, 0.9), note(80, A4, 260, 0.9)] },
        // Silenciar y activar el micrófono.
        5 => const { &[note(0, A4, 100, 1.), note(65, E4, 150, 0.9)] },
        6 => const { &[note(0, E4, 100, 0.9), note(65, A4, 150, 1.)] },
        // Ensordecer y volver a oír.
        7 => {
            const {
                &[
                    note(0, A4, 100, 1.),
                    note(60, FS4, 100, 0.9),
                    note(120, D4, 170, 0.9),
                ]
            }
        }
        8 => {
            const {
                &[
                    note(0, D4, 100, 0.9),
                    note(60, FS4, 100, 0.9),
                    note(120, A4, 170, 1.),
                ]
            }
        }
        // Mensaje y mención.
        9 => const { &[note(0, A5, 150, 0.8), note(75, D6, 230, 0.75)] },
        10 => {
            const {
                &[
                    note(0, D5, 150, 0.85),
                    note(80, A5, 150, 0.9),
                    note(160, D6, 260, 0.9),
                ]
            }
        }
        // Error: medio tono hacia abajo, grave y corto.
        12 => const { &[note(0, E4, 160, 1.), note(120, DS4, 230, 1.)] },
        // Empezar y dejar de compartir.
        13 => {
            const {
                &[
                    note(0, D5, 140, 0.8),
                    note(70, FS5, 140, 0.85),
                    note(140, A5, 260, 0.95),
                ]
            }
        }
        14 => {
            const {
                &[
                    note(0, A5, 140, 0.9),
                    note(70, FS5, 140, 0.85),
                    note(140, D5, 260, 0.9),
                ]
            }
        }
        _ => return None,
    })
}

const fn samples(ms: u16) -> usize {
    ms as usize * (RATE as usize / 1000)
}

/// Medio coseno de 0 a 1 en `n` muestras.
fn ramp(i: usize, n: usize) -> f32 {
    if i >= n {
        1.
    } else {
        0.5 - 0.5 * (PI * i as f32 / n as f32).cos()
    }
}

/// Los parciales que faltan se apagan antes que el fundamental.
fn add(out: &mut [f32], n: &Note) {
    let (start, len) = (samples(n.at), samples(n.ms));
    let tau = len as f32 / 4.5;
    for (i, x) in out[start..start + len].iter_mut().enumerate() {
        let w = TAU * n.hz * i as f32 / RATE as f32;
        let fall = |part: f32| (-(i as f32) / (tau * part)).exp();
        let tone = w.sin() * fall(1.)
            + 0.18 * (2. * w).sin() * fall(0.5)
            + 0.05 * (4.2 * w).sin() * fall(0.25);
        *x += n.level * ramp(i, ATTACK) * ramp(len - 1 - i, RELEASE) * tone;
    }
}

/// El sonido en mono a 48 kHz, ya con el volumen de la familia.
fn render(notes: &[Note]) -> Vec<f32> {
    let len = notes.iter().map(|n| samples(n.at) + samples(n.ms)).max();
    let mut out = vec![0.; len.unwrap_or(0)];
    for n in notes {
        add(&mut out, n);
    }
    let peak = out.iter().fold(0f32, |m, x| m.max(x.abs()));
    let window = (RATE / 10) as usize;
    let loud = out
        .chunks(window / 4)
        .enumerate()
        .map(|(k, _)| {
            let at = k * (window / 4);
            let part = &out[at..out.len().min(at + window)];
            (part.iter().map(|x| x * x).sum::<f32>() / window as f32).sqrt()
        })
        .fold(0f32, f32::max);
    if peak > 0. && loud > 0. {
        let gain = (LOUDNESS / loud).min(PEAK / peak);
        for x in &mut out {
            *x *= gain;
        }
    }
    out
}

/// El WAV (mono de 16 bits) del evento, si es de la familia.
pub fn wav(event: usize) -> Option<Vec<u8>> {
    let pcm = render(notes(event)?);
    let data = pcm.len() as u32 * 2;
    let mut v = Vec::with_capacity(44 + data as usize);
    v.extend(b"RIFF");
    v.extend((36 + data).to_le_bytes());
    v.extend(b"WAVEfmt ");
    v.extend(16u32.to_le_bytes());
    v.extend(1u16.to_le_bytes());
    v.extend(1u16.to_le_bytes());
    v.extend(RATE.to_le_bytes());
    v.extend((RATE * 2).to_le_bytes());
    v.extend(2u16.to_le_bytes());
    v.extend(16u16.to_le_bytes());
    v.extend(b"data");
    v.extend(data.to_le_bytes());
    for x in pcm {
        v.extend(((x.clamp(-1., 1.) * 32_767.) as i16).to_le_bytes());
    }
    Some(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAMILY: [usize; 12] = [2, 3, 4, 5, 6, 7, 8, 9, 10, 12, 13, 14];

    fn db(x: f32) -> f32 {
        20. * x.log10()
    }

    /// Lo que hay en el WAV, como lo lee el reproductor (i16 / 32768).
    fn read(event: usize) -> Vec<f32> {
        let v = wav(event).unwrap();
        assert_eq!(&v[..4], b"RIFF");
        assert_eq!(&v[8..16], b"WAVEfmt ");
        assert_eq!(u32::from_le_bytes(v[24..28].try_into().unwrap()), 48_000);
        assert_eq!(&v[36..40], b"data");
        let n = u32::from_le_bytes(v[40..44].try_into().unwrap()) as usize;
        assert_eq!(n + 44, v.len());
        v[44..]
            .chunks(2)
            .map(|b| f32::from(i16::from_le_bytes([b[0], b[1]])) / 32_768.)
            .collect()
    }

    /// El tramo de 100 ms más fuerte, medido muestra a muestra.
    fn loudest(x: &[f32]) -> f32 {
        let n = 4800;
        let mut best = 0f32;
        let mut sum = 0f64;
        for i in 0..x.len() + n {
            sum += x.get(i).map_or(0., |v| f64::from(v * v));
            if i >= n {
                sum -= x.get(i - n).map_or(0., |v| f64::from(v * v));
            }
            best = best.max((sum.max(0.) / n as f64).sqrt() as f32);
        }
        best
    }

    #[test]
    fn family_is_short_even_and_free_of_clicks() {
        let mut levels = Vec::new();
        for event in FAMILY {
            let x = read(event);
            let ms = x.len() / 48;
            assert!((150..=450).contains(&ms), "{event}: {ms} ms");
            let peak = x.iter().fold(0f32, |m, v| m.max(v.abs()));
            assert!(peak <= PEAK + 1e-3, "{event}: pico {}", db(peak));
            assert!(peak > 0.1, "{event}: apenas se oye");
            // Empieza y acaba en silencio, y sube poco a poco.
            assert!(x[0] == 0. && x.last().unwrap().abs() < 1e-3, "{event}");
            let edge = |s: &[f32]| s.iter().fold(0f32, |m, v| m.max(v.abs()));
            assert!(edge(&x[..48]) < 0.1 * peak, "{event}: ataque brusco");
            assert!(edge(&x[x.len() - 48..]) < 0.02 * peak, "{event}: corte");
            // Ningún salto entre muestras mayor que el de la nota más aguda.
            let jump = x.windows(2).fold(0f32, |m, w| m.max((w[1] - w[0]).abs()));
            assert!(jump < peak * TAU * 2.6 * D6 / 48_000., "{event}: {jump}");
            let mean = x.iter().sum::<f32>() / x.len() as f32;
            assert!(mean.abs() < 2e-3, "{event}: continua {mean}");
            levels.push((event, db(loudest(&x))));
        }
        let all = levels.iter().map(|l| l.1);
        let low = all.clone().fold(f32::MAX, f32::min);
        let high = all.fold(f32::MIN, f32::max);
        println!("volumen (100 ms más fuerte, dBFS): {levels:?}");
        assert!(high - low < 1., "desparejo: {low} a {high}");
    }

    #[test]
    fn old_saves_get_the_new_family() {
        // Lo que guardaba una versión anterior: ningún `familia=`.
        let old = "llamada-entrante=1,100\nmensaje=0,35\nmencion=1,100\n";
        assert!(!wants_old(old));
        assert!(wants_old(&format!("{old}{OLD_LINE}\r\n")));
    }

    #[test]
    fn only_those_events_are_made_and_all_differ() {
        let mut seen = Vec::new();
        for event in 0..17 {
            match wav(event) {
                Some(v) => {
                    assert!(FAMILY.contains(&event));
                    assert!(!seen.contains(&v), "{event} repetido");
                    seen.push(v);
                }
                None => assert!(!FAMILY.contains(&event)),
            }
        }
    }

    /// Frecuencia media por cruces por cero de un tramo.
    fn pitch(x: &[f32]) -> f32 {
        let crossings = x.windows(2).filter(|w| w[0] < 0. && w[1] >= 0.).count();
        crossings as f32 * 48_000. / x.len() as f32
    }

    #[test]
    fn on_goes_up_and_off_goes_down() {
        for (on, off) in [(2, 3), (6, 5), (8, 7), (13, 14)] {
            let ends = |x: Vec<f32>| {
                let q = x.len() / 4;
                (pitch(&x[..q / 2]), pitch(&x[x.len() - 2 * q..x.len() - q]))
            };
            let (a, b) = ends(read(on));
            assert!(b > a * 1.1, "{on}: {a} → {b}");
            let (a, b) = ends(read(off));
            assert!(b < a / 1.1, "{off}: {a} → {b}");
        }
    }
}
