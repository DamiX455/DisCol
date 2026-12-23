//! Preferencias de lo que se oye en una llamada: volumen general (salida),
//! volumen y silencio local de cada persona y los sonidos de la llamada.
//!
//! Viven en `%LOCALAPPDATA%\DiscordLigero\audio.ini` (líneas `clave=valor`,
//! sin secretos):
//!
//! ```text
//! salida=100
//! sonidos=1
//! volumen_sonidos=60
//! usuario=<id>,<volumen>,<silenciado 0|1>
//! eq=-4,-2,1,4,2
//! eq_usuario=<id>,-4,-2,1,4,2
//! ```
//!
//! Solo se guardan las personas con algo distinto de lo normal (100 %, sin
//! silenciar), y como mucho [`MAX_USERS`]: la lista nunca crece sin límite.
//! La tarea de voz lee los volúmenes solo cuando cambia [`generation`].

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use dl_voice::Bands;
use dl_voice::eq::{BANDS, MAX_DB};

/// Volumen máximo (general o de una persona), en %.
pub const MAX_VOLUME: u16 = 200;
/// Personas con volumen propio guardadas como mucho (las más antiguas se
/// olvidan y vuelven al 100 %).
pub const MAX_USERS: usize = 256;
/// Volumen de los sonidos por defecto, en % (0–100).
pub const DEFAULT_CUE_VOLUME: u8 = 60;

/// Personas con ecualizador propio guardadas como mucho.
pub const MAX_EQ_USERS: usize = 64;
/// Preajustes del ecualizador de voces: nombre y bandas (120 Hz, 300 Hz,
/// 1 kHz, 3 kHz y 8 kHz, en dB).
pub const EQ_PRESETS: [(&str, Bands); 4] = [
    ("Normal", [0; BANDS]),
    ("Voz clara", [-4, -2, 1, 4, 2]),
    ("Menos graves", [-9, -4, 0, 0, 0]),
    ("Más cuerpo", [4, 3, 0, -1, -1]),
];

/// Lo que una persona tiene distinto de lo normal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserAudio {
    pub user: u64,
    /// 0–200 %.
    pub volume: u16,
    /// Silenciada solo para nosotros.
    pub muted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prefs {
    pub echo: bool,
    pub agc: bool,
    /// Volumen general de la llamada, 0–200 %.
    pub output: u16,
    /// Sonidos al silenciar, ensordecer, entrar y salir.
    pub cues: bool,
    /// Volumen de esos sonidos, 0–100 %.
    pub cue_volume: u8,
    /// Oír los sonidos del soundboard, y a qué volumen (0–100 %).
    pub board: bool,
    pub board_volume: u8,
    pub users: Vec<UserAudio>,
    /// Ecualizador de todas las voces; plano, no se usa.
    pub eq: Bands,
    /// Personas con el suyo, que sustituye al general (puede ser plano).
    pub eq_users: Vec<(u64, Bands)>,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            echo: false,
            agc: false,
            output: 100,
            cues: true,
            cue_volume: DEFAULT_CUE_VOLUME,
            board: true,
            board_volume: DEFAULT_CUE_VOLUME,
            users: Vec::new(),
            eq: [0; BANDS],
            eq_users: Vec::new(),
        }
    }
}

/// «-4,-2,1,4,2» → bandas, dentro de ±[`MAX_DB`].
pub fn parse_bands(s: &str) -> Option<Bands> {
    let mut bands = [0; BANDS];
    let mut parts = s.split(',');
    for b in &mut bands {
        let db: i8 = parts.next()?.trim().parse().ok()?;
        *b = db.clamp(-MAX_DB, MAX_DB);
    }
    parts.next().is_none().then_some(bands)
}

pub fn bands_text(bands: Bands) -> String {
    bands.map(|b| b.to_string()).join(",")
}

impl Prefs {
    /// Lee el `.ini`; lo que falte o no se entienda queda por defecto.
    pub fn parse(text: &str) -> Self {
        let mut p = Self::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim();
            match key.trim() {
                "eco" => p.echo = value == "1",
                "ganancia_automatica" => p.agc = value == "1",
                "salida" => {
                    if let Ok(v) = value.parse::<u32>() {
                        p.output = clamp_volume(v);
                    }
                }
                "sonidos" => match value {
                    "1" => p.cues = true,
                    "0" => p.cues = false,
                    _ => {}
                },
                "volumen_sonidos" => {
                    if let Ok(v) = value.parse::<u32>() {
                        p.cue_volume = u8::try_from(v.min(100)).unwrap_or(100);
                    }
                }
                "tablero" => match value {
                    "1" => p.board = true,
                    "0" => p.board = false,
                    _ => {}
                },
                "volumen_tablero" => {
                    if let Ok(v) = value.parse::<u32>() {
                        p.board_volume = u8::try_from(v.min(100)).unwrap_or(100);
                    }
                }
                "usuario" => {
                    let mut parts = value.split(',').map(str::trim);
                    let user = parts.next().and_then(|s| s.parse::<u64>().ok());
                    let volume = parts.next().and_then(|s| s.parse::<u32>().ok());
                    let muted = parts.next() == Some("1");
                    if let (Some(user), Some(volume)) = (user, volume) {
                        p.put(UserAudio {
                            user,
                            volume: clamp_volume(volume),
                            muted,
                        });
                    }
                }
                "eq" => {
                    if let Some(b) = parse_bands(value) {
                        p.eq = b;
                    }
                }
                "eq_usuario" => {
                    if let Some((user, bands)) = value.split_once(',')
                        && let (Ok(user), Some(bands)) = (user.trim().parse(), parse_bands(bands))
                    {
                        p.put_eq(user, Some(bands));
                    }
                }
                _ => {}
            }
        }
        p
    }

    pub fn to_text(&self) -> String {
        let mut s = format!(
            "salida={}\nsonidos={}\nvolumen_sonidos={}\ntablero={}\nvolumen_tablero={}\n",
            self.output,
            u8::from(self.cues),
            self.cue_volume,
            u8::from(self.board),
            self.board_volume
        );
        s.push_str(&format!(
            "eco={}\nganancia_automatica={}\n",
            u8::from(self.echo),
            u8::from(self.agc)
        ));
        for u in &self.users {
            s.push_str(&format!(
                "usuario={},{},{}\n",
                u.user,
                u.volume,
                u8::from(u.muted)
            ));
        }
        if self.eq != [0; BANDS] {
            s.push_str(&format!("eq={}\n", bands_text(self.eq)));
        }
        for (user, bands) in &self.eq_users {
            s.push_str(&format!("eq_usuario={user},{}\n", bands_text(*bands)));
        }
        s
    }

    /// Lo de una persona (100 % y sin silenciar si no hay nada guardado).
    pub fn user(&self, user: u64) -> UserAudio {
        self.users
            .iter()
            .find(|u| u.user == user)
            .copied()
            .unwrap_or(UserAudio {
                user,
                volume: 100,
                muted: false,
            })
    }

    /// Las bandas con que suena una persona: las suyas o las generales.
    pub fn bands_of(&self, user: u64) -> Bands {
        self.own_bands(user).unwrap_or(self.eq)
    }

    pub fn own_bands(&self, user: u64) -> Option<Bands> {
        self.eq_users.iter().find(|e| e.0 == user).map(|e| e.1)
    }

    /// `None`: vuelve al general.
    fn put_eq(&mut self, user: u64, bands: Option<Bands>) {
        self.eq_users.retain(|e| e.0 != user);
        let Some(bands) = bands else { return };
        if self.eq_users.len() >= MAX_EQ_USERS {
            self.eq_users.remove(0);
        }
        self.eq_users.push((user, bands));
    }

    /// Guarda lo de una persona; lo normal se borra de la lista.
    fn put(&mut self, u: UserAudio) {
        self.users.retain(|x| x.user != u.user);
        if u.volume == 100 && !u.muted {
            return;
        }
        if self.users.len() >= MAX_USERS {
            self.users.remove(0);
        }
        self.users.push(u);
    }
}

fn clamp_volume(v: u32) -> u16 {
    u16::try_from(v.min(u32::from(MAX_VOLUME))).unwrap_or(MAX_VOLUME)
}

// ------------------------------------------------------------ estado global

static PREFS: Mutex<Option<Prefs>> = Mutex::new(None);
/// Sube con cada cambio de volumen: la tarea de voz solo relee entonces.
static GENERATION: AtomicU64 = AtomicU64::new(0);

fn path() -> Option<PathBuf> {
    // Las pruebas y el app mock nunca leen ni escriben las preferencias reales.
    if cfg!(test) || crate::prefs::is_volatile() {
        return None;
    }
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(base).join("DiscordLigero").join("audio.ini"))
}

fn lock() -> MutexGuard<'static, Option<Prefs>> {
    let mut g = PREFS.lock().unwrap_or_else(|p| p.into_inner());
    if g.is_none() {
        *g = Some(
            path()
                .and_then(|p| std::fs::read_to_string(p).ok())
                .map(|s| Prefs::parse(&s))
                .unwrap_or_else(|| Prefs {
                    // Las pruebas de la sesión de voz miden lo que llega a
                    // los altavoces: sin sonidos de llamada encima.
                    cues: !cfg!(test),
                    ..Prefs::default()
                }),
        );
    }
    g
}

/// Cambia las preferencias con `f` y, si algo cambió, las guarda.
fn update(f: impl FnOnce(&mut Prefs)) {
    let text = {
        let mut g = lock();
        let Some(p) = g.as_mut() else {
            return;
        };
        let before = p.clone();
        f(p);
        if *p == before {
            return;
        }
        GENERATION.fetch_add(1, Ordering::Relaxed);
        p.to_text()
    };
    let Some(path) = path() else {
        return;
    };
    let saved = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|_| std::fs::write(&path, text));
    if let Err(e) = saved {
        eprintln!("audio: no se pudieron guardar las preferencias: {e}");
    }
}

/// Las preferencias actuales (leídas del archivo la primera vez).
pub fn get() -> Prefs {
    lock().clone().unwrap_or_default()
}

/// Serialises the tests that change volumes: `generation` is global.
#[cfg(test)]
pub(crate) static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Generación de los volúmenes: cambia con cada ajuste.
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

pub fn processing() -> (bool, bool) {
    lock().as_ref().map_or((false, false), |p| (p.echo, p.agc))
}

pub fn set_processing(echo: bool, agc: bool) {
    update(|p| {
        p.echo = echo;
        p.agc = agc;
    });
}

/// Volumen general de la llamada, 0–200 %.
pub fn set_output(percent: u16) {
    update(|p| p.output = percent.min(MAX_VOLUME));
}

/// Enciende o apaga los sonidos y fija su volumen (0–100 %).
pub fn set_cues(on: bool, volume: u8) {
    update(|p| {
        p.cues = on;
        p.cue_volume = volume.min(100);
    });
}

/// Soundboard: oírlo o no, y su volumen (0–100 %).
pub fn set_board(on: bool, volume: u8) {
    update(|p| {
        p.board = on;
        p.board_volume = volume.min(100);
    });
}

/// Ganancia de los sonidos del soundboard; `None`: no se oyen.
pub fn board_gain() -> Option<f32> {
    let p = lock();
    let p = p.as_ref()?;
    p.board.then(|| f32::from(p.board_volume) / 100.)
}

/// Lo de una persona.
pub fn user(user: u64) -> UserAudio {
    lock().as_ref().map_or(
        UserAudio {
            user,
            volume: 100,
            muted: false,
        },
        |p| p.user(user),
    )
}

/// Volumen de una persona, 0–200 %.
pub fn set_user_volume(user: u64, percent: u16) {
    update(|p| {
        let mut u = p.user(user);
        u.volume = percent.min(MAX_VOLUME);
        p.put(u);
    });
}

/// Silencia (o no) a una persona solo para nosotros.
pub fn set_user_muted(user: u64, muted: bool) {
    update(|p| {
        let mut u = p.user(user);
        u.muted = muted;
        p.put(u);
    });
}

/// Ganancia de una persona en la mezcla (0 si está silenciada).
pub fn user_gain(user: u64) -> f32 {
    let u = self::user(user);
    if u.muted {
        0.
    } else {
        f32::from(u.volume) / 100.
    }
}

/// Ecualizador de todas las voces.
pub fn set_eq(bands: Bands) {
    update(|p| p.eq = bands.map(|b| b.clamp(-MAX_DB, MAX_DB)));
}

/// Ecualizador de una persona (`None`: el general).
pub fn set_user_eq(user: u64, bands: Option<Bands>) {
    update(|p| p.put_eq(user, bands));
}

/// Las bandas con que suena una persona.
pub fn user_bands(user: u64) -> Bands {
    lock().as_ref().map_or([0; BANDS], |p| p.bands_of(user))
}

/// Ganancia general de la salida (0–2).
pub fn output_gain() -> f32 {
    f32::from(get().output) / 100.
}

#[cfg(test)]
thread_local! {
    /// Sonidos encendidos solo en el hilo de una prueba.
    pub static TEST_CUES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Volumen de los sonidos (0–1), o `None` si están apagados.
pub fn cue_gain() -> Option<f32> {
    #[cfg(test)]
    if TEST_CUES.get() {
        return Some(1.);
    }
    let p = lock();
    let p = p.as_ref()?;
    p.cues.then(|| f32::from(p.cue_volume) / 100.)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_defaults() {
        assert_eq!(Prefs::parse(""), Prefs::default());
        let mut p = Prefs {
            echo: true,
            agc: true,
            output: 150,
            cues: false,
            cue_volume: 30,
            board: false,
            board_volume: 25,
            eq: [-4, 0, 12, -12, 3],
            ..Prefs::default()
        };
        p.put_eq(42, Some([1, 2, 3, 4, 5]));
        p.put_eq(43, Some([0; 5]));
        p.put(UserAudio {
            user: 42,
            volume: 80,
            muted: true,
        });
        p.put(UserAudio {
            user: 7,
            volume: 200,
            muted: false,
        });
        assert_eq!(Prefs::parse(&p.to_text()), p);
    }

    #[test]
    fn garbage_is_ignored_and_values_clamped() {
        let p = Prefs::parse(
            "salida=999\nsonidos=quizá\nvolumen_sonidos=500\nusuario=abc,50,1\nusuario=5,900,0\r\nbasura\n",
        );
        assert_eq!(p.output, MAX_VOLUME);
        assert!(p.cues);
        assert_eq!(p.cue_volume, 100);
        assert_eq!(
            p.users,
            vec![UserAudio {
                user: 5,
                volume: MAX_VOLUME,
                muted: false
            }]
        );
    }

    #[test]
    fn normal_users_are_not_kept_and_the_list_is_bounded() {
        let mut p = Prefs::default();
        p.put(UserAudio {
            user: 1,
            volume: 100,
            muted: false,
        });
        assert!(p.users.is_empty());
        for user in 0..(MAX_USERS as u64 + 10) {
            p.put(UserAudio {
                user,
                volume: 50,
                muted: false,
            });
        }
        assert_eq!(p.users.len(), MAX_USERS);
        // Las más antiguas se olvidan.
        assert_eq!(p.user(0).volume, 100);
        assert_eq!(p.user(MAX_USERS as u64 + 9).volume, 50);
    }

    #[test]
    fn own_bands_replace_the_general_ones() {
        let mut p = Prefs::parse("eq=-4,-2,1,4,2\neq_usuario=7,0,0,0,0,0\neq_usuario=8,99,1,1,1,1");
        assert_eq!(p.bands_of(1), EQ_PRESETS[1].1);
        assert_eq!(p.bands_of(7), [0; 5]);
        assert_eq!(p.bands_of(8), [MAX_DB, 1, 1, 1, 1]);
        p.put_eq(7, None);
        assert_eq!(p.bands_of(7), p.eq);
        for bad in ["", "1,2,3,4", "1,2,3,4,5,6", "a,0,0,0,0", "999,0,0,0,0"] {
            assert_eq!(parse_bands(bad), None, "{bad}");
        }
        for user in 0..200 {
            p.put_eq(user, Some([1; 5]));
        }
        assert_eq!(p.eq_users.len(), MAX_EQ_USERS);
    }

    #[test]
    fn mute_and_volume_reach_the_gain() {
        const USER: u64 = 0xA0D1_0001;
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let start = generation();
        set_user_volume(USER, 50);
        assert!(generation() > start);
        assert!((user_gain(USER) - 0.5).abs() < 1e-6);
        set_user_muted(USER, true);
        assert_eq!(user_gain(USER), 0.);
        assert_eq!(user(USER).volume, 50);
        set_user_muted(USER, false);
        set_user_volume(USER, 900);
        assert!((user_gain(USER) - 2.).abs() < 1e-6);
        set_user_volume(USER, 100);
        assert_eq!(user(USER).volume, 100);
        // Sin cambios, no sube la generación.
        let g = generation();
        set_user_volume(USER, 100);
        assert_eq!(generation(), g);
    }
}
