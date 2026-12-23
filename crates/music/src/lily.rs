//! Lo que hace Lily en cada momento: qué clip y qué fotograma tocan, según
//! suene o no la música, el ritmo real, el ratón, la hora y el género.

use std::collections::VecDeque;

/// Los clips de cada atlas y sus fotogramas.
pub const CLIPS: [(&str, u16); 16] = [
    ("quieta", 36),
    ("dormida", 36),
    ("sentada", 24),
    ("baila-suave", 24),
    ("baila", 24),
    ("baila-fuerte", 24),
    ("se-pone-auriculares", 30),
    ("canta", 24),
    ("saluda-manana", 24),
    ("saluda-tarde", 24),
    ("saluda-noche", 24),
    ("asoma", 24),
    ("clic-giro", 24),
    ("clic-risa", 18),
    ("clic-sorpresa", 18),
    ("mirada", 9),
];
const FPS: u64 = 12;
/// Sin música, a los cinco minutos se duerme.
pub const SLEEPY_MS: u64 = 5 * 60 * 1000;
const DANCES: [&str; 3] = ["baila-suave", "baila", "baila-fuerte"];
/// Un baile dura cuatro golpes, de seis fotogramas cada uno.
const LOOP: f64 = 4.;
const STEPS: f64 = 6.;
/// Por encima de esto se baila un paso cada dos golpes.
const FAST: f32 = 150.;

fn frames(clip: &str) -> u16 {
    CLIPS
        .iter()
        .find(|(name, _)| *name == clip)
        .map_or(1, |(_, count)| *count)
}

/// Lo que ve Lily a su alrededor.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Scene {
    pub playing: bool,
    /// Hay una canción cargada, aunque esté en pausa.
    pub track: bool,
    /// Se está cantando: el karaoke está abierto.
    pub karaoke: bool,
    /// Modo quieta o movimiento reducido: una sola imagen.
    pub still: bool,
    /// Hacia dónde está el ratón desde su cara, de -1 a 1 en cada eje;
    /// `None` si hace rato que no se mueve.
    pub gaze: Option<(f32, f32)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pose {
    pub clip: &'static str,
    pub frame: u16,
}

/// El pulso de la canción, seguido entre aviso y aviso del motor.
#[derive(Clone, Copy, Debug)]
struct Pulse {
    /// Golpes contados hasta `at_ms`.
    beats: f64,
    at_ms: u64,
    bpm: f32,
    /// Lo último que se bailó: el paso nunca retrocede.
    shown: f64,
}

impl Pulse {
    fn new(now: u64) -> Self {
        Self {
            beats: 0.,
            at_ms: now,
            bpm: 0.,
            shown: 0.,
        }
    }

    /// Mientras el motor no sabe el ritmo, uno tranquilo.
    fn rate(&self) -> f32 {
        if self.bpm > 0. { self.bpm } else { 100. }
    }

    fn at(&self, now: u64) -> f64 {
        self.beats + now.saturating_sub(self.at_ms) as f64 * f64::from(self.rate()) / 60_000.
    }

    fn hear(&mut self, now: u64, bpm: f32, phase: f32) {
        let here = self.at(now);
        let phase = f64::from(phase.clamp(0., 0.999));
        // El golpe entero más cercano a lo que ya se llevaba contado.
        self.beats = (here - phase).round().max(0.) + phase;
        self.at_ms = now;
        self.bpm = if bpm.is_finite() {
            bpm.clamp(0., 300.)
        } else {
            0.
        };
    }

    /// Paso de baile, en golpes de baile.
    fn step(&mut self, now: u64) -> f64 {
        let half = if self.rate() > FAST { 0.5 } else { 1. };
        let at = self.at(now) * half;
        // Una corrección pequeña hacia atrás espera; un salto grande se sigue.
        if at > self.shown || self.shown - at > 1. {
            self.shown = at;
        }
        self.shown
    }
}

/// Lily, sin dibujo.
#[derive(Debug)]
pub struct Actor {
    clip: &'static str,
    since: u64,
    gestures: VecDeque<&'static str>,
    pulse: Pulse,
    energy: f32,
    dance: usize,
    /// Vuelta del baile en la que se eligió `dance`.
    turn: u64,
    playing: bool,
    quiet_since: u64,
    clicks: usize,
}

impl Actor {
    pub fn new(now: u64) -> Self {
        Self {
            clip: "quieta",
            since: now,
            gestures: VecDeque::new(),
            pulse: Pulse::new(now),
            energy: 0.4,
            dance: 1,
            turn: 0,
            playing: false,
            quiet_since: now,
            clicks: 0,
        }
    }

    /// Un gesto suelto: empieza ya y luego vuelve a lo suyo.
    pub fn act(&mut self, now: u64, gesture: &'static str) {
        self.gestures.clear();
        self.gestures.push_back(gesture);
        self.clip = gesture;
        self.since = now;
        self.quiet_since = now;
    }

    /// Se asoma: la mitad del clip en la que sube desde abajo.
    pub fn peek(&mut self, now: u64) {
        self.act(now, "asoma");
        self.since = now.saturating_sub(1000);
    }

    /// Se le hace clic: tres reacciones, una detrás de otra. Dormida, se
    /// sobresalta.
    pub fn click(&mut self, now: u64) {
        let asleep = self.clip == "dormida";
        let which = if asleep { 2 } else { self.clicks % 3 };
        self.clicks = which + 1;
        self.act(now, ["clic-giro", "clic-risa", "clic-sorpresa"][which]);
    }

    /// El motor avisa del ritmo.
    pub fn beat(&mut self, now: u64, bpm: f32, phase: f32, energy: f32) {
        if phase.is_finite() && energy.is_finite() {
            self.pulse.hear(now, bpm, phase);
            self.energy += (energy.clamp(0., 1.) - self.energy) * 0.12;
        }
    }

    /// Canción nueva: se olvida el pulso de la anterior.
    pub fn new_song(&mut self, now: u64) {
        self.pulse = Pulse::new(now);
        self.turn = 0;
    }

    fn go(&mut self, now: u64, clip: &'static str) {
        if self.clip != clip {
            self.clip = clip;
            self.since = now;
        }
    }

    pub fn pose(&mut self, now: u64, scene: &Scene) -> Pose {
        if scene.playing != self.playing {
            self.playing = scene.playing;
            self.quiet_since = now;
            // Asomándose, termina de subir antes de nada.
            let peeking = self.gestures.front() == Some(&"asoma");
            self.gestures.truncate(usize::from(peeking));
            // Antes de bailar se pone los auriculares.
            if scene.playing && !scene.still {
                if peeking {
                    self.gestures.push_back("se-pone-auriculares");
                } else {
                    self.act(now, "se-pone-auriculares");
                }
            }
        }
        let asleep = !scene.playing && now.saturating_sub(self.quiet_since) >= SLEEPY_MS;
        if scene.still {
            self.gestures.clear();
            let clip = match (scene.playing, scene.track) {
                _ if asleep => "dormida",
                (false, true) => "sentada",
                _ => "quieta",
            };
            self.go(now, clip);
            return Pose { clip, frame: 0 };
        }
        while let Some(&gesture) = self.gestures.front() {
            self.go(now, gesture);
            let frame = now.saturating_sub(self.since) * FPS / 1000;
            if frame < u64::from(frames(gesture)) {
                return Pose {
                    clip: gesture,
                    frame: frame as u16,
                };
            }
            self.gestures.pop_front();
        }
        if scene.playing && !scene.karaoke {
            let step = self.pulse.step(now);
            let turn = (step / LOOP) as u64;
            // El baile solo cambia al empezar una vuelta: así no pega saltos.
            if turn != self.turn || !DANCES.contains(&self.clip) {
                self.turn = turn;
                self.dance = dance(self.energy, self.dance);
            }
            self.go(now, DANCES[self.dance]);
            let frame = ((step % LOOP) * STEPS) as u16;
            return Pose {
                clip: self.clip,
                frame: frame.min(23),
            };
        }
        let clip = match (scene.playing, scene.track, scene.gaze) {
            (true, ..) => "canta",
            _ if asleep => "dormida",
            (_, true, _) => "sentada",
            (_, _, Some(at)) => {
                self.go(now, "mirada");
                return Pose {
                    clip: "mirada",
                    frame: look(at),
                };
            }
            _ => "quieta",
        };
        self.go(now, clip);
        let frame = now.saturating_sub(self.since) * FPS / 1000 % u64::from(frames(clip));
        Pose {
            clip,
            frame: frame as u16,
        }
    }

    /// Cuánto falta para el fotograma siguiente; `None` si no va a cambiar.
    pub fn next_in(&self, scene: &Scene) -> Option<u64> {
        if scene.still || self.clip == "mirada" {
            return None;
        }
        if DANCES.contains(&self.clip) {
            let half = if self.pulse.rate() > FAST { 2. } else { 1. };
            let ms = 60_000. * half / f64::from(self.pulse.rate().max(40.)) / STEPS;
            return Some((ms as u64).clamp(66, 250));
        }
        Some(1000 / FPS)
    }
}

/// Suave, normal o fuerte. Entre un paso y otro hay margen, para que una
/// canción en el límite no la tenga cambiando sin parar.
fn dance(energy: f32, now: usize) -> usize {
    const UP: [f32; 2] = [0.36, 0.68];
    const DOWN: [f32; 2] = [0.28, 0.58];
    match now {
        0 if energy > UP[1] => 2,
        0 if energy > UP[0] => 1,
        1 if energy > UP[1] => 2,
        1 if energy < DOWN[0] => 0,
        2 if energy < DOWN[0] => 0,
        2 if energy < DOWN[1] => 1,
        other => other.min(2),
    }
}

/// Una de las nueve miradas, desde la perspectiva de quien mira la pantalla.
pub fn look((x, y): (f32, f32)) -> u16 {
    let third = |v: f32| match v {
        v if v < -0.33 => 0,
        v if v > 0.33 => 2,
        _ => 1,
    };
    third(y) * 3 + third(x)
}

/// El saludo de la hora.
pub fn greeting(hour: u32) -> &'static str {
    match hour {
        5..=11 => "saluda-manana",
        12..=19 => "saluda-tarde",
        _ => "saluda-noche",
    }
}

/// El traje que va con un género, si alguno le queda.
pub fn dressed_for(genre: &str) -> Option<&'static str> {
    let genre = genre.to_lowercase();
    let any = |words: &[&str]| words.iter().any(|w| genre.contains(w));
    // El orden importa: «lo-fi house» es antes lo-fi que electrónica.
    if any(&[
        "lofi",
        "lo-fi",
        "lo fi",
        "chill",
        "ambient",
        "downtempo",
        "study",
    ]) {
        Some("lofi")
    } else if any(&[
        "classic", "clásic", "clasic", "orchest", "orquest", "piano", "opera", "ópera", "baroque",
        "barroc", "symphon", "sinfón", "chamber",
    ]) && !any(&["rock"])
    {
        Some("clasica")
    } else if any(&[
        "electr",
        "house",
        "techno",
        "edm",
        "dance",
        "dubstep",
        "trance",
        "drum",
        "synth",
        "hyperpop",
        "rave",
        "jungle",
        "breakbeat",
        "disco",
    ]) {
        Some("electronica")
    } else if any(&["rock", "metal", "punk", "grunge", "hardcore"]) {
        Some("rock")
    } else {
        None
    }
}

/// El traje de la temporada; `day` del 1 al 31.
pub fn dressed_for_season(month: u32, day: u32) -> Option<&'static str> {
    match (month, day) {
        (12, _) | (1, ..=6) => Some("navidad"),
        (10, 15..) | (11, 1) => Some("halloween"),
        (6..=8, _) => Some("verano"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAY: Scene = Scene {
        playing: true,
        track: true,
        karaoke: false,
        still: false,
        gaze: None,
    };
    const PAUSE: Scene = Scene {
        playing: false,
        ..PLAY
    };
    const NOTHING: Scene = Scene {
        track: false,
        ..PAUSE
    };

    #[test]
    fn headphones_go_on_before_dancing() {
        let mut lily = Actor::new(0);
        assert_eq!(lily.pose(0, &NOTHING).clip, "quieta");
        assert_eq!(lily.pose(100, &PLAY).clip, "se-pone-auriculares");
        assert_eq!(lily.pose(2500, &PLAY).clip, "se-pone-auriculares");
        assert_eq!(lily.pose(2700, &PLAY).clip, "baila");
    }

    #[test]
    fn she_dances_to_the_beat() {
        let mut lily = Actor::new(0);
        lily.pose(0, &PLAY);
        lily.pose(3000, &PLAY);
        // A 120, un golpe cada medio segundo: seis fotogramas por golpe.
        for t in (3000..23_000).step_by(100) {
            lily.beat(t, 120., (t % 500) as f32 / 500., 0.5);
        }
        let on_beat = lily.pose(23_000, &PLAY).frame;
        assert_eq!(on_beat % 6, 0);
        assert_eq!(lily.pose(23_250, &PLAY).frame, on_beat + 3);
        assert_eq!(lily.pose(23_500, &PLAY).frame % 24, (on_beat + 6) % 24);
        assert_eq!(lily.next_in(&PLAY), Some(83));
    }

    #[test]
    fn steps_never_go_back_on_small_corrections() {
        let mut pulse = Pulse::new(0);
        pulse.hear(0, 120., 0.);
        let a = pulse.step(480);
        pulse.hear(490, 120., 0.9);
        assert!(pulse.step(500) >= a);
        // Un ritmo que no es un número no rompe la cuenta.
        pulse.hear(600, f32::NAN, 0.2);
        assert!(pulse.step(900).is_finite());
    }

    #[test]
    fn fast_songs_are_danced_at_half_time() {
        let mut pulse = Pulse::new(0);
        pulse.hear(0, 180., 0.);
        assert!((pulse.step(2000) - 3.).abs() < 0.01);
    }

    #[test]
    fn energy_picks_the_dance_with_margin() {
        assert_eq!(dance(0.7, 1), 2);
        assert_eq!(dance(0.62, 2), 2);
        assert_eq!(dance(0.62, 1), 1);
        assert_eq!(dance(0.5, 2), 1);
        assert_eq!(dance(0.1, 2), 0);
        assert_eq!(dance(0.32, 0), 0);
        assert_eq!(dance(0.32, 1), 1);
        assert_eq!(dance(0.9, 0), 2);
    }

    #[test]
    fn dance_changes_only_at_the_start_of_a_turn() {
        let mut lily = Actor::new(0);
        lily.pose(0, &PLAY);
        assert_eq!(lily.pose(2600, &PLAY).clip, "baila");
        let mut at = Vec::new();
        for t in (2600..20_000).step_by(50) {
            lily.beat(t, 120., (t % 500) as f32 / 500., 1.);
            let pose = lily.pose(t, &PLAY);
            if pose.clip == "baila-fuerte" {
                at.push(pose.frame);
            }
        }
        assert!(at[0] <= 1, "{at:?}");
    }

    #[test]
    fn pause_sits_and_later_sleeps() {
        let mut lily = Actor::new(0);
        lily.pose(0, &PLAY);
        assert_eq!(lily.pose(5000, &PAUSE).clip, "sentada");
        assert_eq!(lily.pose(5000 + SLEEPY_MS - 1, &PAUSE).clip, "sentada");
        assert_eq!(lily.pose(5000 + SLEEPY_MS, &PAUSE).clip, "dormida");
        // Un clic la despierta del susto y se queda despierta.
        lily.click(5000 + SLEEPY_MS + 10);
        assert_eq!(
            lily.pose(5000 + SLEEPY_MS + 20, &PAUSE).clip,
            "clic-sorpresa"
        );
        assert_eq!(lily.pose(5000 + SLEEPY_MS + 9000, &PAUSE).clip, "sentada");
        assert_eq!(lily.pose(900_000, &PLAY).clip, "se-pone-auriculares");
    }

    #[test]
    fn peeking_ends_before_the_headphones() {
        let mut lily = Actor::new(0);
        lily.pose(9_000, &PAUSE);
        lily.peek(10_000);
        // Empieza abajo del todo y sube; la música arranca a la mitad.
        assert_eq!(lily.pose(10_000, &PAUSE).frame, 12);
        let half = lily.pose(10_500, &PLAY);
        assert_eq!((half.clip, half.frame), ("asoma", 18));
        assert_eq!(lily.pose(11_050, &PLAY).clip, "se-pone-auriculares");
        assert_eq!(lily.pose(14_000, &PLAY).clip, "baila");
    }

    #[test]
    fn three_different_reactions() {
        let mut lily = Actor::new(0);
        let mut seen = Vec::new();
        for i in 0..4 {
            lily.click(i * 100);
            seen.push(lily.pose(i * 100, &NOTHING).clip);
        }
        assert_eq!(
            seen,
            ["clic-giro", "clic-risa", "clic-sorpresa", "clic-giro"]
        );
    }

    #[test]
    fn karaoke_and_gaze() {
        let mut lily = Actor::new(0);
        let karaoke = Scene {
            karaoke: true,
            ..PLAY
        };
        lily.pose(0, &karaoke);
        assert_eq!(lily.pose(3000, &karaoke).clip, "canta");
        let looking = Scene {
            gaze: Some((-0.9, 0.)),
            ..NOTHING
        };
        let mut lily = Actor::new(0);
        assert_eq!(
            lily.pose(10, &looking),
            Pose {
                clip: "mirada",
                frame: 3
            }
        );
        assert_eq!(lily.next_in(&looking), None);
        assert_eq!([(0., 0.), (1., 1.), (0., -1.)].map(look), [4, 8, 1]);
    }

    #[test]
    fn still_mode_never_moves() {
        let still = Scene {
            still: true,
            ..PLAY
        };
        let mut lily = Actor::new(0);
        assert_eq!(
            lily.pose(777, &still),
            Pose {
                clip: "quieta",
                frame: 0
            }
        );
        assert_eq!(lily.next_in(&still), None);
    }

    #[test]
    fn frames_stay_inside_their_clip() {
        let mut lily = Actor::new(0);
        for t in (0..700_000).step_by(37) {
            let scene = match t / 50_000 % 4 {
                0 => PLAY,
                1 => PAUSE,
                2 => NOTHING,
                _ => Scene {
                    karaoke: true,
                    ..PLAY
                },
            };
            let pose = lily.pose(t, &scene);
            assert!(pose.frame < frames(pose.clip), "{pose:?}");
        }
    }

    #[test]
    fn clothes() {
        assert_eq!(dressed_for("Lo-Fi House"), Some("lofi"));
        assert_eq!(dressed_for("Classic Rock"), Some("rock"));
        assert_eq!(dressed_for("Música clásica"), Some("clasica"));
        assert_eq!(dressed_for("Drum & Bass"), Some("electronica"));
        assert_eq!(dressed_for("Reggaeton"), None);
        assert_eq!(dressed_for_season(12, 24), Some("navidad"));
        assert_eq!(dressed_for_season(1, 7), None);
        assert_eq!(dressed_for_season(10, 31), Some("halloween"));
        assert_eq!(dressed_for_season(7, 1), Some("verano"));
        assert_eq!(
            [6, 15, 23, 2].map(greeting),
            [
                "saluda-manana",
                "saluda-tarde",
                "saluda-noche",
                "saluda-noche"
            ]
        );
    }
}
