//! Sonidos del soundboard que suenan en la llamada: se mezclan en la salida
//! que la llamada ya tiene abierta. Todo se suelta al colgar; entre sonidos
//! solo quedan sus archivos comprimidos, con un tope.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use dl_voice::{Clip, FRAME_SAMPLES, StereoFrame};

/// Sonidos a la vez; el más antiguo deja el sitio.
const MAX_PLAYING: usize = 4;
/// Archivos guardados durante la llamada y su tamaño total.
const MAX_FILES: usize = 8;
const MAX_KEPT: usize = 1024 * 1024;
/// Los sonidos duran 5,2 s como mucho: ninguno pasa de aquí.
const MAX_FRAMES: u32 = 8 * 50;

struct Playing {
    clip: Clip,
    gain: f32,
    frames: u32,
}

struct Board {
    playing: Vec<Playing>,
    files: Vec<(u64, Arc<[u8]>)>,
}

static BOARD: Mutex<Board> = Mutex::new(Board {
    playing: Vec::new(),
    files: Vec::new(),
});
/// Algo suena: evita el cerrojo en cada trama de una llamada normal.
static ACTIVE: AtomicBool = AtomicBool::new(false);

fn lock() -> MutexGuard<'static, Board> {
    BOARD.lock().unwrap_or_else(|p| p.into_inner())
}

impl Board {
    fn keep(&mut self, id: u64, data: &Arc<[u8]>) {
        self.files.retain(|f| f.0 != id);
        self.files.push((id, Arc::clone(data)));
        while self.files.len() > MAX_FILES
            || self.files.iter().map(|f| f.1.len()).sum::<usize>() > MAX_KEPT
        {
            self.files.remove(0);
        }
    }

    fn play(&mut self, data: Arc<[u8]>, gain: f32) -> bool {
        let Some(clip) = Clip::open(data) else {
            return false;
        };
        if self.playing.len() >= MAX_PLAYING {
            self.playing.remove(0);
        }
        self.playing.push(Playing {
            clip,
            gain,
            frames: 0,
        });
        true
    }

    fn mix_into(&mut self, mix: &mut StereoFrame) {
        let mut frame = [0.; 2 * FRAME_SAMPLES];
        self.playing.retain_mut(|p| {
            p.frames += 1;
            if p.frames > MAX_FRAMES || !p.clip.frame(&mut frame) {
                return false;
            }
            for (m, x) in mix.iter_mut().zip(&frame) {
                *m = (*m + x * p.gain).clamp(-1., 1.);
            }
            true
        });
    }
}

/// El archivo del sonido, si ya se bajó en esta llamada.
pub fn file(id: u64) -> Option<Arc<[u8]>> {
    lock().files.iter().find(|f| f.0 == id).map(|f| f.1.clone())
}

/// Guarda el archivo y lo hace sonar. `false` si no se entiende.
pub fn play(id: u64, data: Arc<[u8]>, gain: f32) -> bool {
    let mut b = lock();
    b.keep(id, &data);
    let ok = b.play(data, gain);
    ACTIVE.store(!b.playing.is_empty(), Ordering::Relaxed);
    ok
}

/// Suma 20 ms de lo que suene; `deaf`: pasa el tiempo sin oírse.
pub fn mix_into(mix: &mut StereoFrame, deaf: bool) {
    if !ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    let mut b = lock();
    if deaf {
        b.mix_into(&mut [0.; 2 * FRAME_SAMPLES]);
    } else {
        b.mix_into(mix);
    }
    if b.playing.is_empty() {
        b.playing = Vec::new();
        ACTIVE.store(false, Ordering::Relaxed);
    }
}

/// Fin de la llamada: fuera todo.
pub fn clear() {
    let mut b = lock();
    b.playing = Vec::new();
    b.files = Vec::new();
    ACTIVE.store(false, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;
    use dl_voice::{Encoder, OggWriter};

    fn sound(frames: usize) -> Arc<[u8]> {
        let mut e = Encoder::note().unwrap();
        let mut w = OggWriter::new(1, e.lookahead() as u16);
        let mut buf = [0; 1500];
        for _ in 0..frames {
            let pcm = std::array::from_fn(|i| ((i as f32) * 0.06).sin() * 0.4);
            let n = e.encode(&pcm, &mut buf).unwrap();
            w.push(&buf[..n]);
        }
        w.finish((frames * FRAME_SAMPLES) as u64).into()
    }

    fn empty() -> Board {
        Board {
            playing: Vec::new(),
            files: Vec::new(),
        }
    }

    #[test]
    fn sounds_mix_at_their_volume_and_end() {
        let mut b = empty();
        assert!(b.play(sound(10), 0.5));
        assert!(!b.play(Arc::from(&b"nada"[..]), 1.));
        let mut peak = 0f32;
        let mut n = 0;
        while !b.playing.is_empty() {
            let mut mix = [0.; 2 * FRAME_SAMPLES];
            b.mix_into(&mut mix);
            peak = mix.iter().fold(peak, |m, x| m.max(x.abs()));
            n += 1;
            assert!(n < 100);
        }
        assert!((9..=12).contains(&n), "{n}");
        assert!((0.1..0.3).contains(&peak), "{peak}");
    }

    #[test]
    fn at_most_four_and_a_small_cache() {
        let mut b = empty();
        let s = sound(5);
        for id in 0..20 {
            b.keep(id, &s);
            b.play(Arc::clone(&s), 1.);
        }
        assert_eq!((b.playing.len(), b.files.len()), (MAX_PLAYING, MAX_FILES));
        assert_eq!(b.files.last().unwrap().0, 19);
        b.keep(99, &Arc::from(vec![0; MAX_KEPT + 1]));
        assert!(b.files.is_empty());
    }

    #[test]
    fn an_endless_file_is_cut() {
        let mut b = empty();
        b.play(sound(MAX_FRAMES as usize + 50), 1.);
        let mut mix = [0.; 2 * FRAME_SAMPLES];
        for _ in 0..=MAX_FRAMES {
            b.mix_into(&mut mix);
        }
        assert!(b.playing.is_empty());
    }
}
