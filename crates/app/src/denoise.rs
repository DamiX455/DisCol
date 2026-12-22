//! Supresión de ruido del micrófono (como Krisp en Discord) y umbral de voz.
//!
//! Usa RNNoise en Rust puro (`nnnoiseless`): una red recurrente pequeña
//! (pesos `i8` de ~85 KB dentro del ejecutable, sin copiarlos a la RAM) que
//! calcula 22 ganancias por banda cada 10 ms. Sin GPU ni hilos propios: corre
//! en la tarea de voz, sobre la trama de 20 ms (dos tramas RNNoise de 480
//! muestras) antes del codificador Opus.
//!
//! Cuatro niveles ([`Level`]): desactivada; baja (RNNoise mezclado con un
//! 35 % de la señal original y una puerta suave de -10 dB); media (RNNoise
//! entero y la puerta de -30 dB) y alta (RNNoise, una puerta que pide más
//! señal para abrirse y cierra a -46 dB, y un expansor que baja el residuo
//! que queda cerca del suelo de ruido mientras está abierta). En alta, los
//! impulsos aislados sin voz probable no abren la puerta.
//!
//! El estado ([`Denoiser`], unos 30 KB) solo existe mientras hay llamada y la
//! opción está encendida; se suelta al apagarla o al colgar. Añade 10 ms de
//! retardo (la mitad solapada de la ventana de RNNoise).
//!
//! Las preferencias viven en `%LOCALAPPDATA%\DiscordLigero\ruido.ini`
//! (`nivel=2`, `umbral=-34`): sin secretos. Un archivo antiguo con
//! `supresion=1|0` se lee como media o desactivada.

use std::path::PathBuf;
use std::sync::Once;
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};

use dl_voice::MonoFrame;
use nnnoiseless::DenoiseState;

/// Muestras de una trama RNNoise (10 ms a 48 kHz).
const RNN_FRAME: usize = DenoiseState::FRAME_SIZE;
/// RNNoise trabaja en la escala de `i16`; el resto de la voz en ±1.
const SCALE: f32 = 32_768.;

/// Puerta adaptativa tras RNNoise (sin retardo: decide con el bloque de
/// 10 ms que ya tiene). RNNoise apenas toca el ruido de banda ancha y
/// estable (soplido, siseo, ruido blanco); la puerta lo cierra cuando no
/// hay nada por encima del suelo de ruido.
///
/// El suelo es el bloque más silencioso del último tramo (estadística de
/// mínimos, 1,5 s): baja al instante y sube en cuanto el ruido crece.
const FLOOR_BLOCKS: usize = 150;
/// Bloques de arranque de RNNoise que no cuentan para el suelo.
const WARM_BLOCKS: u8 = 3;
/// Suelo mínimo (-100 dBFS de potencia), para que el silencio digital no lo
/// deje en cero.
const FLOOR_MIN: f32 = 1e-10;

/// Nivel de la supresión de ruido.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Level {
    Off,
    Low,
    #[default]
    Medium,
    High,
}

impl Level {
    /// 0–3, el orden del selector de la interfaz.
    pub fn index(self) -> i32 {
        match self {
            Level::Off => 0,
            Level::Low => 1,
            Level::Medium => 2,
            Level::High => 3,
        }
    }

    /// Lo que no se entienda queda en media.
    pub fn from_index(i: i32) -> Self {
        match i {
            0 => Level::Off,
            1 => Level::Low,
            3 => Level::High,
            _ => Level::Medium,
        }
    }

    fn tuning(self) -> Tuning {
        match self {
            // Desactivada no llega a crear el filtro; por si acaso, media.
            Level::Off | Level::Medium => Tuning {
                dry: 0.,
                open_ratio: 4.,
                closed_gain: 0.031_6,
                hold: 15,
                residual: false,
            },
            Level::Low => Tuning {
                dry: 0.35,
                open_ratio: 2.,
                closed_gain: 0.316,
                hold: 25,
                residual: false,
            },
            Level::High => Tuning {
                dry: 0.,
                open_ratio: 16.,
                closed_gain: 0.005,
                hold: 12,
                residual: true,
            },
        }
    }
}

/// Cómo limpia cada nivel.
#[derive(Debug, Clone, Copy)]
struct Tuning {
    /// Parte de la señal original (retrasada 10 ms, como la de RNNoise)
    /// que se mezcla con la limpia: 0 = solo RNNoise.
    dry: f32,
    /// Energía sobre el suelo que abre la puerta (4 = 6 dB).
    open_ratio: f32,
    /// Ganancia con la puerta cerrada.
    closed_gain: f32,
    /// Bloques de 10 ms que la puerta sigue abierta tras la última voz.
    hold: u8,
    /// Expansor del residuo: con la puerta abierta, lo que queda cerca del
    /// suelo baja en proporción (la voz, muy por encima, no se toca).
    residual: bool,
}

/// Umbral de voz por defecto, en dBFS: el RMS de 0,02 que la voz usaba fijo.
pub const DEFAULT_THRESHOLD_DB: i32 = -34;
/// Límites del umbral que ofrece la interfaz.
pub const MIN_THRESHOLD_DB: i32 = -70;
pub const MAX_THRESHOLD_DB: i32 = -10;

// ------------------------------------------------------------------ filtro

/// Estado de RNNoise para una llamada. Grande (por eso va en una `Box`).
pub struct Denoiser {
    state: Box<DenoiseState<'static>>,
    tuning: Tuning,
    rnn_in: [f32; RNN_FRAME],
    /// El bloque de entrada anterior (escala ±1): la señal original alineada
    /// con la salida de RNNoise, para el nivel bajo.
    dry: [f32; RNN_FRAME],
    rnn_out: [f32; RNN_FRAME],
    out: MonoFrame,
    /// Puerta: potencia (±1) de los últimos bloques, el siguiente a
    /// escribir, bloques de espera y ganancia del último bloque.
    powers: [f32; FLOOR_BLOCKS],
    next: usize,
    warm: u8,
    hold: u8,
    gain: f32,
}

impl Denoiser {
    pub fn new(level: Level) -> Box<Self> {
        Box::new(Self {
            state: DenoiseState::new(),
            tuning: level.tuning(),
            rnn_in: [0.; RNN_FRAME],
            dry: [0.; RNN_FRAME],
            rnn_out: [0.; RNN_FRAME],
            out: [0.; dl_voice::FRAME_SAMPLES],
            powers: [f32::MAX; FLOOR_BLOCKS],
            next: 0,
            warm: WARM_BLOCKS,
            hold: 0,
            gain: 1.,
        })
    }

    /// Limpia una trama de 20 ms (mono, 48 kHz, ±1). La salida va
    /// 10 ms (480 muestras) por detrás de la entrada.
    /// Cambia de nivel sin soltar el estado de RNNoise.
    pub fn set_level(&mut self, level: Level) {
        self.tuning = level.tuning();
    }

    pub fn process(&mut self, pcm: &MonoFrame) -> &MonoFrame {
        let dry = self.tuning.dry;
        let wet = 1. - dry;
        for start in (0..pcm.len()).step_by(RNN_FRAME) {
            let block = start..start + RNN_FRAME;
            for (dst, &src) in self.rnn_in.iter_mut().zip(&pcm[block.clone()]) {
                *dst = src * SCALE;
            }
            let speech = self.state.process_frame(&mut self.rnn_out, &self.rnn_in);
            let target = self.gate(speech);
            // Rampa lineal de la ganancia a lo largo del bloque: sin clics.
            let step = (target - self.gain) / RNN_FRAME as f32;
            for ((dst, &src), &orig) in self.out[block.clone()]
                .iter_mut()
                .zip(&self.rnn_out)
                .zip(&self.dry)
            {
                self.gain += step;
                let x = src / SCALE * wet + orig * dry;
                *dst = (x * self.gain).clamp(-1., 1.);
            }
            self.gain = target;
            self.dry.copy_from_slice(&pcm[block]);
        }
        &self.out
    }

    /// Ganancia de la puerta para el bloque que acaba de salir de RNNoise.
    fn gate(&mut self, speech: f32) -> f32 {
        let power =
            self.rnn_out.iter().map(|x| x * x).sum::<f32>() / (RNN_FRAME as f32 * SCALE * SCALE);
        // Los primeros bloques de RNNoise salen casi mudos (arranque): no
        // cuentan para el suelo.
        if self.warm > 0 {
            self.warm -= 1;
        } else {
            self.powers[self.next] = power;
            self.next = (self.next + 1) % FLOOR_BLOCKS;
        }
        let floor = self
            .powers
            .iter()
            .copied()
            .fold(f32::MAX, f32::min)
            .max(FLOOR_MIN);
        let t = self.tuning;
        // Un golpe breve de tecla puede superar mucho el suelo. Si RNNoise
        // apenas reconoce voz y la puerta ya estaba cerrada, contrasta el
        // pico con el RMS del bloque original alineado (10 ms atrás). No
        // cortes consonantes dentro de una frase ni prolongues el golpe.
        if t.residual && self.hold == 0 && power > floor * t.open_ratio && speech < 0.3 {
            let (energy, peak) = self
                .dry
                .iter()
                .fold((0., 0f32), |(sum, max), &x| (sum + x * x, max.max(x.abs())));
            if peak * peak * RNN_FRAME as f32 > 64. * energy {
                return t.closed_gain;
            }
        }
        if power > floor * t.open_ratio {
            self.hold = t.hold;
        } else {
            self.hold = self.hold.saturating_sub(1);
        }
        if self.hold == 0 {
            return t.closed_gain;
        }
        if !t.residual {
            return 1.;
        }
        // Expansor 1:3 por debajo de 4 veces el umbral de apertura (6 dB
        // sobre él): la voz plena queda en 1 y el residuo que deja RNNoise
        // entre palabras baja hasta la ganancia de la puerta cerrada.
        let knee = floor * t.open_ratio * 4.;
        (power / knee).clamp(t.closed_gain, 1.)
    }
}

/// La etapa de supresión de [`crate::audio::Outgoing`]: sigue las
/// preferencias (o un valor fijo en las pruebas) y crea o suelta el estado.
pub struct Stage {
    denoiser: Option<Box<Denoiser>>,
    level: Level,
    threshold: f32,
    /// Generación de las preferencias aplicada; `None`: valor fijo.
    seen: Option<u64>,
}

impl Stage {
    /// Toma las preferencias actuales. No reserva nada todavía: el estado
    /// se crea con la primera trama.
    pub fn new() -> Self {
        let mut stage = Self {
            denoiser: None,
            level: Level::Off,
            threshold: db_to_linear(DEFAULT_THRESHOLD_DB),
            seen: Some(u64::MAX),
        };
        stage.refresh();
        stage
    }

    /// Un nivel fijo, sin mirar las preferencias (pruebas).
    #[cfg(test)]
    pub fn fixed(level: Level) -> Self {
        Self {
            denoiser: None,
            level,
            threshold: db_to_linear(DEFAULT_THRESHOLD_DB),
            seen: None,
        }
    }

    /// Aplica las preferencias si cambiaron. Devuelve el umbral de voz
    /// (RMS lineal) cuando cambió.
    pub fn refresh(&mut self) -> Option<f32> {
        let seen = self.seen?;
        let now = GENERATION.load(Ordering::Relaxed);
        if now == seen {
            return None;
        }
        self.seen = Some(now);
        let p = prefs();
        self.set_level(p.level);
        let threshold = db_to_linear(p.threshold_db);
        let changed = threshold != self.threshold;
        self.threshold = threshold;
        changed.then_some(threshold)
    }

    /// Desactivada, el estado se libera ya (no espera a colgar); entre
    /// niveles se conserva.
    fn set_level(&mut self, level: Level) {
        self.level = level;
        if level == Level::Off {
            self.denoiser = None;
        } else if let Some(d) = &mut self.denoiser {
            d.set_level(level);
        }
    }

    /// Descarta el retardo de 10 ms y el historial de RNNoise del micro anterior.
    pub fn reset(&mut self) {
        self.denoiser = None;
    }

    /// Umbral de voz (RMS lineal) para el VAD.
    pub fn threshold(&self) -> f32 {
        self.threshold
    }

    /// La trama que debe codificarse: limpia si la opción está encendida,
    /// la misma si no.
    pub fn apply<'a>(&'a mut self, pcm: &'a MonoFrame) -> &'a MonoFrame {
        if self.level == Level::Off {
            return pcm;
        }
        let level = self.level;
        self.denoiser
            .get_or_insert_with(|| Denoiser::new(level))
            .process(pcm)
    }

    /// Si el estado de RNNoise está reservado ahora mismo.
    #[cfg(test)]
    pub fn allocated(&self) -> bool {
        self.denoiser.is_some()
    }
}

/// dBFS → RMS lineal (±1).
pub fn db_to_linear(db: i32) -> f32 {
    10f32.powf(db as f32 / 20.)
}

// ---------------------------------------------------------- preferencias

/// Lo que el usuario eligió en los ajustes de audio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Prefs {
    /// Nivel de la supresión de ruido.
    pub level: Level,
    /// Umbral de voz en dBFS: por debajo no se transmite.
    pub threshold_db: i32,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            level: Level::Medium,
            threshold_db: DEFAULT_THRESHOLD_DB,
        }
    }
}

impl Prefs {
    /// Lee el `.ini`; lo que falte o no se entienda queda por defecto.
    pub fn parse(text: &str) -> Self {
        let mut p = Self::default();
        // `nivel` manda; `supresion` es el interruptor de antes (migración).
        let mut level = None;
        let mut old = None;
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim();
            match key.trim() {
                "nivel" => {
                    if let Ok(i @ 0..=3) = value.parse::<i32>() {
                        level = Some(Level::from_index(i));
                    }
                }
                "supresion" => match value {
                    "1" => old = Some(Level::Medium),
                    "0" => old = Some(Level::Off),
                    _ => {}
                },
                "umbral" => {
                    if let Ok(db) = value.parse::<i32>() {
                        p.threshold_db = db.clamp(MIN_THRESHOLD_DB, MAX_THRESHOLD_DB);
                    }
                }
                _ => {}
            }
        }
        if let Some(l) = level.or(old) {
            p.level = l;
        }
        p
    }

    pub fn to_text(self) -> String {
        format!(
            "nivel={}\numbral={}\n",
            self.level.index(),
            self.threshold_db
        )
    }
}

static LOAD: Once = Once::new();
static LEVEL: AtomicI32 = AtomicI32::new(2);
static THRESHOLD_DB: AtomicI32 = AtomicI32::new(DEFAULT_THRESHOLD_DB);
/// Sube con cada cambio: la tarea de voz solo relee entonces.
static GENERATION: AtomicU64 = AtomicU64::new(0);

fn path() -> Option<PathBuf> {
    // Las pruebas nunca leen ni escriben las preferencias reales.
    if cfg!(test) || crate::prefs::is_volatile() {
        return None;
    }
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(base).join("DiscordLigero").join("ruido.ini"))
}

fn load() {
    LOAD.call_once(|| {
        let p = path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|s| Prefs::parse(&s))
            .unwrap_or_default();
        LEVEL.store(p.level.index(), Ordering::Relaxed);
        THRESHOLD_DB.store(p.threshold_db, Ordering::Relaxed);
    });
}

/// Las preferencias actuales (leídas del archivo la primera vez).
pub fn prefs() -> Prefs {
    load();
    Prefs {
        level: Level::from_index(LEVEL.load(Ordering::Relaxed)),
        threshold_db: THRESHOLD_DB.load(Ordering::Relaxed),
    }
}

/// Cambia y guarda las preferencias; una llamada en curso las aplica en la
/// trama siguiente. Un fallo al guardar solo se anota.
pub fn set(p: Prefs) {
    load();
    let p = Prefs {
        threshold_db: p.threshold_db.clamp(MIN_THRESHOLD_DB, MAX_THRESHOLD_DB),
        ..p
    };
    if prefs() == p {
        return;
    }
    LEVEL.store(p.level.index(), Ordering::Relaxed);
    THRESHOLD_DB.store(p.threshold_db, Ordering::Relaxed);
    GENERATION.fetch_add(1, Ordering::Relaxed);
    let Some(path) = path() else {
        return;
    };
    let saved = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|_| std::fs::write(&path, p.to_text()));
    if let Err(e) = saved {
        eprintln!("ruido: no se pudieron guardar las preferencias: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dl_voice::FRAME_SAMPLES;

    const RATE: f32 = 48_000.;
    /// Retardo que añade la supresión, en muestras a 48 kHz (10 ms).
    const DELAY: usize = RNN_FRAME;

    /// Generador pseudoaleatorio fijo (xorshift) en ±1.
    struct Noise(u32);
    impl Noise {
        fn next(&mut self) -> f32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 17;
            self.0 ^= self.0 << 5;
            (self.0 as f32 / u32::MAX as f32) * 2. - 1.
        }
    }

    /// Ruido blanco a -30 dBFS.
    fn white(len: usize) -> Vec<f32> {
        let mut n = Noise(0x1234_5678);
        (0..len).map(|_| 0.055 * n.next()).collect()
    }

    /// «Ventilador»: ruido grave (paso bajo de un polo) más el zumbido del
    /// motor a 120 Hz y su armónico.
    fn fan(len: usize) -> Vec<f32> {
        let mut n = Noise(0x9E37_79B9);
        let mut low = 0.;
        (0..len)
            .map(|i| {
                low += 0.05 * (n.next() - low);
                let t = i as f32 / RATE;
                let hum = 0.01 * (std::f32::consts::TAU * 120. * t).sin()
                    + 0.005 * (std::f32::consts::TAU * 240. * t).sin();
                0.25 * low + hum
            })
            .collect()
    }

    /// «Voz»: tono glotal de 140 Hz con vibrato (una suma de armónicos que
    /// caen 6 dB por octava, como una vocal) modulado en sílabas de 4 Hz.
    fn voice(len: usize) -> Vec<f32> {
        let mut phase = 0f32;
        (0..len)
            .map(|i| {
                let t = i as f32 / RATE;
                let pitch = 140. + 12. * (std::f32::consts::TAU * 5. * t).sin();
                phase += std::f32::consts::TAU * pitch / RATE;
                let wave: f32 = (1..=20).map(|h| (phase * h as f32).sin() / h as f32).sum();
                let syllable = 0.5 - 0.5 * (std::f32::consts::TAU * 4. * t).cos();
                0.12 * wave * syllable
            })
            .collect()
    }

    /// Pasa una señal por el filtro (nivel medio) en tramas de 20 ms.
    fn run(input: &[f32]) -> Vec<f32> {
        run_at(Level::Medium, input)
    }

    fn run_at(level: Level, input: &[f32]) -> Vec<f32> {
        let mut d = Denoiser::new(level);
        let mut out = Vec::with_capacity(input.len());
        for frame in input.as_chunks::<FRAME_SAMPLES>().0 {
            out.extend_from_slice(d.process(frame));
        }
        out
    }

    fn energy(x: &[f32]) -> f64 {
        x.iter().map(|&v| f64::from(v) * f64::from(v)).sum()
    }

    /// Atenuación en dB tras dejar 1 s para que la red se adapte.
    fn attenuation(input: &[f32]) -> f64 {
        attenuation_at(Level::Medium, input)
    }

    fn attenuation_at(level: Level, input: &[f32]) -> f64 {
        let out = run_at(level, input);
        let settle = 48_000;
        10. * (energy(&input[settle..]) / energy(&out[settle..])).log10()
    }

    #[test]
    fn isolated_click_does_not_open_high_gate_or_clip_speech() {
        let mut d = Denoiser::new(Level::High);
        d.warm = 0;
        d.powers.fill(FLOOR_MIN);
        d.dry[20] = 0.8;
        d.rnn_out[20] = SCALE * 0.2;
        let closed = d.tuning.closed_gain;
        assert_eq!(d.gate(0.05), closed);
        assert_eq!(d.hold, 0);
        assert_eq!(d.gate(0.8), 1.);
        assert_eq!(d.gate(0.05), 1.);
        d.hold = 0;
        d.dry.fill(0.1);
        assert_eq!(d.gate(0.05), 1.);
        d.hold = 0;
        d.dry.fill(0.);
        d.dry[20] = 0.8;
        d.set_level(Level::Medium);
        assert_eq!(d.gate(0.05), 1.);
    }

    #[test]
    fn white_noise_is_attenuated_15_db() {
        let db = attenuation(&white(48_000 * 4));
        eprintln!("ruido blanco: -{db:.1} dB");
        assert!(db >= 15., "solo -{db:.1} dB");
    }

    #[test]
    fn fan_noise_is_attenuated_15_db() {
        let db = attenuation(&fan(48_000 * 4));
        eprintln!("ventilador: -{db:.1} dB");
        assert!(db >= 15., "solo -{db:.1} dB");
    }

    /// La voz pasa (pierde menos de 6 dB) con y sin ruido de fondo, y el
    /// retardo añadido es de 10 ms como mucho.
    #[test]
    fn voice_passes_with_at_most_10_ms_delay() {
        let len = 48_000 * 4;
        let clean = voice(len);
        let out = run(&clean);
        let settle = 48_000;
        let kept = 10. * (energy(&out[settle..]) / energy(&clean[settle..])).log10();
        eprintln!("voz sola: {kept:.1} dB");
        assert!(kept > -6., "la voz perdió {kept:.1} dB");

        // Retardo: el desfase que mejor alinea salida y entrada.
        let window = &clean[settle..settle + 48_000];
        let delay = (0..=2 * DELAY)
            .max_by(|&a, &b| {
                let corr = |d: usize| -> f64 {
                    window
                        .iter()
                        .zip(&out[settle + d..])
                        .map(|(&x, &y)| f64::from(x) * f64::from(y))
                        .sum()
                };
                corr(a).total_cmp(&corr(b))
            })
            .unwrap();
        eprintln!("retardo {delay} muestras");
        assert!(delay <= 480, "retardo {delay} muestras (> 10 ms)");

        // Voz con ventilador: la voz sigue, el ruido baja.
        let noise = fan(len);
        let mixed: Vec<f32> = clean.iter().zip(&noise).map(|(v, n)| v + n).collect();
        let out = run(&mixed);
        let kept = 10. * (energy(&out[settle..]) / energy(&clean[settle..])).log10();
        eprintln!("voz con ventilador: {kept:.1} dB");
        assert!(kept > -6., "la voz con ruido perdió {kept:.1} dB");
    }

    /// Parte de `out` que es la voz `clean` (proyección con el retardo
    /// de la supresión), en dB.
    fn voice_gain(clean: &[f32], out: &[f32]) -> f64 {
        let settle = 48_000;
        let dot: f64 = clean[settle..clean.len() - DELAY]
            .iter()
            .zip(&out[settle + DELAY..])
            .map(|(&x, &y)| f64::from(x) * f64::from(y))
            .sum();
        10. * (dot / energy(&clean[settle..clean.len() - DELAY])).log10()
    }

    /// Voz con siseo de fondo (-40 dBFS): la puerta se abre con la voz,
    /// que pasa entera, y el siseo baja entre sílabas.
    #[test]
    fn voice_opens_the_gate_over_hiss() {
        let len = 48_000 * 4;
        let clean = voice(len);
        let hiss: Vec<f32> = white(len).iter().map(|n| n * 0.18).collect();
        let mixed: Vec<f32> = clean.iter().zip(&hiss).map(|(v, n)| v + n).collect();
        let kept = voice_gain(&clean, &run(&mixed));
        eprintln!("voz con siseo: {kept:.1} dB");
        assert!(kept > -3., "la voz perdió {kept:.1} dB");
    }

    /// Coste de CPU: 20 ms de audio deben limpiarse en mucho menos de 20 ms.
    #[test]
    fn cpu_per_frame_is_small() {
        let input = fan(48_000 * 2);
        let start = std::time::Instant::now();
        let _ = run(&input);
        let per_frame = start.elapsed() / 100;
        eprintln!("CPU por trama de 20 ms: {per_frame:?}");
        // Holgado para compilaciones de depuración.
        assert!(per_frame < std::time::Duration::from_millis(15));
    }

    /// Apagada, la trama sale tal cual y no se reserva nada; al apagarla
    /// con el estado creado, se suelta.
    #[test]
    fn off_leaves_the_signal_untouched() {
        let input: MonoFrame = std::array::from_fn(|i| ((i as f32) * 0.01).sin() * 0.3);
        let mut stage = Stage::fixed(Level::Off);
        let out = *stage.apply(&input);
        assert_eq!(out, input);
        assert!(!stage.allocated());

        let mut stage = Stage::fixed(Level::Low);
        stage.apply(&input);
        assert!(stage.allocated());
        // Entre niveles se conserva el estado.
        stage.set_level(Level::High);
        assert!(stage.allocated());
        stage.set_level(Level::Off);
        assert!(!stage.allocated());
        assert_eq!(*stage.apply(&input), input);
    }

    /// Atenuación mediana por trama de 20 ms (dB), tras 1 s: lo que se
    /// oye la mayor parte del tiempo, sin que la domine un fallo suelto de
    /// RNNoise (un trozo de ruido que toma por voz pasa en todos los niveles).
    fn median_attenuation_at(level: Level, input: &[f32]) -> f64 {
        let out = run_at(level, input);
        let settle = 48_000;
        let mut db: Vec<f64> = input[settle..]
            .chunks(FRAME_SAMPLES)
            .zip(out[settle..].chunks(FRAME_SAMPLES))
            .map(|(i, o)| 10. * (energy(i) / energy(o).max(1e-20)).log10())
            .collect();
        db.sort_by(f64::total_cmp);
        db[db.len() / 2]
    }

    /// Más nivel, más atenuación del ruido de prueba (blanco y ventilador),
    /// y la voz sintética pasa en todos: sola y con siseo de fondo.
    #[test]
    fn levels_attenuate_more_without_cutting_voice() {
        let len = 48_000 * 4;
        for (name, noise) in [("blanco", white(len)), ("ventilador", fan(len))] {
            let total: Vec<f64> = [Level::Low, Level::Medium, Level::High]
                .iter()
                .map(|&l| attenuation_at(l, &noise))
                .collect();
            let median: Vec<f64> = [Level::Low, Level::Medium, Level::High]
                .iter()
                .map(|&l| median_attenuation_at(l, &noise))
                .collect();
            eprintln!(
                "{name}: total baja -{:.1}, media -{:.1}, alta -{:.1} dB; mediana -{:.1}, -{:.1}, -{:.1} dB",
                total[0], total[1], total[2], median[0], median[1], median[2]
            );
            assert!(total[0] >= 6., "{name}: baja solo -{:.1} dB", total[0]);
            // En energía total, cada nivel quita al menos tanto como el anterior…
            assert!(total[1] >= total[0] + 3., "{name}: media no supera a baja");
            assert!(total[2] >= total[1], "{name}: alta quita menos que media");
            // …y en la trama típica, 3 dB más como mínimo.
            assert!(
                median[1] >= median[0] + 3.,
                "{name}: media no supera a baja"
            );
            assert!(
                median[2] >= median[1] + 3.,
                "{name}: alta no supera a media"
            );
        }
        let clean = voice(len);
        let hiss: Vec<f32> = white(len).iter().map(|n| n * 0.18).collect();
        let mixed: Vec<f32> = clean.iter().zip(&hiss).map(|(v, n)| v + n).collect();
        for level in [Level::Low, Level::Medium, Level::High] {
            let alone = voice_gain(&clean, &run_at(level, &clean));
            let over = voice_gain(&clean, &run_at(level, &mixed));
            eprintln!("{level:?}: voz sola {alone:.1} dB, con siseo {over:.1} dB");
            assert!(alone > -3., "{level:?}: la voz sola perdió {alone:.1} dB");
            assert!(
                over > -3.,
                "{level:?}: la voz con siseo perdió {over:.1} dB"
            );
        }
    }

    #[test]
    fn level_index_round_trip() {
        for l in [Level::Off, Level::Low, Level::Medium, Level::High] {
            assert_eq!(Level::from_index(l.index()), l);
        }
        assert_eq!(Level::from_index(99), Level::Medium);
    }

    #[test]
    fn prefs_round_trip_and_defaults() {
        assert_eq!(Prefs::parse(""), Prefs::default());
        assert_eq!(Prefs::default().level, Level::Medium);
        for level in [Level::Off, Level::Low, Level::Medium, Level::High] {
            let p = Prefs {
                level,
                threshold_db: -50,
            };
            assert_eq!(Prefs::parse(&p.to_text()), p);
        }
        let p = Prefs::parse("basura\nsupresion = quizá\nnivel=7\numbral=-500\r\n");
        assert_eq!(p.level, Level::Medium);
        assert_eq!(p.threshold_db, MIN_THRESHOLD_DB);
    }

    /// El `ruido.ini` del interruptor antiguo se migra: encendido es media
    /// y apagado, desactivada; `nivel` manda si están los dos.
    #[test]
    fn old_switch_is_migrated() {
        assert_eq!(
            Prefs::parse("supresion=1\numbral=-40\n").level,
            Level::Medium
        );
        let p = Prefs::parse("supresion=0\numbral=-40\n");
        assert_eq!(p.level, Level::Off);
        assert_eq!(p.threshold_db, -40);
        assert_eq!(Prefs::parse("nivel=3\nsupresion=0\n").level, Level::High);
        assert_eq!(Prefs::parse("supresion=0\nnivel=1\n").level, Level::Low);
    }

    #[test]
    fn default_threshold_matches_the_old_vad() {
        assert!((db_to_linear(DEFAULT_THRESHOLD_DB) - 0.02).abs() < 0.0005);
    }
}
