//! Una canción abierta: un hilo la descodifica y llena un anillo de PCM con
//! menos de un segundo; la salida de sonido lo vacía.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use lily_proto::{Code, Fault};
use symphonia::core::io::MediaSource;

use crate::decode::Decoder;
use crate::dsp::Loudness;
use crate::net::{Net, Result};
use crate::resample::Converter;
use crate::stream::{self, Remote, Stopper};
use crate::wave::Shape;

/// Dónde está el sonido de una canción.
pub enum Input {
    File(std::path::PathBuf),
    Remote(Remote),
    /// Un tono callado, para `--mock` y las pruebas.
    Tone {
        ms: u64,
    },
    #[cfg(test)]
    Raw(tests::Raw, bool),
}

pub struct Pcm {
    state: Mutex<State>,
    wake: Condvar,
    /// Volumen medido, en centésimas de LUFS + 100; 0 si aún no se sabe.
    lufs: AtomicU32,
    /// Muestras sonadas desde que se abrió: para el historial.
    heard: AtomicU64,
    /// La salida la está haciendo sonar ahora mismo.
    sounding: AtomicBool,
}

struct State {
    ring: Box<[f32]>,
    /// En muestras estéreo.
    head: usize,
    len: usize,
    rate: u32,
    dur_ms: u64,
    live: bool,
    opened: bool,
    /// Posición en la canción de la primera muestra del anillo.
    base_ms: u64,
    taken: u64,
    eof: bool,
    failed: Option<Fault>,
    stop: bool,
    /// Salto pedido; cambia `turn` cada vez.
    seek: Option<u64>,
    /// Número de saltos pedidos, y a cuál corresponde lo que hay en el anillo.
    turn: u32,
    filled: u32,
    /// Hasta qué salto ha bajado ya el volumen la salida.
    faded: u32,
    now: String,
    /// Sus picos, si ya se descodificó entera.
    wave: Option<Vec<u8>>,
}

/// Una foto del estado, para el reproductor.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Look {
    pub opened: bool,
    pub live: bool,
    pub pos_ms: u64,
    pub dur_ms: u64,
    /// Ya no queda nada por descodificar.
    pub eof: bool,
    /// Lista para sonar sin cortes.
    pub ready: bool,
    pub empty: bool,
    /// Yendo a otra parte de la canción.
    pub seeking: bool,
    /// Sale sonido de verdad: ni espera a la red ni a que haya altavoz.
    pub sounding: bool,
    pub failed: Option<Fault>,
    pub now: String,
}

#[derive(Clone)]
pub struct Deck {
    pub id: u64,
    pcm: Arc<Pcm>,
    net: Arc<Mutex<Option<Stopper>>>,
}

/// Lo que ve la salida al pedir sonido.
pub struct Pull {
    /// Muestras entregadas.
    pub frames: usize,
    /// No queda ni quedará nada.
    pub eof: bool,
}

impl Deck {
    /// Abre la canción en su propio hilo. `find` dice dónde está el sonido.
    pub fn open(
        id: u64,
        net: Arc<Net>,
        at_ms: u64,
        find: impl FnOnce() -> Result<Input> + Send + 'static,
    ) -> Self {
        let deck = Self {
            id,
            pcm: Arc::new(Pcm {
                state: Mutex::new(State {
                    ring: Box::default(),
                    head: 0,
                    len: 0,
                    rate: 48_000,
                    dur_ms: 0,
                    live: false,
                    opened: false,
                    base_ms: at_ms,
                    taken: 0,
                    eof: false,
                    failed: None,
                    stop: false,
                    seek: None,
                    turn: 0,
                    filled: 0,
                    faded: 0,
                    now: String::new(),
                    wave: None,
                }),
                wake: Condvar::new(),
                lufs: AtomicU32::new(0),
                heard: AtomicU64::new(0),
                sounding: AtomicBool::new(false),
            }),
            net: Arc::default(),
        };
        let task = deck.clone();
        let started = std::thread::Builder::new()
            .name("lily-son".into())
            .stack_size(512 * 1024)
            .spawn(move || {
                // Un archivo hostil puede hacer fallar a un descodificador:
                // se pierde esa canción, no el motor.
                let work = std::panic::AssertUnwindSafe(|| task.work(&net, at_ms, find));
                let result = std::panic::catch_unwind(work).unwrap_or_else(|_| {
                    Err(Fault::new(Code::Unsupported, "El archivo está dañado."))
                });
                let mut state = task.lock();
                match result {
                    Ok(()) => state.eof = true,
                    Err(fault) => state.failed = Some(fault),
                }
            });
        if started.is_err() {
            deck.lock().failed = Some(Fault::new(Code::Internal, "No se pudo abrir la canción."));
        }
        deck
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.pcm
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub fn close(&self) {
        self.lock().stop = true;
        self.pcm.wake.notify_all();
        if let Some(stopper) = self
            .net
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            stopper.stop();
        }
    }

    pub fn seek(&self, ms: u64) {
        let mut state = self.lock();
        if state.live {
            return;
        }
        state.seek = Some(ms);
        state.turn += 1;
        // Puede haber terminado ya: vuelve a haber canción por delante.
        state.eof = false;
        drop(state);
        self.pcm.wake.notify_all();
    }

    pub fn look(&self) -> Look {
        let state = self.lock();
        let pos_ms = match state.seek {
            Some(ms) => ms,
            None => state.base_ms + state.taken * 1000 / u64::from(state.rate),
        };
        Look {
            opened: state.opened,
            live: state.live,
            pos_ms: if state.dur_ms > 0 {
                pos_ms.min(state.dur_ms)
            } else {
                pos_ms
            },
            dur_ms: state.dur_ms,
            eof: state.eof,
            ready: state.eof
                || (state.filled == state.turn && state.len * 4 >= state.rate as usize),
            empty: state.len == 0,
            seeking: state.seek.is_some(),
            sounding: self.pcm.sounding.load(Ordering::Relaxed),
            failed: state.failed.clone(),
            now: state.now.clone(),
        }
    }

    pub fn set_sounding(&self, on: bool) {
        self.pcm.sounding.store(on, Ordering::Relaxed);
    }

    pub fn lufs(&self) -> Option<f32> {
        match self.pcm.lufs.load(Ordering::Relaxed) {
            0 => None,
            n => Some(n as f32 / 100. - 100.),
        }
    }

    /// Volumen ya sabido de otra vez, hasta que haya una medida nueva.
    pub fn set_lufs(&self, lufs: f32) {
        self.pcm.lufs.store(
            ((lufs + 100.).clamp(1., 120.) * 100.) as u32,
            Ordering::Relaxed,
        );
    }

    /// Sus picos, si sonó entera: ver [`crate::wave`].
    pub fn wave(&self) -> Option<Vec<u8>> {
        self.lock().wave.take()
    }

    /// Frecuencia de la canción, y el último salto pedido.
    pub fn shape(&self) -> (u32, u32) {
        let state = self.lock();
        (state.rate, state.turn)
    }

    pub fn heard_ms(&self) -> u64 {
        self.pcm.heard.load(Ordering::Relaxed) * 1000 / u64::from(self.lock().rate)
    }

    /// La salida: hasta `frames` muestras del salto `turn`, añadidas a `out`.
    /// Lo de otro salto no se entrega.
    pub fn pull(&self, out: &mut Vec<f32>, frames: usize, turn: u32) -> Pull {
        let mut state = self.lock();
        let n = if state.filled == turn {
            frames.min(state.len)
        } else {
            0
        };
        if n > 0 {
            let size = state.ring.len() / 2;
            let first = n.min(size - state.head);
            out.extend_from_slice(&state.ring[state.head * 2..(state.head + first) * 2]);
            out.extend_from_slice(&state.ring[..(n - first) * 2]);
            state.head = (state.head + n) % size;
            state.len -= n;
            state.taken += n as u64;
            self.pcm.heard.fetch_add(n as u64, Ordering::Relaxed);
        }
        let pull = Pull {
            frames: n,
            eof: (state.eof || state.failed.is_some())
                && state.len == 0
                && state.filled == state.turn,
        };
        drop(state);
        if n > 0 {
            self.pcm.wake.notify_all();
        }
        pull
    }

    /// La salida ya calló lo anterior al salto `turn`: se puede tirar.
    pub fn faded(&self, turn: u32) {
        self.lock().faded = turn;
        self.pcm.wake.notify_all();
    }

    fn work(&self, net: &Arc<Net>, at_ms: u64, find: impl FnOnce() -> Result<Input>) -> Result<()> {
        let input = find()?;
        if self.lock().stop {
            return Ok(());
        }
        let (source, hint, live): (Box<dyn MediaSource>, String, bool) = match input {
            Input::File(path) => {
                let file = std::fs::File::open(&path)
                    .map_err(|_| Fault::new(Code::NotFound, "El archivo ya no está."))?;
                let hint = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or_default();
                (Box::new(file), hint.to_owned(), false)
            }
            Input::Remote(remote) => {
                let deck = self.clone();
                let opened = stream::open(net, remote, Box::new(move |now| deck.lock().now = now))?;
                *self.net.lock().unwrap_or_else(PoisonError::into_inner) =
                    Some(opened.source.stopper());
                if self.lock().stop {
                    return Ok(());
                }
                (Box::new(opened.source), opened.mime, opened.live)
            }
            Input::Tone { ms } => return self.tone(at_ms, ms),
            #[cfg(test)]
            Input::Raw(raw, live) => (Box::new(raw), String::new(), live),
        };
        let coarse = !hint.is_empty() && hint.contains('/');
        let mut decoder = Decoder::open(source, &hint, coarse)?;
        let base = if at_ms > 0 && !live {
            decoder.seek(at_ms).unwrap_or(0)
        } else {
            0
        };
        // Más de 96 kHz no se oye y ocuparía el doble. La frecuencia del anillo
        // ya no cambia: si una emisora cambia la suya, se pasa a esta.
        let mut rate = decoder.rate;
        while rate > 96_000 {
            rate /= 2;
        }
        let mut converter = Converter::new(decoder.rate, rate);
        self.ready(rate, decoder.dur_ms, live, base);
        // El volumen se mide por adelantado; la salida lo aplica al sonar.
        let mut meter = Loudness::new(rate);
        // En qué muestra de la canción va lo descodificado, y qué forma tiene.
        let place = |ms: u64| ms * u64::from(rate) / 1000;
        let (mut shape, mut at) = (Shape::new(rate), place(base));
        let mut audio = Vec::new();
        let (mut more, mut fed) = (true, 0);
        loop {
            if more && fed == audio.len() {
                audio.clear();
                fed = 0;
                more = decoder.next(&mut audio)?;
                if decoder.rate != converter.from() {
                    converter.reset(decoder.rate);
                }
                converter.run(&mut audio);
                meter.push(&audio);
                if let Some(lufs) = meter.lufs() {
                    self.set_lufs(lufs);
                }
                if !live {
                    shape.push(at, &audio);
                    at += audio.len() as u64 / 2;
                    if !more && let Some(wave) = shape.peaks(at) {
                        self.lock().wave = Some(wave);
                    }
                }
            }
            match self.feed(&audio[fed..], !more) {
                Next::More => fed = audio.len(),
                Next::Stop => return Ok(()),
                Next::Seek { ms, turn, left } => match decoder.seek(ms) {
                    Ok(ms) => {
                        self.landed(turn, ms);
                        at = place(ms);
                        converter.reset(decoder.rate);
                        (more, fed) = (true, audio.len());
                    }
                    // Si no se puede saltar, sigue sonando por donde iba, y la
                    // posición vuelve a su sitio.
                    Err(fault) if fault.code == Code::Unsupported => {
                        self.refused(turn);
                        fed = audio.len() - left;
                    }
                    Err(fault) => return Err(fault),
                },
            }
        }
    }

    fn ready(&self, rate: u32, dur_ms: u64, live: bool, base_ms: u64) {
        let mut state = self.lock();
        // Tres cuartos de segundo: siempre cabe el cuarto que pide `look`.
        let frames = rate as usize * 3 / 4;
        state.ring = vec![0.; frames * 2].into();
        (state.rate, state.dur_ms, state.live) = (rate, dur_ms, live);
        (state.base_ms, state.opened) = (base_ms, true);
    }

    /// Mete `audio` en el anillo, esperando sitio. Con `last`, espera a que
    /// se oiga todo: aún pueden pedir un salto atrás.
    fn feed(&self, mut audio: &[f32], last: bool) -> Next {
        let mut state = self.lock();
        loop {
            if state.stop {
                return Next::Stop;
            }
            if state.seek.is_some() {
                // Deja que la salida baje el volumen antes de tirar lo viejo.
                let turn = state.turn;
                let (next, _) = self
                    .pcm
                    .wake
                    .wait_timeout_while(state, Duration::from_millis(200), |s| {
                        !s.stop && s.faded != turn && s.len > 0
                    })
                    .unwrap_or_else(PoisonError::into_inner);
                state = next;
                state.eof = false;
                return match state.seek {
                    Some(ms) => Next::Seek {
                        ms,
                        turn: state.turn,
                        left: audio.len(),
                    },
                    None => Next::More,
                };
            }
            let size = state.ring.len() / 2;
            let n = (size - state.len).min(audio.len() / 2);
            if n > 0 {
                let at = (state.head + state.len) % size;
                let first = n.min(size - at);
                state.ring[at * 2..(at + first) * 2].copy_from_slice(&audio[..first * 2]);
                state.ring[..(n - first) * 2].copy_from_slice(&audio[first * 2..n * 2]);
                state.len += n;
                audio = &audio[n * 2..];
            }
            if audio.is_empty() {
                if !last {
                    return Next::More;
                }
                state.eof = true;
            }
            state = self
                .pcm
                .wake
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Lo que se escriba desde ahora es del salto `turn`, a partir de `ms`.
    fn landed(&self, turn: u32, ms: u64) {
        let mut state = self.lock();
        // Si llegó otro salto mientras tanto, `feed` lo verá enseguida.
        if state.turn == turn {
            state.seek = None;
        }
        (state.head, state.len, state.taken, state.base_ms) = (0, 0, 0, ms);
        state.filled = turn;
    }

    /// No se pudo saltar: lo del anillo sigue valiendo, y su posición también.
    fn refused(&self, turn: u32) {
        let mut state = self.lock();
        if state.turn == turn {
            state.seek = None;
        }
        state.filled = turn;
    }

    fn tone(&self, at_ms: u64, ms: u64) -> Result<()> {
        const RATE: u32 = 48_000;
        self.ready(RATE, ms, false, at_ms.min(ms));
        let total = ms * u64::from(RATE) / 1000;
        let mut at = at_ms * u64::from(RATE) / 1000;
        let mut audio = Vec::new();
        loop {
            audio.clear();
            // Golpes a 120 por minuto, para que el ritmo tenga qué medir.
            for i in at..total.min(at + 4800) {
                let beat = (i % 24_000) as f32 / RATE as f32;
                let hit = (-beat * 30.).exp() * (std::f32::consts::TAU * 60. * beat).sin();
                audio.extend([hit * 0.5; 2]);
            }
            at += audio.len() as u64 / 2;
            match self.feed(&audio, at >= total) {
                Next::More => {}
                Next::Stop => return Ok(()),
                Next::Seek { ms, turn, .. } => {
                    at = ms * u64::from(RATE) / 1000;
                    self.landed(turn, ms);
                }
            }
        }
    }
}

enum Next {
    More,
    Stop,
    Seek {
        ms: u64,
        /// Número de salto.
        turn: u32,
        /// Lo que quedó sin meter en el anillo.
        left: usize,
    },
}

#[cfg(test)]
pub mod tests {
    use std::io::{Cursor, Read, Seek, SeekFrom};
    use std::sync::atomic::AtomicUsize;
    use std::time::Instant;

    use super::*;

    /// Un archivo que se puede leer pero quizá no recorrer, y que llega poco a
    /// poco: solo hasta `limit` bytes.
    pub struct Raw {
        pub data: Cursor<Vec<u8>>,
        pub seekable: bool,
        pub limit: Arc<AtomicUsize>,
    }
    impl Read for Raw {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            let at = self.data.position() as usize;
            if at >= self.data.get_ref().len() {
                return Ok(0);
            }
            while self.limit.load(Ordering::Relaxed) <= at {
                std::thread::sleep(Duration::from_millis(1));
            }
            let n = out.len().min(self.limit.load(Ordering::Relaxed) - at);
            self.data.read(&mut out[..n])
        }
    }
    impl Seek for Raw {
        fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
            assert!(self.seekable, "no se puede");
            self.data.seek(to)
        }
    }
    impl MediaSource for Raw {
        fn is_seekable(&self) -> bool {
            self.seekable
        }
        fn byte_len(&self) -> Option<u64> {
            self.seekable.then(|| self.data.get_ref().len() as u64)
        }
    }

    /// WAV estéreo de 16 bits con un tono de 440 Hz.
    pub fn wav(rate: u32, ms: u32) -> Vec<u8> {
        let frames = (u64::from(rate) * u64::from(ms) / 1000) as u32;
        let mut wav = b"RIFF".to_vec();
        wav.extend((36 + frames * 4).to_le_bytes());
        wav.extend(b"WAVEfmt \x10\0\0\0\x01\0\x02\0");
        wav.extend(rate.to_le_bytes());
        wav.extend((rate * 4).to_le_bytes());
        wav.extend(b"\x04\0\x10\0data");
        wav.extend((frames * 4).to_le_bytes());
        for i in 0..frames {
            let wave = (std::f64::consts::TAU * 440. * f64::from(i) / f64::from(rate)).sin();
            wav.extend([(wave * 8_000.) as i16; 2].map(i16::to_le_bytes).concat());
        }
        wav
    }

    fn open(data: Vec<u8>, seekable: bool, live: bool) -> Deck {
        let raw = Raw {
            data: Cursor::new(data),
            seekable,
            limit: Arc::new(AtomicUsize::new(usize::MAX)),
        };
        Deck::open(1, Arc::new(Net::local()), 0, move || {
            Ok(Input::Raw(raw, live))
        })
    }

    fn until(deck: &Deck, wanted: impl Fn(&Look) -> bool) -> Look {
        let time = Instant::now();
        loop {
            let look = deck.look();
            if wanted(&look) {
                return look;
            }
            assert!(time.elapsed() < Duration::from_secs(10), "{look:?}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Lo que oiría la salida, hasta `frames` muestras o el final.
    fn hear(deck: &Deck, frames: usize) -> Vec<f32> {
        let (mut out, turn) = (Vec::new(), deck.shape().1);
        while out.len() < frames * 2 {
            until(deck, |l| l.ready || l.failed.is_some());
            let left = (frames - out.len() / 2).min(480);
            if deck.pull(&mut out, left, turn).eof {
                break;
            }
        }
        out
    }

    /// Hz contando cuándo cruza el cero.
    fn pitch(sound: &[f32], rate: u32) -> f32 {
        let left: Vec<f32> = sound.iter().step_by(2).copied().collect();
        let crosses = left.windows(2).filter(|w| w[0] < 0. && w[1] >= 0.).count();
        crosses as f32 * rate as f32 / left.len() as f32
    }

    #[test]
    fn studio_rates_play_too() {
        for rate in [192_000u32, 384_000, 768_000] {
            let deck = open(wav(rate, 1_000), true, false);
            let sound = hear(&deck, usize::MAX / 4);
            assert!(deck.look().failed.is_none(), "{:?}", deck.look());
            assert_eq!(deck.shape().0, 96_000);
            assert!((95_800..=96_000).contains(&(sound.len() / 2)));
            let hz = pitch(&sound[200..], 96_000);
            assert!((hz - 440.).abs() < 2., "{rate}: {hz}");
            // Ni un corte: la pendiente nunca pasa de la del tono.
            let jump = sound[200..].windows(3).map(|w| (w[2] - w[0]).abs());
            assert!(jump.fold(0., f32::max) < 0.0073);
            let power = sound.iter().map(|s| s * s).sum::<f32>() / sound.len() as f32;
            assert!((power.sqrt() - 0.1726).abs() < 0.002, "{}", power.sqrt());
        }
    }

    #[test]
    fn a_jump_that_cannot_be_goes_on_from_the_same_place() {
        let deck = open(include_bytes!("../pruebas/tono.mp3").to_vec(), false, false);
        let rate = until(&deck, |l| l.ready)
            .opened
            .then(|| deck.shape().0)
            .unwrap();
        let mut sound = hear(&deck, rate as usize);
        for _ in 0..2 {
            let before = deck.look().pos_ms;
            deck.seek(100);
            deck.faded(deck.shape().1);
            let look = until(&deck, |l| !l.seeking);
            assert_eq!(look.pos_ms, before);
            sound.extend(hear(&deck, rate as usize));
            assert!(deck.look().failed.is_none());
        }
        // Ni se perdió ni se repitió nada: es el tono entero, sin cortes.
        sound.extend(hear(&deck, usize::MAX / 4));
        let ms = sound.len() / 2 * 1000 / rate as usize;
        assert!(ms.abs_diff(3_000) < 120, "{ms}");
        let middle = &sound[rate as usize / 2..rate as usize * 5];
        let jump = middle.windows(3).map(|w| (w[2] - w[0]).abs());
        assert!(jump.fold(0., f32::max) < 0.01);
    }

    #[test]
    fn a_radio_may_change_its_rate() {
        // Tres canciones seguidas, a 44,1, 48 y 32 kHz.
        let data = include_bytes!("../pruebas/cadena.ogg").to_vec();
        let deck = open(data, false, true);
        let sound = hear(&deck, usize::MAX / 4);
        assert!(deck.look().failed.is_none(), "{:?}", deck.look());
        let second = 44_100 * 2;
        assert!(
            sound.len().abs_diff(second * 3) < second / 20,
            "{}",
            sound.len()
        );
        for i in 0..3 {
            let part = &sound[i * second + second / 10..(i + 1) * second - second / 10];
            assert!((pitch(part, 44_100) - 440.).abs() < 3., "{i}");
        }
    }
}
