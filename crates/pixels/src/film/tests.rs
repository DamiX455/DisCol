//! `muestra.mp4`: 12 fotogramas de 90×70 de una carta de ajuste que gira,
//! con los ajustes de `tools/fondos/fondos.py`.
use super::*;
use crate::mp4::Writer;

const SAMPLE: &[u8] = include_bytes!("muestra.mp4");
/// FNV-1a de cada fotograma en I420, tal como los saca ffmpeg.
const GOOD: [u64; 12] = [
    0x54edf8eb2813cc75,
    0xef8d093a80e50601,
    0xd271bc05d43020cd,
    0xaa6972ea671fa7ff,
    0x87932a0934a8859d,
    0x56647391d9368f82,
    0x2e4f32ac258345ff,
    0xfbd9827e720d94be,
    0x9284fa6851d23cf0,
    0xc65f9fbde6f93849,
    0xf420378b99969934,
    0x138291f822cdc70a,
];

fn sum(film: &Film<impl AsRef<[u8]>>) -> u64 {
    film.planes()
        .iter()
        .flatten()
        .fold(0xcbf29ce484222325, |h, b| {
            (h ^ u64::from(*b)).wrapping_mul(0x100000001b3)
        })
}

/// Todo lo que se ha pintado, junto.
fn picture(film: &mut Film<impl AsRef<[u8]>>, into: &mut [u32]) -> usize {
    let (w, _) = film.size();
    let mut band = vec![0; pitch(w) * BAND];
    let mut painted = 0;
    film.paint(&mut band, |area, band| {
        for (y, row) in area.rows(band, pitch(w)).enumerate() {
            into[(area.y + y) * w + area.x..][..area.w].copy_from_slice(row);
            painted += row.len();
        }
    });
    painted
}

/// Idéntico a ffmpeg, también al dar otra vuelta y con cualquier procesador.
#[test]
fn every_frame_is_exact() {
    for fast in [true, false] {
        let mut film = Film::open(SAMPLE).unwrap();
        assert_eq!(
            (film.size(), film.frames(), film.every()),
            ((90, 70), 12, 33_333)
        );
        film.decoder.fast &= fast;
        for turn in 0..3 {
            for (i, good) in GOOD.iter().enumerate() {
                film.advance().unwrap();
                assert_eq!(
                    (film.frame(), sum(&film)),
                    (i + 1, *good),
                    "vuelta {turn}, {fast}"
                );
            }
        }
        film.advance().unwrap();
        film.rewind();
        film.advance().unwrap();
        assert_eq!(sum(&film), GOOD[0]);
    }
}

/// Pintar solo lo que cambia deja lo mismo que pintarlo todo.
#[test]
fn painting_the_changes_is_enough() {
    let mut film = Film::open(SAMPLE).unwrap();
    let mut kept = vec![0; 90 * 70];
    for _ in 0..30 {
        film.advance().unwrap();
        assert!(picture(&mut film, &mut kept) > 0);
        assert_eq!(picture(&mut film, &mut kept), 0);
        film.touch();
        let mut whole = vec![1; 90 * 70];
        assert_eq!(picture(&mut film, &mut whole), 90 * 70);
        assert!(whole == kept);
        assert!(whole.iter().all(|p| p >> 24 == 255));
    }
}

/// Un archivo roto es un error, nunca un cierre de la app.
#[test]
fn damage_is_an_error() {
    for n in (0..SAMPLE.len()).step_by(37) {
        if let Ok(mut film) = Film::open(&SAMPLE[..n]) {
            while film.advance().is_ok() && film.frame() < 12 {}
        }
    }
    let mut seed = 7u32;
    let mut next = || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        seed as usize >> 8
    };
    for _ in 0..3_000 {
        let mut bad = SAMPLE.to_vec();
        for _ in 0..1 + next() % 4 {
            let at = next() % bad.len();
            bad[at] = next() as u8;
        }
        if let Ok(mut film) = Film::open(bad) {
            // Tamaños disparatados: basta con que se abran.
            for _ in 0..if film.size().0 < 200 { 12 } else { 1 } {
                _ = film.advance();
            }
        }
    }
}

/// Lo que se guarda se vuelve a leer igual, y ocupa menos al descodificarlo.
#[test]
fn a_saved_video_is_the_same() {
    let track = Track::open(SAMPLE).unwrap();
    let mut writer = Writer::default();
    let mut at = Cursor::default();
    for i in 0..track.frames {
        let mut annexb = Vec::new();
        if i == 0 {
            for nal in [&track.sps, &track.pps] {
                annexb.extend([0, 0, 0, 1]);
                annexb.extend(&SAMPLE[nal.clone()]);
            }
        }
        for nal in nals(&SAMPLE[track.next(SAMPLE, &mut at).unwrap()]) {
            annexb.extend([0, 0, 1]);
            annexb.extend(nal);
        }
        writer.push(&annexb);
    }
    assert!(!writer.is_empty() && writer.len() < SAMPLE.len());
    let saved = writer.finish(25).unwrap();
    let mut film = Film::open(&saved).unwrap();
    assert_eq!(
        (film.size(), film.frames(), film.every()),
        ((90, 70), 12, 40_000)
    );
    for good in GOOD {
        film.advance().unwrap();
        assert_eq!(sum(&film), good);
    }
    assert!(Writer::default().finish(30).is_err());
}
