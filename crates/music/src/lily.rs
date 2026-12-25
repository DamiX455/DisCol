//! Lo que hace Lily en cada momento: qué clip y qué fotograma tocan, según
//! suene o no la música, el ritmo real, el ratón, la hora y el género.

use std::collections::VecDeque;

/// Los clips de cada atlas y sus fotogramas.
pub const CLIPS: [(&str, u16); 22] = [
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
    ("gotica-lenta", 36),
    ("gotica-industrial", 24),
    ("metal", 24),
    ("sombra", 36),
    ("llama", 24),
    ("guino", 18),
];
const FPS: u64 = 12;
/// Sin música, a los cinco minutos se duerme.
pub const SLEEPY_MS: u64 = 5 * 60 * 1000;
/// Cada estilo, de la canción más tranquila a la más movida.
type Dances = [&'static str; 3];
const NORMAL: Dances = ["baila-suave", "baila", "baila-fuerte"];
const GOTHIC: Dances = ["gotica-lenta", "sombra", "gotica-industrial"];
const INDUSTRIAL: Dances = ["baila-suave", "gotica-industrial", "baila-fuerte"];
const METAL: Dances = ["sombra", "baila-fuerte", "metal"];
/// Vueltas seguidas con el mismo estilo cuando lo elige la canción.
const SPELL: u64 = 6;
/// Fotogramas por golpe. Un baile dura los golpes que quepan en su clip.
const STEPS: f64 = 6.;
/// Sin nada puesto, cada tanto llama a quien mira.
const CALLS_MS: u64 = 45_000;
/// Por encima de esto se baila un paso cada dos golpes.
const FAST: f32 = 150.;

fn frames(clip: &str) -> u16 {
    CLIPS
        .iter()
        .find(|(name, _)| *name == clip)
        .map_or(1, |(_, count)| *count)
}

fn beats(dance: &str) -> f64 {
    f64::from(frames(dance)) / STEPS
}

/// Los estilos entre los que alterna: `style` es el de Ajustes (0, según la
/// canción).
fn styles(style: u8, genre: &str) -> [Dances; 2] {
    let genre = genre.to_lowercase();
    let any = |words: &[&str]| words.iter().any(|w| genre.contains(w));
    match style {
        1 => [NORMAL; 2],
        2 => [GOTHIC; 2],
        3 => [INDUSTRIAL; 2],
        4 => [METAL; 2],
        // El orden importa: «gothic rock» es antes gótico que rock.
        _ if any(&["goth", "gótic", "gotic", "darkwave", "dark wave", "doom"]) => [GOTHIC; 2],
        _ if any(&["rock", "metal", "punk", "grunge", "hardcore"]) => [METAL, GOTHIC],
        _ if any(&[
            "electr",
            "house",
            "techno",
            "edm",
            "industrial",
            "dubstep",
            "trance",
            "drum",
            "synth",
            "hyperpop",
            "rave",
            "jungle",
            "breakbeat",
        ]) =>
        {
            [INDUSTRIAL, NORMAL]
        }
        _ if any(&[
            "clas",
            "clás",
            "orchest",
            "orquest",
            "piano",
            "opera",
            "ópera",
            "ambient",
            "lofi",
            "lo-fi",
            "lo fi",
            "chill",
            "downtempo",
        ]) =>
        {
            [GOTHIC, NORMAL]
        }
        _ => [NORMAL, GOTHIC],
    }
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
    styles: [Dances; 2],
    /// Golpe en el que empezó esta vuelta del baile, y cuántas lleva.
    from: f64,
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
            styles: [NORMAL; 2],
            from: 0.,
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

    /// Se le hace clic: cuatro reacciones, una detrás de otra. Dormida, se
    /// sobresalta.
    pub fn click(&mut self, now: u64) {
        let asleep = self.clip == "dormida";
        let which = if asleep { 2 } else { self.clicks % 4 };
        self.clicks = which + 1;
        self.act(
            now,
            ["clic-giro", "clic-risa", "clic-sorpresa", "guino"][which],
        );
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
        self.from = 0.;
        self.turn = 0;
    }

    /// Cómo baila: lo elegido en Ajustes (0, según la canción) y el género.
    /// El cambio se ve al acabar la vuelta.
    pub fn style(&mut self, style: u8, genre: &str) {
        self.styles = styles(style, genre);
    }

    /// El baile que toca en esta vuelta.
    fn next_dance(&mut self) -> &'static str {
        self.dance = dance(self.energy, self.dance);
        self.styles[(self.turn / SPELL % 2) as usize][self.dance]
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
            if step < self.from {
                self.from = 0.;
            }
            // El baile solo cambia al empezar una vuelta: así no pega saltos.
            if !dances(self.clip) {
                let dance = self.next_dance();
                self.from = step - step % beats(dance);
                self.go(now, dance);
            }
            while step - self.from >= beats(self.clip) {
                // Tras un salto largo no se cuentan todas las vueltas.
                let gone = beats(self.clip) * ((step - self.from) / beats(self.clip)).floor();
                self.from += gone;
                self.turn += 1;
                let dance = self.next_dance();
                self.go(now, dance);
            }
            let frame = ((step - self.from) * STEPS) as u16;
            return Pose {
                clip: self.clip,
                frame: frame.min(frames(self.clip) - 1),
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
        if clip == "quieta" && now.saturating_sub(self.since) >= CALLS_MS {
            // Sin tocar `quiet_since`: a su hora se duerme igual.
            self.gestures.push_back("llama");
            self.go(now, "llama");
            return Pose {
                clip: "llama",
                frame: 0,
            };
        }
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
        if dances(self.clip) {
            let half = if self.pulse.rate() > FAST { 2. } else { 1. };
            let ms = 60_000. * half / f64::from(self.pulse.rate().max(40.)) / STEPS;
            return Some((ms as u64).clamp(66, 250));
        }
        Some(1000 / FPS)
    }
}

fn dances(clip: &str) -> bool {
    [NORMAL, GOTHIC, INDUSTRIAL, METAL]
        .iter()
        .any(|style| style.contains(&clip))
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
    fn the_song_picks_the_style() {
        assert_eq!(styles(0, "Gothic Rock")[0], GOTHIC);
        assert_eq!(styles(0, "Thrash Metal")[0], METAL);
        assert_eq!(styles(0, "Techno")[0], INDUSTRIAL);
        assert_eq!(styles(0, "Reggaeton"), [NORMAL, GOTHIC]);
        assert_eq!(styles(0, "Música clásica")[0], GOTHIC);
        // Lo elegido en Ajustes manda, y un número raro es «según la canción».
        assert_eq!(styles(4, "Piano"), [METAL; 2]);
        assert_eq!(styles(99, ""), [NORMAL, GOTHIC]);
    }

    /// Con bailes de cuatro y de seis golpes, cada uno empieza por el
    /// principio, acaba entero y no se salta fotogramas.
    #[test]
    fn long_and_short_dances_follow_each_other_without_jumps() {
        let mut lily = Actor::new(0);
        lily.style(0, "Pop");
        lily.pose(0, &PLAY);
        let mut last = lily.pose(3_000, &PLAY);
        let mut seen = Vec::new();
        for t in (3_000..90_000).step_by(20) {
            lily.beat(t, 120., (t % 500) as f32 / 500., 0.5);
            let pose = lily.pose(t, &PLAY);
            if !seen.contains(&pose.clip) {
                seen.push(pose.clip);
            }
            let next = (last.frame + 1) % frames(last.clip);
            assert!(
                pose == last || (pose.frame == next && (next == 0 || pose.clip == last.clip)),
                "{last:?} -> {pose:?}"
            );
            last = pose;
        }
        assert_eq!(seen, ["baila", "sombra"]);
    }

    #[test]
    fn alone_she_calls_and_still_falls_asleep() {
        let mut lily = Actor::new(0);
        let mut calls = 0;
        let mut before = "";
        for t in (0..SLEEPY_MS).step_by(80) {
            let clip = lily.pose(t, &NOTHING).clip;
            calls += u32::from(clip == "llama" && before != "llama");
            before = clip;
        }
        assert!((5..=6).contains(&calls), "{calls}");
        assert_eq!(lily.pose(SLEEPY_MS + 2_500, &NOTHING).clip, "dormida");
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
    fn four_different_reactions() {
        let mut lily = Actor::new(0);
        let mut seen = Vec::new();
        for i in 0..5 {
            lily.click(i * 100);
            seen.push(lily.pose(i * 100, &NOTHING).clip);
        }
        assert_eq!(
            seen,
            [
                "clic-giro",
                "clic-risa",
                "clic-sorpresa",
                "guino",
                "clic-giro"
            ]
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
    fn greetings() {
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
