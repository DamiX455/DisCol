//! Música con amigos, del lado del chat. No hay servidor propio: lo que suena
//! viaja en la actividad, y todo lo demás son mensajes y encuestas de Discord
//! que envía el usuario. Aquí nada se manda solo: las tarjetas y las listas
//! se dejan preparadas en el editor, y la encuesta sale al pulsar su botón.
//!
//! Lo que llega de otros solo aporta una fuente y un número con la forma
//! correcta (`dl_music::friends`), y no suena nada hasta que se pulsa.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use dl_music::{
    follow::{Follower, Heard, Here, Order, enter_at},
    friends::{self as share, Mode, Shared},
    guess::{Game, SNIPPET_MS},
    pack,
    poster::{self, Picture, Poster},
    proto::Track,
};
use slint::{ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel};

use super::*;
use crate::bridge::Pixels;
use crate::music::{
    self,
    library::{self, Social},
};
use crate::{Lily, LilyCards, LilyFriend, LilyNote, LilyScore};

/// Cada cuánto se mira si se va a la par.
const PACE: Duration = Duration::from_secs(2);
/// Lado de la foto de cada amigo.
const FACE: u32 = 40;
/// Si una canción de la adivinanza no arranca en esto, se salta.
const PATIENCE: Duration = Duration::from_secs(25);
/// Mensajes de atrás en los que se busca la tarjeta de lo que suena.
const RECENT: usize = 60;

#[derive(Clone, Copy)]
enum Round {
    /// Aún no se ha pedido ninguna.
    Ready,
    /// Pedida: el trozo cuenta desde que se oye.
    Waiting(Instant),
    Open(Instant),
    Shown,
    Over,
}

struct Contest {
    game: Game,
    round: Round,
    channel: u64,
    /// El último mensaje ya leído.
    after: u64,
}

#[derive(Default)]
struct Party {
    /// Los amigos de la página, en el orden en que se ven.
    rows: Vec<u64>,
    following: Option<(u64, Follower)>,
    /// La última encuesta: en qué chat y con qué canciones.
    vote: Option<(u64, Vec<Track>)>,
    contest: Option<Contest>,
    /// Tarjeta y número de reacciones que ya flotaron.
    floated: (u64, u32),
}

thread_local! {
    static PARTY: RefCell<Party> = RefCell::default();
    static STEPS: Timer = Timer::default();
    static CLOCK: Timer = Timer::default();
}

pub(in crate::ui) fn connect(ctrl: &Rc<Controller>) {
    PARTY.take();
    library::on_social(handle);
    ctrl.window.global::<LilyCards>().on_press(|key, action| {
        if let Some(c) = current() {
            press(&c, &key, &action);
        }
    });
}

fn handle(what: Social) {
    let Some(c) = current() else { return };
    match what {
        Social::Act(name, n) => act(&c, &name, n),
        Social::Card(track, lines) => card(&c, track, lines),
        Social::List(name, tracks) => list(&c, &name, &tracks),
        Social::Page => refresh(&c),
        Social::Song => {
            PARTY.with_borrow_mut(|p| p.floated = (0, 0));
            c.window.global::<Lily>().set_reactions(ModelRc::default());
            float(&c);
        }
    }
}

fn act(c: &Controller, name: &str, n: i32) {
    match name {
        "share" => sharing(c, n == 1),
        "dj" => dj(c, n == 1),
        "follow" => follow(c, n),
        "unfollow" => unfollow(c, false),
        "vote" => vote(c),
        "vote-winner" => winner(c),
        "game" => match n {
            1 => start_game(c),
            2 => next_round(c),
            3 => reveal(c),
            5 => {
                let text = PARTY.with_borrow(|p| p.contest.as_ref().map(|x| x.game.report()));
                if let Some(text) = text {
                    draft(c, &text);
                }
            }
            _ => end_game(c),
        },
        _ => {}
    }
}

/// Un aviso donde el usuario está mirando.
fn say(c: &Controller, text: &str) {
    if c.window.global::<Lily>().get_opened() {
        let text = text.to_owned();
        music::with(move |m| m.say(&text));
    } else {
        c.show_error(text);
    }
}

fn open_chat(c: &Controller) -> Option<u64> {
    let open = c.state.borrow().open;
    if open.is_none() {
        say(c, t!("Abre antes el chat al que quieres enviarlo."));
    }
    open
}

/// Deja un texto en el editor, detrás de lo que hubiera. Lo envía el usuario.
fn draft(c: &Controller, text: &str) {
    if open_chat(c).is_none() {
        return;
    }
    let old = c.draft();
    let old = old.trim_end();
    c.set_draft(if old.is_empty() {
        text.to_owned()
    } else {
        format!("{old}\n{text}")
    });
    music::with(|m| m.step_aside());
    let w = c.window.as_weak();
    Timer::single_shot(Duration::from_millis(30), move || {
        if let Some(w) = w.upgrade() {
            w.invoke_focus_composer();
        }
    });
}

// ------------------------------------------------------------- quién escucha

fn sharing(c: &Controller, on: bool) {
    if crate::extras::with(|e| e.music) != on {
        c.window
            .global::<crate::Extras>()
            .invoke_toggle("music".into());
    }
    if !on {
        music::with(|m| {
            if m.mode == Mode::Dj {
                m.set_mode(Mode::Listen);
            }
        });
    }
}

fn dj(c: &Controller, on: bool) {
    if on && !crate::extras::with(|e| e.music) {
        return say(
            c,
            t!("Activa antes «Compartir lo que escucho»: sin eso, nadie puede seguirte."),
        );
    }
    if on && busy(c) {
        return;
    }
    music::with(move |m| m.set_mode(if on { Mode::Dj } else { Mode::Listen }));
}

/// Ya se está en otra cosa que no se puede mezclar.
fn busy(c: &Controller) -> bool {
    let (follows, plays) = PARTY.with_borrow(|p| (p.following.is_some(), p.contest.is_some()));
    if follows {
        say(
            c,
            t!("Estás escuchando a la vez que otra persona: sal antes."),
        );
    } else if plays {
        say(c, t!("Termina antes la adivinanza."));
    }
    follows || plays
}

fn page_shown(c: &Controller) -> bool {
    let g = c.window.global::<Lily>();
    c.visible.get() && g.get_opened() && g.get_page() == 10
}

/// Lo que publica alguien: su canción, si se puede seguir.
fn heard(s: &Store, id: u64) -> Option<(Mode, Heard)> {
    let rich = s.peer(id)?.rich.as_deref()?;
    rich.iter().find_map(|r| {
        let (mode, track) = share::from_party(&r.party)?;
        let heard = Heard {
            track,
            start_ms: r.start_ms,
        };
        Some((mode, heard))
    })
}

fn name_of(c: &Controller, s: &Store, f: &Relation) -> String {
    let name = super::super::social::alias(s, f.id).unwrap_or_else(|| display_line(f.name()));
    super::super::extras::masked(c, &name)
}

/// La página de amigos: quién escucha y a qué chat va la encuesta.
pub(in crate::ui) fn refresh(c: &Controller) {
    if !page_shown(c) {
        return;
    }
    let following = PARTY.with_borrow(|p| p.following.as_ref().map(|f| f.0));
    let mut wanted = Vec::new();
    let mut list: Vec<(u64, LilyFriend)> = {
        let s = lock(&c.store);
        let all = s.relations().all().iter();
        all.filter(|f| f.kind == RelKind::Friend)
            .filter_map(|f| {
                let rich = s.peer(f.id)?.rich.as_deref()?;
                let r = rich.iter().find(|r| r.kind == 2)?;
                let party = share::from_party(&r.party);
                let (_, title, artist, _) = texts(r);
                let name = name_of(c, &s, f);
                let face = f
                    .avatar()
                    .and_then(|hash| voice_avatar_req(f.id, &hash, FACE, c.scale()));
                let shown = |text: &str| super::super::extras::masked(c, &display_line(text));
                let friend = LilyFriend {
                    initials: initials(&name).into(),
                    avatar: picture(c, face, &mut wanted),
                    title: shown(title).into(),
                    artist: shown(&artist).into(),
                    mode: match party {
                        Some((Mode::Dj, _)) => 1,
                        Some((Mode::Guess, _)) => 2,
                        _ => 0,
                    },
                    can_follow: party.is_some(),
                    following: following == Some(f.id),
                    name: name.into(),
                };
                Some((f.id, friend))
            })
            .collect()
    };
    list.sort_by_cached_key(|(_, f)| (!f.can_follow, f.name.to_lowercase()));
    list.truncate(100);
    let (ids, rows): (Vec<_>, Vec<_>) = list.into_iter().unzip();
    PARTY.with_borrow_mut(|p| p.rows = ids);
    let chat = c.state.borrow().open.map(|_| c.window.get_channel_title());
    let g = c.window.global::<Lily>();
    g.set_friends(ModelRc::new(VecModel::from(rows)));
    g.set_chat_name(chat.unwrap_or_default());
    c.request(wanted);
    music::with(|m| m.count_picks());
}

/// Se abrió otra conversación. El título llega un poco después.
pub(in crate::ui) fn chat_changed() {
    Timer::single_shot(Duration::ZERO, || {
        if let Some(c) = current() {
            refresh(&c);
            float(&c);
        }
    });
}

// ----------------------------------------------------------- a la vez / DJ

fn follow(c: &Controller, n: i32) {
    let picked = PARTY.with_borrow(|p| {
        let id = *p.rows.get(usize::try_from(n).ok()?)?;
        Some((id, p.following.as_ref().is_some_and(|f| f.0 == id)))
    });
    let Some((id, already)) = picked else { return };
    if already {
        return unfollow(c, false);
    }
    if PARTY.with_borrow(|p| p.contest.is_some()) {
        return say(c, t!("Termina antes la adivinanza."));
    }
    let name = {
        let s = lock(&c.store);
        let friend = s.relations().all().iter().find(|f| f.id == id);
        friend.map(|f| name_of(c, &s, f)).unwrap_or_default()
    };
    PARTY.with_borrow_mut(|p| p.following = Some((id, Follower::default())));
    c.window.global::<Lily>().set_following(name.into());
    music::with(|m| m.guest());
    STEPS.with(|t| t.start(TimerMode::Repeated, PACE, step));
    step();
    refresh(c);
}

fn unfollow(c: &Controller, keep: bool) {
    STEPS.with(Timer::stop);
    if PARTY.with_borrow_mut(|p| p.following.take()).is_none() {
        return;
    }
    c.window.global::<Lily>().set_following(SharedString::new());
    music::with(move |m| m.host_again(keep));
    refresh(c);
}

fn step() {
    let Some(c) = current() else { return };
    let Some(id) = PARTY.with_borrow(|p| p.following.as_ref().map(|f| f.0)) else {
        return;
    };
    let theirs = heard(&lock(&c.store), id);
    music::with(move |m| {
        // Con la tecla del pánico no se sigue a nadie: al volver se verá.
        if m.silent() {
            return;
        }
        let now = now_ms();
        let order = PARTY.with_borrow_mut(|p| {
            let (_, follower) = p.following.as_mut().filter(|f| f.0 == id)?;
            let here = Here {
                track: m.now(),
                playing: m.is_playing(),
                loading: m.is_loading(),
                pos_ms: m.position(),
                dur_ms: m.length(),
            };
            Some(follower.step(now, theirs.as_ref().map(|h| &h.1), &here))
        });
        if let Some((mode, _)) = &theirs {
            // Quien sigue no pincha: solo hereda el secreto del juego.
            m.set_mode(if *mode == Mode::Guess {
                Mode::Guess
            } else {
                Mode::Listen
            });
        }
        match order {
            Some(Order::Play(track)) => {
                let start = theirs.map_or(now, |h| h.1.start_ms);
                enter(m, id, track, start);
            }
            Some(Order::Pause) => m.pause(),
            Some(Order::Resume) => m.play(),
            Some(Order::Seek(ms)) => m.seek(ms),
            Some(Order::Leave) => leave(true, ""),
            Some(Order::Quit) => leave(false, t!("Hace rato que no pone música: ya no la sigues.")),
            Some(Order::Wait) | None => {}
        }
    });
}

/// Pone la canción de quien se sigue, por donde vaya ahora.
fn enter(m: &mut music::Music, id: u64, track: Track, start: u64) {
    let asked = track.clone();
    let turn = PARTY.with_borrow(|p| p.following.as_ref().map_or(0, |f| f.1.turn()));
    m.resolve(vec![track], move |m, mut found| {
        let real = found.pop();
        // Sin motor, o con la tecla del pánico, no se pone nada: cuando se
        // pueda, se empieza por la que suene entonces.
        let later = m.silent() || m.away();
        let current = PARTY.with_borrow_mut(|p| {
            let Some((_, follower)) = p.following.as_mut().filter(|f| f.0 == id) else {
                return false;
            };
            if later && follower.turn() == turn {
                *follower = Follower::default();
            }
            follower.put(turn, real.clone().unwrap_or(asked), now_ms())
        });
        if !current {
            // Ya va por otra canción, o ya no se le sigue.
            return;
        }
        let Some(track) = real else {
            return m.say(t!(
                "Esa canción no se puede abrir aquí. Se probará con la siguiente."
            ));
        };
        let at = enter_at(start, now_ms(), track.dur_ms);
        m.follow_song(track, at);
    });
}

fn leave(keep: bool, why: &'static str) {
    Timer::single_shot(Duration::ZERO, move || {
        if let Some(c) = current() {
            unfollow(&c, keep);
            if !why.is_empty() {
                say(&c, why);
            }
        }
    });
}

// ------------------------------------------------------- tarjetas y listas

/// Prepara la imagen de una canción y la deja en el editor.
fn card(c: &Controller, track: Track, lines: Vec<String>) {
    let Some(ch) = open_chat(c) else { return };
    say(c, t!("Preparando la tarjeta…"));
    music::with(move |m| {
        let dress = m.lily_now();
        let asked = track.clone();
        m.art_path(asked, move |_, path| {
            let work = move || {
                let done = paint(&track, &lines, path.as_deref(), dress);
                let _ = slint::invoke_from_event_loop(move || card_done(ch, &track, done));
            };
            let _ = std::thread::Builder::new()
                .name("lily-tarjeta".into())
                .stack_size(1024 * 1024)
                .spawn(work);
        });
    });
}

fn card_done(ch: u64, track: &Track, done: Result<crate::files::Picked, &'static str>) {
    let Some(c) = current() else { return };
    let here = c.state.borrow().open == Some(ch);
    let fine = done.is_ok();
    c.files_chosen_for(Some(ch), done.map(|file| vec![file]));
    if here && fine {
        // La música del disco no lleva referencia: solo va la imagen.
        match share::song_message(track) {
            Some(text) => draft(&c, &text),
            None => music::with(|m| m.step_aside()),
        }
    }
}

fn rgba(p: &Pixels) -> Vec<u8> {
    match p {
        Pixels::Rgba(_) => p.as_bytes().to_vec(),
        Pixels::Rgb(_) => p
            .as_bytes()
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|&[r, g, b]| [r, g, b, 255])
            .collect(),
    }
}

/// Dibuja la tarjeta y la guarda con las imágenes pegadas, que se borran
/// solas al enviarlas o al salir.
fn paint(
    track: &Track,
    lines: &[String],
    path: Option<&str>,
    dress: Option<(&'static str, &'static str)>,
) -> Result<crate::files::Picked, &'static str> {
    let cover = path.and_then(|path| library::open_cover(path, 480));
    let tint = cover
        .as_ref()
        .map_or_else(|| library::tint(track), library::dominant);
    let cover = cover.map(|p| (p.width() as usize, p.height() as usize, rgba(&p)));
    let clip = if lines.is_empty() { "quieta" } else { "canta" };
    let lily = dress.and_then(|(outfit, extra)| {
        let (atlas, clip) = pack::find(outfit, extra, clip)?;
        let mut out = vec![0; pack::BYTES];
        atlas.paint(clip, 0, &mut out)?;
        Some(out)
    });
    let title = if track.title.is_empty() {
        t!("Canción sin título")
    } else {
        &track.title
    };
    let drawn = poster::draw(&Poster {
        title,
        artist: &track.artist,
        lyric: lines,
        cover: cover.as_ref().map(|(width, height, rgba)| Picture {
            width: *width,
            height: *height,
            rgba,
        }),
        lily: lily.as_deref().map(|rgba| Picture {
            width: pack::WIDTH,
            height: pack::HEIGHT,
            rgba,
        }),
        accent: [tint.red(), tint.green(), tint.blue()],
    });
    let drawn = drawn.ok_or(t!("No se pudo dibujar la tarjeta."))?;
    crate::clipboard::save_rgba(
        &crate::clipboard::paste_dir(),
        poster::WIDTH as u32,
        poster::HEIGHT as u32,
        &drawn,
    )
}

fn list(c: &Controller, name: &str, tracks: &[Track]) {
    if open_chat(c).is_none() {
        return;
    }
    let id = share::new_list_id(now_ms());
    let Some((text, count)) = share::list_message(&id, name, tracks) else {
        return say(
            c,
            t!("Aquí no hay nada que compartir: la música de tu disco solo la oyes tú."),
        );
    };
    draft(c, &text);
    if count < tracks.len() {
        c.show_error(&tf!(
            "Caben {} de {} en un mensaje. La música de tu disco no se comparte.",
            count,
            tracks.len()
        ));
    }
}

/// Lo que se ve de un mensaje de LilyMusic, bajo su texto.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Note {
    kind: u8,
    title: String,
    detail: String,
    tint: [u8; 3],
    live: bool,
}

pub(in crate::ui) fn notes(content: &str) -> Vec<Note> {
    // Casi ningún mensaje lo es: se descarta sin leerlo.
    if !content.contains("LilyMusic") || music::peek(|m| m.shows_cards()) == Some(false) {
        return Vec::new();
    }
    share::read(content)
        .map(|shared| note(content, shared))
        .into_iter()
        .collect()
}

fn note(content: &str, shared: Shared) -> Note {
    let name = share::headline(content);
    let (kind, tracks) = match shared {
        Shared::Song(track) => (1, vec![track]),
        Shared::List { tracks, .. } => (2, tracks),
        Shared::Add { tracks, .. } => (3, tracks),
    };
    let source = tracks.first().map(|t| t.source);
    // El color sale del texto: del mensaje no se pide ninguna imagen.
    let tint = tracks.into_iter().next().map(|mut track| {
        track.title.clone_from(&name);
        library::tint(&track)
    });
    let tint = tint.unwrap_or_default();
    let count = match share::read(content) {
        Some(Shared::List { tracks, .. }) => tracks.len(),
        _ => 1,
    };
    let live = source == Some(dl_music::proto::Source::Radio);
    Note {
        kind,
        detail: match (kind, source) {
            (2, _) => library::songs(count),
            (_, Some(source)) => tf!("Suena desde {}", music::source_name(source)),
            _ => String::new(),
        },
        title: name,
        tint: [tint.red(), tint.green(), tint.blue()],
        live,
    }
}

impl Note {
    /// Modo streamer: el título lo escribe quien manda el mensaje.
    pub(in crate::ui) fn mask_private(&mut self) {
        if let std::borrow::Cow::Owned(safe) = dl_core::privacy::mask(&self.title) {
            self.title = safe;
        }
    }

    pub(in crate::ui) fn item(&self, message: &str) -> LilyNote {
        let [r, g, b] = self.tint;
        LilyNote {
            key: message.into(),
            kind: self.kind.into(),
            head: match self.kind {
                2 => t!("LISTA COMPARTIDA"),
                3 => t!("PARA LA LISTA"),
                _ => t!("CANCIÓN"),
            }
            .into(),
            title: self.title.as_str().into(),
            detail: self.detail.as_str().into(),
            art: Default::default(),
            tint: slint::Color::from_rgb_u8(r, g, b),
            live: self.live,
            can_add: true,
        }
    }
}

/// Un botón de la tarjeta de un mensaje.
fn press(c: &Controller, key: &str, action: &str) {
    let Some(ch) = c.state.borrow().open else {
        return;
    };
    let texts: Vec<(u64, String)> = {
        let s = lock(&c.store);
        let all = s.messages(ch).iter();
        all.filter(|m| m.content.contains("LilyMusic"))
            .map(|m| (m.id, m.content.to_string()))
            .collect()
    };
    let Some((_, content)) = texts.iter().find(|(id, _)| id.to_string() == key) else {
        return;
    };
    let Some(shared) = share::read(content) else {
        return;
    };
    let track = match shared {
        Shared::List { id, .. } if action == "open" => {
            let tracks = share::gather(&id, texts.iter().map(|(_, text)| text.as_str()));
            let name = super::super::extras::masked(c, &share::headline(content));
            let asked = tracks.len();
            say(c, t!("Buscando las canciones de la lista…"));
            return music::with(move |m| {
                m.resolve(tracks, move |m, found| {
                    if m.away() {
                        return no_luck(m);
                    }
                    m.show_shared(name, asked, found);
                });
            });
        }
        Shared::List { id, .. } => {
            let now = music::peek(|m| m.now().cloned()).flatten();
            return match now.as_ref().and_then(|t| share::add_message(&id, t)) {
                Some(text) => draft(c, &text),
                None => say(
                    c,
                    t!("Pon antes una canción que no sea de tu disco: se añade la que suena."),
                ),
            };
        }
        Shared::Song(track) => track,
        Shared::Add { mut tracks, .. } => tracks.swap_remove(0),
    };
    let action = action.to_owned();
    music::with(move |m| {
        m.resolve(vec![track], move |m, mut found| {
            let Some(track) = found.pop() else {
                return no_luck(m);
            };
            match action.as_str() {
                "play" => m.play_track(track, 0),
                "queue" => m.enqueue(vec![track], false),
                "like" => m.like(track, true),
                _ => {}
            }
        });
    });
}

/// Lo pedido desde una tarjeta no se pudo abrir.
fn no_luck(m: &music::Music) {
    let why = if m.away() {
        t!("El motor de música no está disponible.")
    } else {
        t!("No se pudo abrir esa canción.")
    };
    // Si falta el motor, su página ya dice qué hacer.
    if m.broken() {
        m.main(|g| g.set_opened(true));
    }
    Timer::single_shot(Duration::ZERO, move || {
        if let Some(c) = current() {
            say(&c, why);
        }
    });
}

/// Las reacciones de la tarjeta de lo que suena, flotando en la carátula.
fn float(c: &Controller) {
    let now = music::peek(|m| m.now().filter(|_| m.floats()).cloned()).flatten();
    let (Some(now), Some(ch)) = (now, c.state.borrow().open) else {
        return;
    };
    let found = {
        let s = lock(&c.store);
        s.messages(ch)
            .iter()
            .rev()
            .take(RECENT)
            .find(|m| matches!(share::read(&m.content), Some(Shared::Song(t)) if t.same(&now)))
            .map(|m| (m.id, m.reactions.clone()))
    };
    let Some((id, reactions)) = found else { return };
    let total = reactions.iter().map(|r| r.count).sum::<u32>();
    let old = PARTY.with_borrow_mut(|p| std::mem::replace(&mut p.floated, (id, total)));
    if old == (id, total) || total == 0 {
        return;
    }
    // Los emojis de servidor son imágenes; aquí solo caben los de texto.
    let rising: Vec<SharedString> = reactions
        .iter()
        .filter(|r| !r.emoji.contains(':'))
        .flat_map(|r| std::iter::repeat_n(r.emoji.as_str(), r.count.min(3) as usize))
        .take(9)
        .map(Into::into)
        .collect();
    let g = c.window.global::<Lily>();
    g.set_reactions(ModelRc::new(VecModel::from(rising)));
    g.set_reactions_turn(g.get_reactions_turn().wrapping_add(1));
}

/// Mensajes, votos o reacciones nuevos en un canal.
pub(in crate::ui) fn messages_changed(c: &Controller, ch: u64) {
    answers(c, ch);
    if c.state.borrow().open == Some(ch) {
        float(c);
    }
}

// ----------------------------------------------------------------- votación

fn vote(c: &Controller) {
    let Some(ch) = open_chat(c) else { return };
    let picks = music::peek(|m| m.picks()).unwrap_or_default();
    let Some(text) = share::vote_command(t!("¿Qué canción suena ahora?"), &picks) else {
        return say(c, t!("Elige de 2 a 4 canciones distintas."));
    };
    // La encuesta sale por el mismo camino que un mensaje escrito, con sus
    // permisos y sus avisos; este clic es el envío.
    if !c.send(&text, "", &ch.to_string()) {
        return;
    }
    PARTY.with_borrow_mut(|p| p.vote = Some((ch, picks)));
    let chat = c.window.get_channel_title();
    c.window.global::<Lily>().set_vote_note(
        tf!(
            "Encuesta enviada a {}. Cuando hayan votado, pon aquí la ganadora.",
            chat
        )
        .into(),
    );
    music::with(|m| m.clear_picks());
}

fn winner(c: &Controller) {
    let Some((ch, mut picks)) = PARTY.with_borrow(|p| p.vote.clone()) else {
        return;
    };
    let answers: Vec<String> = picks.iter().map(share::answer).collect();
    let votes = {
        let s = lock(&c.store);
        let me = s.me().id;
        let mut mine = s.messages(ch).iter().rev().filter(|m| m.author.id == me);
        mine.find_map(|m| {
            let poll = m.extra.as_deref()?.poll.as_ref()?;
            let same = poll.answers.len() == answers.len()
                && poll
                    .answers
                    .iter()
                    .zip(&answers)
                    .all(|(a, b)| a.text.trim() == b.trim());
            same.then(|| poll.answers.iter().map(|a| a.votes).collect::<Vec<u32>>())
        })
    };
    let Some(votes) = votes else {
        return say(
            c,
            t!("Abre el chat de la encuesta para poder leer los votos."),
        );
    };
    let Some(best) = share::winner(&votes) else {
        return say(c, t!("Nadie ha votado todavía."));
    };
    let text = tf!(
        "Va ganando «{}», con {} de {} votos. Suena a continuación.",
        answers[best],
        votes[best],
        votes.iter().sum::<u32>()
    );
    c.window.global::<Lily>().set_vote_note(text.into());
    let track = picks.swap_remove(best);
    music::with(move |m| m.enqueue(vec![track], true));
}

// ------------------------------------------------------------ adivina la canción

fn start_game(c: &Controller) {
    if busy(c) {
        return;
    }
    let Some(ch) = open_chat(c) else { return };
    let mut songs = music::peek(|m| m.songs().to_vec()).unwrap_or_default();
    // En otro orden: así también puede jugar quien pone la música.
    rand::seq::SliceRandom::shuffle(&mut songs[..], &mut rand::thread_rng());
    let Some(game) = Game::new(songs) else {
        return say(
            c,
            t!("Hacen falta 3 canciones con título en la cola. Las emisoras no valen."),
        );
    };
    let rounds = game.rounds();
    PARTY.with_borrow_mut(|p| {
        p.contest = Some(Contest {
            game,
            round: Round::Ready,
            channel: ch,
            after: 0,
        });
    });
    let g = c.window.global::<Lily>();
    g.set_game(1);
    g.set_game_answer(t!("¿Listos?").into());
    g.set_game_note(
        tf!(
            "{} canciones. Las respuestas se leen en «{}»: 3 puntos para quien acierte primero, 2 y 1 para los siguientes, y 1 por decir el artista.",
            rounds,
            c.window.get_channel_title()
        )
        .into(),
    );
    g.set_scores(ModelRc::default());
    music::with(|m| m.pause());
}

fn next_round(c: &Controller) {
    let song = PARTY.with_borrow_mut(|p| {
        let x = p.contest.as_mut()?;
        let more = match x.round {
            Round::Ready => true,
            Round::Shown => x.game.advance(),
            _ => return None,
        };
        if !more {
            x.round = Round::Over;
            return Some(None);
        }
        x.round = Round::Waiting(Instant::now());
        let at = x.game.starts_at();
        let place = (x.game.round() + 1, x.game.rounds());
        Some(x.game.song().cloned().map(|song| (song, at, place)))
    });
    let g = c.window.global::<Lily>();
    match song {
        None => {}
        Some(None) => over(c),
        Some(Some((song, at, (round, rounds)))) => {
            g.set_game(2);
            g.set_game_left((SNIPPET_MS / 1000) as i32);
            g.set_game_note(tf!("Canción {} de {}", round, rounds).into());
            music::with(move |m| {
                m.set_mode(Mode::Guess);
                m.play_track(song, at);
            });
            CLOCK.with(|t| t.start(TimerMode::Repeated, Duration::from_millis(500), tick));
        }
    }
}

/// Medio segundo del trozo que suena.
fn tick() {
    let Some(c) = current() else { return };
    enum Now {
        Nothing,
        Left(i32),
        Time,
        Lost,
    }
    // Al empezar a oírse, los mensajes de antes ya no cuentan.
    let latest = |ch: u64| {
        let s = lock(&c.store);
        s.messages(ch).last().map_or(0, |m| m.id)
    };
    let now = PARTY.with_borrow_mut(|p| {
        let Some(x) = p.contest.as_mut() else {
            return Now::Nothing;
        };
        match x.round {
            Round::Waiting(since) => {
                let sounds = music::peek(|m| {
                    let ours = m.now().zip(x.game.song()).is_some_and(|(a, b)| a.same(b));
                    ours && m.is_playing() && !m.is_loading()
                });
                if sounds == Some(true) {
                    x.after = latest(x.channel);
                    x.game.listen();
                    x.round = Round::Open(Instant::now());
                } else if since.elapsed() > PATIENCE {
                    return Now::Lost;
                }
                Now::Nothing
            }
            Round::Open(since) => {
                let left = SNIPPET_MS.saturating_sub(since.elapsed().as_millis() as u64);
                if left == 0 {
                    Now::Time
                } else {
                    Now::Left(left.div_ceil(1000) as i32)
                }
            }
            _ => Now::Nothing,
        }
    });
    match now {
        Now::Nothing => {}
        Now::Left(left) => c.window.global::<Lily>().set_game_left(left),
        Now::Time => reveal(&c),
        Now::Lost => {
            say(
                &c,
                t!("Esa canción no se pudo abrir: esta ronda no cuenta."),
            );
            reveal(&c);
        }
    }
}

fn reveal(c: &Controller) {
    let was = PARTY.with_borrow_mut(|p| {
        let x = p.contest.as_mut()?;
        if !matches!(x.round, Round::Waiting(_) | Round::Open(_)) {
            return None;
        }
        x.round = Round::Shown;
        x.game.reveal().map(share::answer)
    });
    let Some(was) = was else { return };
    CLOCK.with(Timer::stop);
    let g = c.window.global::<Lily>();
    g.set_game(3);
    g.set_game_answer(was.into());
    // Ya se puede decir: sigue sonando con su nombre hasta la siguiente.
    music::with(|m| m.set_mode(Mode::Listen));
}

fn over(c: &Controller) {
    let best = PARTY.with_borrow(|p| {
        let x = p.contest.as_ref()?;
        x.game.table().into_iter().next()
    });
    let g = c.window.global::<Lily>();
    g.set_game(4);
    g.set_game_note(t!("Fin de la partida").into());
    g.set_game_answer(match best {
        Some(p) => tf!("Gana {}", super::super::extras::masked(c, &p.name)).into(),
        None => t!("Esta vez no acertó nadie").into(),
    });
    music::with(|m| m.pause());
}

fn end_game(c: &Controller) {
    CLOCK.with(Timer::stop);
    if PARTY.with_borrow_mut(|p| p.contest.take()).is_none() {
        return;
    }
    let g = c.window.global::<Lily>();
    g.set_game(0);
    g.set_scores(ModelRc::default());
    music::with(|m| m.set_mode(Mode::Listen));
}

/// Lo que se ha escrito en el chat de la partida.
fn answers(c: &Controller, ch: u64) {
    let from = PARTY.with_borrow(|p| {
        let x = p.contest.as_ref()?;
        (x.channel == ch && x.game.is_open()).then_some(x.after)
    });
    let Some(from) = from else { return };
    let said: Vec<(u64, u64, String, String)> = {
        let s = lock(&c.store);
        let guild = s.channel_ref(ch).and_then(|x| x.guild);
        let news = s.messages(ch).iter().filter(|m| m.id > from);
        news.map(|m| {
            let name = display_line(&s.user_look(guild, &m.author).0);
            (m.id, m.author.id, name, m.content.to_string())
        })
        .collect()
    };
    let table = PARTY.with_borrow_mut(|p| {
        let x = p.contest.as_mut()?;
        for (id, who, name, text) in &said {
            x.after = x.after.max(*id);
            x.game.answer(*who, name, text);
        }
        Some(x.game.table())
    });
    let rows: Vec<LilyScore> = table
        .into_iter()
        .flatten()
        .take(8)
        .map(|p| LilyScore {
            name: super::super::extras::masked(c, &p.name).into(),
            points: p.points.min(9_999) as i32,
        })
        .collect();
    c.window
        .global::<Lily>()
        .set_scores(ModelRc::new(VecModel::from(rows)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_lily_messages_get_a_card() {
        assert!(notes("hola").is_empty());
        assert!(notes("me gusta LilyMusic").is_empty());
        let song = notes("**Lluvia · Marea**\n-# LilyMusic canción audius:D7KyD");
        assert_eq!(
            (song[0].kind, song[0].title.as_str()),
            (1, "Lluvia · Marea")
        );
        assert!(!song[0].live);
        let list = notes(
            "**Lista compartida: Viaje**\n1. a\n2. b\n-# LilyMusic lista abcd2345 audius:D7KyD jamendo:1884527",
        );
        assert_eq!((list[0].kind, list[0].title.as_str()), (2, "Viaje"));
        // En modo streamer, el título tampoco enseña datos privados.
        let mut mail = notes("**persona@ejemplo.com**\n-# LilyMusic canción audius:D7KyD");
        assert_eq!(mail[0].item("1").title, "persona@ejemplo.com");
        mail[0].mask_private();
        assert_eq!(mail[0].item("1").title, dl_core::privacy::HIDDEN);
        // Una dirección inventada no se convierte en nada.
        assert!(notes("x\n-# LilyMusic canción archive:..%2Fx").is_empty());
    }
}
