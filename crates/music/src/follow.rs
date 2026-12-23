//! Escuchar a la vez que otra persona: de lo que ella publica y de lo que
//! suena aquí sale una sola orden. Quien llama la cumple; aquí no hay reloj.

use std::sync::atomic::{AtomicU64, Ordering};

use lily_proto::Track;

use crate::friends::{Step, keep_up};

/// Tras una orden, el motor tarda en asentarse.
const SETTLE: u64 = 3_000;
/// Entre dos correcciones de la misma canción: cada salto se oye.
const AGAIN: u64 = 15_000;
/// Sin noticias suyas este rato, es que paró. Entre dos canciones también
/// hay un hueco, más corto.
const GONE: u64 = 5_000;
/// Parado todo este tiempo, se deja de seguir.
const QUIT: u64 = 10 * 60_000;
/// Lo que puede tardar en sonar la canción pedida.
const LOAD: u64 = 25_000;
/// Lo que se adelanta el primer salto por lo que tarda en oírse.
const LEAD: u64 = 400;
const MAX_LEAD: u64 = 4_000;

/// Lo que publica la otra persona.
#[derive(Clone, Debug)]
pub struct Heard {
    pub track: Track,
    /// Cuándo empezó su canción, en milisegundos Unix.
    pub start_ms: u64,
}

/// Lo que suena aquí.
#[derive(Clone, Copy, Debug, Default)]
pub struct Here<'a> {
    pub track: Option<&'a Track>,
    pub playing: bool,
    pub loading: bool,
    pub pos_ms: u64,
    pub dur_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Order {
    Wait,
    /// Poner esta canción. Luego hay que avisar con [`Follower::put`].
    Play(Track),
    Pause,
    Resume,
    Seek(u64),
    /// El usuario puso otra cosa: ya no quiere seguir.
    Leave,
    /// Lleva demasiado sin poner nada.
    Quit,
}

/// Cada canción pedida lleva un número que no se repite, ni siquiera al
/// dejar de seguir a alguien y volver.
static TURNS: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Default)]
pub struct Follower {
    turn: u64,
    /// La canción de la otra persona.
    theirs: Option<Track>,
    /// La que se puso aquí por ella; un disco de Internet Archive da otra.
    ours: Option<Track>,
    acted: u64,
    seeks: u32,
    lead: u64,
    gone: Option<u64>,
    paused: bool,
}

impl Follower {
    /// El número de la última canción pedida con [`Order::Play`].
    pub fn turn(&self) -> u64 {
        self.turn
    }

    /// La canción que se va a poner de verdad para el pedido `turn`. `false`:
    /// llega tarde, la otra persona ya cambió de canción.
    pub fn put(&mut self, turn: u64, track: Track, now: u64) -> bool {
        let current = self.turn == turn;
        if current {
            self.ours = Some(track);
            self.acted = now;
        }
        current
    }

    pub fn step(&mut self, now: u64, heard: Option<&Heard>, here: &Here) -> Order {
        let since = now.saturating_sub(self.acted);
        if let (Some(ours), Some(track)) = (&self.ours, here.track)
            && !ours.same(track)
            && !here.loading
            && since > LOAD
        {
            return Order::Leave;
        }
        let Some(heard) = heard else {
            let gone = now.saturating_sub(*self.gone.get_or_insert(now));
            if gone > QUIT {
                return Order::Quit;
            }
            if gone >= GONE && here.playing && !self.paused {
                self.paused = true;
                self.acted = now;
                return Order::Pause;
            }
            return Order::Wait;
        };
        self.gone = None;
        if !self.theirs.as_ref().is_some_and(|t| t.same(&heard.track)) {
            *self = Self {
                turn: TURNS.fetch_add(1, Ordering::Relaxed),
                theirs: Some(heard.track.clone()),
                acted: now,
                lead: LEAD,
                ..Self::default()
            };
            return Order::Play(heard.track.clone());
        }
        if std::mem::take(&mut self.paused) && !here.playing {
            self.acted = now;
            return Order::Resume;
        }
        // En pausa aquí: al seguir, se volverá a poner a la par.
        if here.loading || !here.playing || since < SETTLE {
            return Order::Wait;
        }
        let Step::Seek(to) = keep_up(heard.start_ms, now, here.dur_ms, here.pos_ms) else {
            return Order::Wait;
        };
        if self.seeks > 0 {
            if since < AGAIN {
                return Order::Wait;
            }
            // El salto anterior se quedó corto: este equipo tarda más.
            let short = to.saturating_sub(here.pos_ms);
            if short < MAX_LEAD {
                self.lead = (self.lead + short).min(MAX_LEAD);
            }
        }
        self.seeks += 1;
        self.acted = now;
        Order::Seek((to + self.lead).min(here.dur_ms.saturating_sub(1)))
    }
}

/// Por dónde entrar en una canción que otra persona ya empezó.
pub fn enter_at(start_ms: u64, now: u64, dur_ms: u64) -> u64 {
    let at = now.saturating_sub(start_ms);
    // Una emisora va en directo; y una canción acabada, desde el principio.
    if at < dur_ms { at } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lily_proto::Source;

    fn song(id: &str) -> Track {
        Track {
            source: Source::Audius,
            id: id.into(),
            title: id.into(),
            artist: String::new(),
            album: String::new(),
            dur_ms: 200_000,
            art: String::new(),
            genre: String::new(),
            link: String::new(),
        }
    }

    fn heard(id: &str, start_ms: u64) -> Heard {
        Heard {
            track: song(id),
            start_ms,
        }
    }

    fn here(track: &Track, pos_ms: u64) -> Here<'_> {
        Here {
            track: Some(track),
            playing: true,
            loading: false,
            pos_ms,
            dur_ms: 200_000,
        }
    }

    #[test]
    fn it_enters_and_stays_in_step() {
        let (mut f, a) = (Follower::default(), song("a"));
        let theirs = heard("a", 1_000);
        let nothing = Here::default();
        assert_eq!(
            f.step(31_000, Some(&theirs), &nothing),
            Order::Play(song("a"))
        );
        f.put(f.turn(), a.clone(), 32_000);
        // Recién puesta no se toca, aunque vaya algo atrás.
        assert_eq!(
            f.step(33_000, Some(&theirs), &here(&a, 28_000)),
            Order::Wait
        );
        // Dentro del margen, tampoco.
        assert_eq!(
            f.step(36_000, Some(&theirs), &here(&a, 34_000)),
            Order::Wait
        );
        assert_eq!(
            f.step(38_000, Some(&theirs), &here(&a, 34_000)),
            Order::Seek(37_400)
        );
        // La segunda corrección espera y aprende lo que tarda este equipo.
        assert_eq!(
            f.step(42_000, Some(&theirs), &here(&a, 39_000)),
            Order::Wait
        );
        assert_eq!(
            f.step(54_000, Some(&theirs), &here(&a, 51_000)),
            Order::Seek(55_400)
        );
    }

    #[test]
    fn it_stops_and_comes_back_with_them() {
        let (mut f, a) = (Follower::default(), song("a"));
        let theirs = heard("a", 0);
        f.step(10_000, Some(&theirs), &Here::default());
        f.put(f.turn(), a.clone(), 10_500);
        assert_eq!(f.step(20_000, None, &here(&a, 20_000)), Order::Wait);
        assert_eq!(f.step(24_000, None, &here(&a, 24_000)), Order::Wait);
        assert_eq!(f.step(25_000, None, &here(&a, 25_000)), Order::Pause);
        let still = Here {
            playing: false,
            ..here(&a, 25_000)
        };
        assert_eq!(f.step(27_000, None, &still), Order::Wait);
        assert_eq!(
            f.step(60_000, Some(&heard("a", 35_000)), &still),
            Order::Resume
        );
        // Otra vez sin nadie: a los diez minutos se deja.
        assert_eq!(f.step(70_000, None, &still), Order::Wait);
        assert_eq!(f.step(70_001 + QUIT, None, &still), Order::Quit);
    }

    #[test]
    fn a_pause_of_ours_is_respected() {
        let (mut f, a) = (Follower::default(), song("a"));
        f.step(0, Some(&heard("a", 0)), &Here::default());
        f.put(f.turn(), a.clone(), 100);
        let still = Here {
            playing: false,
            ..here(&a, 5_000)
        };
        for now in [10_000, 60_000, 120_000] {
            assert_eq!(f.step(now, Some(&heard("a", 0)), &still), Order::Wait);
        }
        // Al volver a darle, se pone a la par.
        assert_eq!(
            f.step(122_000, Some(&heard("a", 0)), &here(&a, 7_000)),
            Order::Seek(122_400)
        );
    }

    #[test]
    fn another_song_of_ours_ends_it_and_one_of_theirs_does_not() {
        let (mut f, a) = (Follower::default(), song("a"));
        f.step(0, Some(&heard("a", 0)), &Here::default());
        f.put(f.turn(), a.clone(), 1_000);
        let mine = song("mia");
        // Mientras carga aún se ve la anterior.
        assert_eq!(
            f.step(3_000, Some(&heard("a", 0)), &here(&mine, 5)),
            Order::Wait
        );
        let theirs = heard("b", 40_000);
        assert_eq!(
            f.step(41_000, Some(&theirs), &here(&a, 41_000)),
            Order::Play(song("b"))
        );
        f.put(f.turn(), song("b"), 42_000);
        assert_eq!(f.step(90_000, Some(&theirs), &here(&mine, 5)), Order::Leave);
    }

    #[test]
    fn an_answer_for_an_older_song_is_ignored() {
        let mut f = Follower::default();
        f.step(1_000, Some(&heard("a", 0)), &Here::default());
        let first = f.turn();
        f.step(3_000, Some(&heard("b", 2_500)), &Here::default());
        let second = f.turn();
        // La segunda contesta antes; la primera ya no cambia nada.
        assert!(f.put(second, song("b"), 3_200));
        assert!(!f.put(first, song("a"), 3_400));
        assert!(f.ours.as_ref().is_some_and(|t| t.same(&song("b"))));
        // Dejar de seguir y volver a la misma canción tampoco la rescata.
        let mut again = Follower::default();
        again.step(5_000, Some(&heard("b", 2_500)), &Here::default());
        assert!(!again.put(second, song("b"), 5_100));
    }

    #[test]
    fn where_to_enter() {
        assert_eq!(enter_at(1_000, 31_000, 200_000), 30_000);
        assert_eq!(enter_at(1_000, 500_000, 200_000), 0);
        assert_eq!(enter_at(1_000, 500_000, 0), 0);
        // El reloj del amigo va adelantado.
        assert_eq!(enter_at(9_000, 5_000, 200_000), 0);
    }
}
