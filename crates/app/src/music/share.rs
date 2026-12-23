//! Lo que la música con amigos (`friends.rs`) necesita del reproductor:
//! poner la canción de otra persona apartando la cola propia, taparlo todo
//! mientras se juega a adivinar y preguntar títulos y carátulas.

use std::{cell::RefCell, collections::VecDeque, rc::Rc};

use dl_music::proto::{Answer, Cmd, Import, Missing, Track};

use super::{Mode, Music, Phase, Saved};

/// Canciones por las que se pregunta a la vez.
const TOGETHER: usize = 4;

type Then = Box<dyn FnOnce(&mut Music, Vec<Track>)>;

/// Una tanda de canciones de las que solo se sabe la fuente y el número.
struct Lookup {
    left: VecDeque<(usize, Track)>,
    found: Vec<Option<Track>>,
    flying: usize,
    then: Option<Then>,
}

impl Music {
    /// Pregunta a su fuente título, artista y duración de cada una. `then`
    /// recibe, en el mismo orden, las que existen; ninguna, si el motor se cae
    /// a medias ([`Self::away`]).
    pub(crate) fn resolve(
        &mut self,
        tracks: Vec<Track>,
        then: impl FnOnce(&mut Self, Vec<Track>) + 'static,
    ) {
        let job = Rc::new(RefCell::new(Lookup {
            found: vec![None; tracks.len()],
            left: tracks.into_iter().enumerate().collect(),
            flying: 0,
            then: Some(Box::new(then)),
        }));
        for _ in 0..TOGETHER {
            self.look_up(&job);
        }
    }

    fn look_up(&mut self, job: &Rc<RefCell<Lookup>>) {
        let next = job.borrow_mut().left.pop_front();
        let Some((i, track)) = next else {
            let mut j = job.borrow_mut();
            if j.flying == 0
                && let Some(then) = j.then.take()
            {
                let found = std::mem::take(&mut j.found).into_iter().flatten().collect();
                drop(j);
                then(self, found);
            }
            return;
        };
        job.borrow_mut().flying += 1;
        let job = Rc::clone(job);
        let cmd = Cmd::Resolve {
            track: track.clone(),
        };
        self.ask(cmd, move |m, answer| {
            {
                let mut j = job.borrow_mut();
                j.flying -= 1;
                if m.away() {
                    // El motor se fue a medias: no se pregunta por las demás.
                    j.left.clear();
                    j.found.clear();
                }
                if let Ok(Answer::Tracks { tracks, .. }) = answer {
                    // Un disco de Internet Archive trae todas las suyas.
                    let exact = tracks.iter().position(|t| t.same(&track)).unwrap_or(0);
                    j.found[i] = tracks.into_iter().nth(exact).and_then(Track::clean);
                }
            }
            m.look_up(&job);
        });
    }

    /// El archivo de la carátula de una canción; `None` si no tiene.
    pub(crate) fn art_path(
        &mut self,
        track: Track,
        then: impl FnOnce(&mut Self, Option<String>) + 'static,
    ) {
        self.ask(Cmd::Art { track }, move |m, answer| {
            let path = match answer {
                Ok(Answer::Art { path }) => Some(path),
                _ => None,
            };
            then(m, path);
        });
    }

    /// Enseña unas canciones en la página de importar, para oírlas o
    /// guardarlas. `asked`: cuántas eran, contando las que no aparecieron.
    pub(crate) fn show_shared(&mut self, name: String, asked: usize, found: Vec<Track>) {
        let lost = asked.saturating_sub(found.len());
        self.main(|g| {
            g.set_opened(true);
            g.set_page(4);
        });
        self.opened();
        self.imported(Import {
            name,
            total: asked as u32,
            read: asked as u32,
            missing: vec![
                Missing {
                    title: t!("Una canción que ya no está en su fuente").into(),
                    artist: String::new(),
                };
                lost
            ],
            found,
            playlist: None,
        });
    }

    /// Deja ver el chat, si el reproductor está por encima de él.
    pub(crate) fn step_aside(&mut self) {
        if !self.prefs.docked && self.lily(false, |g| g.get_opened()) {
            self.main(|g| g.set_opened(false));
            self.closed();
        }
    }

    /// Suena lo de otra persona: la cola propia se guarda para después.
    pub(crate) fn guest(&mut self) {
        if self.stash.is_none() {
            self.save_queue();
            self.stash = Some(Saved {
                tracks: std::mem::take(&mut self.queue),
                index: self.index.unwrap_or(0),
                at_ms: self.resume_at.unwrap_or_else(|| self.position()),
            });
            // A otra velocidad no habría forma de ir a la par.
            self.send_effect();
        }
    }

    /// Vuelve lo propio, en pausa y donde estaba. Con `keep`, se queda lo que
    /// el usuario acaba de poner.
    pub(crate) fn host_again(&mut self, keep: bool) {
        let Some(saved) = self.stash.take() else {
            return;
        };
        self.set_mode(Mode::Listen);
        self.send_effect();
        if keep {
            return self.save_soon();
        }
        let now = saved.tracks.get(saved.index).cloned();
        if self.engine.is_some() {
            self.tell(Cmd::Stop);
            if saved.tracks.is_empty() {
                self.tell(Cmd::QueueClear);
            } else {
                self.settling = true;
                let cmd = Cmd::Queue {
                    tracks: saved.tracks.clone(),
                    index: saved.index as u32,
                    play: false,
                };
                let at_ms = saved.at_ms;
                self.ask(cmd, move |m, _| {
                    m.settling = false;
                    m.back_to(at_ms);
                });
            }
        }
        self.dur_ms = now.as_ref().map_or(0, |t| t.dur_ms);
        self.index = now.is_some().then_some(saved.index);
        self.now = now;
        self.queue = saved.tracks;
        self.show_queue();
        self.new_song();
        self.back_to(saved.at_ms);
    }

    fn back_to(&mut self, at_ms: u64) {
        self.resume_at = self.now.is_some().then_some(at_ms);
        self.pos_ms = at_ms;
        self.quiet();
    }

    /// La canción de quien se sigue, y desde dónde.
    pub(crate) fn follow_song(&mut self, track: Track, at_ms: u64) {
        if self.silent() {
            return;
        }
        self.recovered();
        self.order(Cmd::Queue {
            tracks: vec![track.clone()],
            index: 0,
            play: false,
        });
        self.begin(Cmd::Play { track, at_ms }, None);
    }

    /// Se juega a adivinar: ni título, ni carátula, ni letra en ningún sitio.
    pub(super) fn veiled(&self) -> bool {
        self.mode == Mode::Guess
    }

    /// Si el motor no está o no arranca, la interfaz ya lo explica.
    pub(crate) fn broken(&self) -> bool {
        matches!(self.phase, Phase::Missing | Phase::Broken)
    }

    /// No hay motor: ni puesto ni a punto de contestar.
    pub(crate) fn away(&self) -> bool {
        self.engine.is_none()
    }

    /// La cola, en orden.
    pub(crate) fn songs(&self) -> &[Track] {
        &self.queue
    }

    pub(crate) fn length(&self) -> u64 {
        self.dur_ms
    }

    /// El traje de Lily ahora, o nada si el usuario la tiene escondida.
    pub(crate) fn lily_now(&self) -> Option<(&'static str, &'static str)> {
        self.prefs.shown.then(|| self.wearing())
    }

    pub(crate) fn shows_cards(&self) -> bool {
        self.prefs.cards
    }

    pub(crate) fn floats(&self) -> bool {
        self.prefs.floats && self.in_view()
    }
}
