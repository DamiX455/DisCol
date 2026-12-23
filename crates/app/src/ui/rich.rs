//! Actividad a la vista, como en Discord: la propia sobre el panel de
//! usuario, las tarjetas de la ficha, la segunda línea de cada MD y la
//! columna «Activos ahora» de la página de amigos (`ui/social.rs`). Une el global `Activity` con la
//! Store y con `crate::activity`.
//!
//! Las carátulas solo se piden para lo que se ve, y el reloj de los tiempos
//! solo corre con el foco puesto y algo con tiempo en pantalla.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use dl_core::relationships::{RelKind, Relation};
use dl_core::rich::Rich;
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};

use super::*;
use crate::{Activity as Ui, FriendItem, FriendsOps, RichItem};

#[path = "../music/friends.rs"]
pub(super) mod lily;

/// Lado de la carátula en la ficha, en «Activos ahora» y en la tira propia.
pub(super) const CARD_SIDE: u32 = 56;
const PAGE_SIDE: u32 = 48;
const STRIP_SIDE: u32 = 30;
const AVATAR: u32 = 32;
/// Nuestra pantalla compartida, entre las actividades de la tira.
const SCREEN: i32 = 9;

#[derive(Default)]
struct State {
    /// Desde cuándo se comparte la pantalla.
    share: Option<u64>,
    mine: Rc<VecModel<RichItem>>,
    card: Rc<VecModel<RichItem>>,
    friends: Rc<VecModel<FriendItem>>,
    /// Parte de «Activos ahora» a la vista, en px: (desde, alto).
    view: (f32, f32),
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
    static CLOCK: Timer = Timer::default();
    static TYPING: Timer = Timer::default();
    /// Origen de los segundos de `Activity.now` (un i32 no da para más).
    static BASE: Cell<u64> = const { Cell::new(0) };
    static PENDING: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn connect(ctrl: &Rc<Controller>) {
    lily::connect(ctrl);
    BASE.set(now_ms());
    let g = ctrl.window.global::<Ui>();
    STATE.with_borrow(|s| {
        g.set_mine(ModelRc::from(s.mine.clone()));
        g.set_card(ModelRc::from(s.card.clone()));
        g.set_friends(ModelRc::from(s.friends.clone()));
    });
    let weak = Rc::downgrade(ctrl);
    let with = move |f: &dyn Fn(&Controller)| {
        if let Some(c) = weak.upgrade() {
            f(&c);
        }
    };
    let on = with.clone();
    g.on_open_me(move || on(&card::open_me));
    g.on_open_card(move |id| {
        with(&|c| {
            if let Ok(user) = id.parse() {
                card::open_friend(c, user);
            }
        })
    });
    g.on_view(|from, height| {
        STATE.with_borrow_mut(|s| s.view = (from, height));
        // Llega mientras se calcula la lista: se atiende después.
        later();
    });
    own_changed();
}

// ------------------------------------------------------------------- tiempo

/// Segundos desde [`BASE`].
fn rel(ms: u64) -> i32 {
    let s = (ms as i64)
        .saturating_sub(BASE.get() as i64)
        .div_euclid(1000);
    s.clamp(i64::from(i32::MIN / 2), i64::from(i32::MAX / 2)) as i32
}

fn tick() {
    if let Some(c) = current() {
        c.window.global::<Ui>().set_now(rel(now_ms()));
    }
}

/// Pone en marcha o para el reloj.
pub(super) fn clock(c: &Controller) {
    let timed = STATE.with_borrow(|s| {
        s.mine.iter().any(|r| r.timed)
            || s.card.iter().any(|r| r.timed)
            || s.friends.iter().any(|f| f.rich.timed)
    });
    if timed {
        tick();
    }
    let run = timed && c.visible.get() && extras::focused();
    CLOCK.with(|t| match (run, t.running()) {
        (true, false) => t.start(TimerMode::Repeated, Duration::from_secs(1), tick),
        (false, true) => t.stop(),
        _ => {}
    });
}

// ---------------------------------------------------------------- tarjetas

/// Rótulo, título, detalle y nota de la tarjeta de una actividad.
fn texts(r: &Rich) -> (String, &str, String, &str) {
    let (details, state) = (r.details.as_str(), r.state.as_str());
    let verb = match r.kind {
        0 => return (t!("Jugando a").into(), &r.name, details.to_owned(), state),
        5 => {
            return (
                t!("Compitiendo en").into(),
                &r.name,
                details.to_owned(),
                state,
            );
        }
        1 => t!("En directo en"),
        2 => t!("Escuchando"),
        3 => t!("Viendo"),
        _ => "",
    };
    // Los artistas llegan separados por «; ».
    let state = if r.kind == 2 {
        state.replace("; ", ", ")
    } else {
        state.to_owned()
    };
    if details.is_empty() {
        return (verb.to_owned(), &r.name, state, "");
    }
    (
        format!("{verb} {}", r.name).trim().to_owned(),
        details,
        state,
        "",
    )
}

fn cover_req(url: &str, side: u32, scale: f32) -> Option<ImageReq> {
    let side = scaled(side, scale);
    (!url.is_empty()).then(|| ImageReq {
        url: url.to_owned(),
        key: ImageKey::Activity(crate::bridge::url_hash(url), side_key(side)),
        w: side,
        h: side,
    })
}

fn picture(c: &Controller, req: Option<ImageReq>, wanted: &mut Vec<ImageReq>) -> slint::Image {
    if !c.visible.get() {
        return slint::Image::default();
    }
    profile::cached_or_ask(c, req, wanted)
}

/// La tarjeta de `r`; `side`: lado de la carátula, 0 para no pedirla.
fn item(c: &Controller, r: &Rich, side: u32, wanted: &mut Vec<ImageReq>) -> RichItem {
    let (head, title, sub, note) = texts(r);
    let image = match side {
        0 => slint::Image::default(),
        _ => picture(c, cover_req(&r.image, side, c.scale()), wanted),
    };
    RichItem {
        kind: i32::from(r.kind),
        head: head.into(),
        title: super::extras::masked(c, &display_line(title)).into(),
        sub: super::extras::masked(c, &display_line(&sub)).into(),
        note: super::extras::masked(c, &display_line(note)).into(),
        timed: r.start_ms != 0,
        start: rel(r.start_ms),
        ends: r.start_ms != 0 && r.end_ms > r.start_ms,
        end: rel(r.end_ms),
        image,
    }
}

/// Lo nuestro: la pantalla y lo que se publica (nada en «Invisible»).
fn own(c: &Controller, side: u32, wanted: &mut Vec<ImageReq>) -> Vec<RichItem> {
    let mut out = Vec::new();
    if let Some(at) = STATE.with_borrow(|s| s.share) {
        out.push(RichItem {
            kind: SCREEN,
            head: t!("En directo").into(),
            title: t!("Compartiendo pantalla").into(),
            sub: c.window.get_voice_title(),
            timed: true,
            start: rel(at),
            ..RichItem::default()
        });
    }
    if lock(&c.store).my_status() != "invisible" {
        let list = dl_core::rich::from_published(&crate::activity::current());
        out.extend(list.iter().map(|r| item(c, r, side, wanted)));
    }
    out
}

/// Las tarjetas de la ficha abierta (`None`: se cerró).
pub(super) fn fill_card(c: &Controller, who: Option<(u64, &[Rich], u8)>) {
    let mut wanted = Vec::new();
    let me = lock(&c.store).me().id;
    let (items, platform) = match who {
        Some((id, _, platform)) if id == me => (own(c, CARD_SIDE, &mut wanted), platform),
        Some((_, rich, platform)) => (
            rich.iter()
                .map(|r| item(c, r, CARD_SIDE, &mut wanted))
                .collect(),
            platform,
        ),
        None => (Vec::new(), 0),
    };
    c.window
        .global::<Ui>()
        .set_card_platform(i32::from(platform));
    let model = STATE.with_borrow(|s| s.card.clone());
    sync_model(&model, items);
    c.request(wanted);
    clock(c);
}

/// La actividad propia, nuestro estado o «compartir pantalla» cambiaron.
/// Aplazado y agrupado: puede llegar con el estado de la ventana prestado.
pub(super) fn own_changed() {
    later();
}

fn later() {
    if !PENDING.replace(true) {
        Timer::single_shot(Duration::ZERO, || {
            PENDING.set(false);
            if let Some(c) = current() {
                refresh(&c);
            }
        });
    }
}

/// Tira propia, ficha propia abierta y «Activos ahora».
fn refresh(c: &Controller) {
    let sharing = c.video.borrow().screen;
    let model = STATE.with_borrow_mut(|s| {
        s.share = sharing.then(|| s.share.unwrap_or_else(now_ms));
        s.mine.clone()
    });
    let mut wanted = Vec::new();
    let items = own(c, STRIP_SIDE, &mut wanted);
    sync_model(&model, items);
    c.request(wanted);
    card::sync(c);
    refresh_active(c);
    clock(c);
}

/// Llegaron imágenes, o la ventana se escondió o volvió.
pub(super) fn images_changed(c: &Controller) {
    let shown = STATE.with_borrow(|s| s.mine.row_count() > 0);
    if shown || page_open(c) {
        later();
    }
    lily::refresh(c);
}

// -------------------------------------------------------------------- MD

/// Punto, aparato y segunda línea de un MD.
fn dress(s: &Store, row: &mut ChannelItem) {
    let Some(dm) = row.id.parse().ok().and_then(|id| s.dm(id)) else {
        return;
    };
    if dm.kind != ChannelKind::Dm {
        row.detail = tf!("{} miembros", dm.recipients().len() + 1).into();
        return;
    }
    if let Some(name) = dm
        .recipients()
        .first()
        .and_then(|u| super::social::alias(s, u.id))
    {
        row.name = name.into();
    }
    let peer = dm.dm_avatar().and_then(|(user, _)| s.peer(*user));
    let Some(p) = peer.or_else(|| s.peer(dm.recipients().first()?.id)) else {
        return;
    };
    row.status = dot(p.status).into();
    row.platform = i32::from(p.platform);
    row.detail = display_line(&p.line).into();
}

/// El punto de estado: Discord pinta «desconectado» como «invisible».
fn dot(status: &'static str) -> &'static str {
    match status {
        "offline" => "invisible",
        s => s,
    }
}

pub(super) fn dress_dms(s: &Store, rows: &mut [ChannelItem]) {
    rows.iter_mut().for_each(|r| dress(s, r));
}

/// Cambió el estado de alguien de fuera de los servidores.
pub(super) fn presences_changed(c: &Controller) {
    if c.state.borrow().selection == Some(Selection::Dms) {
        let s = lock(&c.store);
        for i in 0..c.channels.row_count() {
            let Some(old) = c.channels.row_data(i) else {
                continue;
            };
            let mut row = ChannelItem {
                status: SharedString::new(),
                detail: SharedString::new(),
                platform: 0,
                ..old.clone()
            };
            dress(&s, &mut row);
            if row != old {
                c.channels.set_row_data(i, row);
            }
        }
    }
    if page_open(c) || card::is_open(c) {
        later();
    }
    lily::refresh(c);
}

/// Alguien escribe en un MD: se dice en su fila de la lista.
pub(super) fn typing(c: &Controller, channel: u64) {
    if lock(&c.store).dm(channel).is_none() {
        return;
    }
    c.window
        .global::<Ui>()
        .set_typing_dm(channel.to_string().into());
    TYPING.with(|t| {
        t.start(TimerMode::SingleShot, TYPING_INTERVAL, || {
            if let Some(c) = current() {
                c.window.global::<Ui>().set_typing_dm(SharedString::new());
            }
        });
    });
}

/// Un mensaje en ese canal: ya no escribe.
pub(super) fn wrote(c: &Controller, channel: u64) {
    let g = c.window.global::<Ui>();
    if g.get_typing_dm() == channel.to_string() {
        g.set_typing_dm(SharedString::new());
    }
}

// ---------------------------------------------------------- activos ahora

/// Alto de una fila en px (el de `ActiveNow`).
const ROW: f32 = 76.0;

fn page_open(c: &Controller) -> bool {
    c.window.global::<FriendsOps>().get_open()
}

/// Todos los conectados, con las actividades antes de los estados simples.
fn active(s: &Store) -> Vec<&Relation> {
    let online = |r: &Relation| {
        let p = s.peer(r.id).filter(|p| p.status != "offline");
        p.is_some()
    };
    let all = s.relations().all().iter();
    let mut out: Vec<_> = all
        .filter(|r| r.kind == RelKind::Friend && online(r))
        .collect();
    out.sort_by_cached_key(|r| {
        let quiet = s.peer(r.id).is_none_or(|p| p.rich.is_none());
        let name = super::social::alias(s, r.id).unwrap_or_else(|| r.name().to_owned());
        (quiet, name.to_lowercase())
    });
    out
}

/// ¿Asoma la fila `i` en `view` (desde, alto)?
fn in_view(i: usize, view: (f32, f32)) -> bool {
    let top = i as f32 * ROW;
    top + ROW > view.0 && top < view.0 + view.1
}

fn refresh_active(c: &Controller) {
    let (model, view) = STATE.with_borrow(|s| (s.friends.clone(), s.view));
    if !(page_open(c) && c.visible.get()) {
        // Cerrada no guarda filas ni imágenes.
        if model.row_count() > 0 {
            model.set_vec(Vec::new());
        }
        STATE.with_borrow_mut(|s| s.view = (0.0, 0.0));
        return;
    }
    let scale = c.scale();
    let mut wanted = Vec::new();
    let items = {
        let s = lock(&c.store);
        let rows = active(&s).into_iter().enumerate();
        rows.filter_map(|(i, f)| {
            let seen = in_view(i, view);
            let p = s.peer(f.id)?;
            let activities = p.rich.as_deref().unwrap_or_default();
            let game = activities.iter().find(|r| r.kind == 0);
            let rich = match game.or_else(|| activities.first()) {
                Some(r) => item(c, r, if seen { PAGE_SIDE } else { 0 }, &mut wanted),
                None => RichItem {
                    head: super::social::status_label(p.status).into(),
                    sub: super::extras::masked(c, &display_line(&p.line)).into(),
                    ..Default::default()
                },
            };
            let name = super::social::alias(&s, f.id).unwrap_or_else(|| display_line(f.name()));
            let name = super::extras::masked(c, &name);
            let hash = f.avatar().filter(|_| seen);
            let avatar =
                hash.and_then(|h| voice_avatar_req(f.id, &h, super::visual::list(AVATAR), scale));
            Some(FriendItem {
                id: f.id.to_string().into(),
                status: dot(p.status).into(),
                platform: i32::from(p.platform),
                avatar: picture(c, avatar, &mut wanted),
                initials: initials(&name).into(),
                name: name.into(),
                rich,
            })
        })
        .collect()
    };
    sync_model(&model, items);
    c.request(wanted);
}

// ---------------------------------------------------------------- app mock

/// Acciones de la app falsa, sin clics.
#[cfg(feature = "mock")]
#[derive(Debug, Clone, Copy)]
#[allow(dead_code)] // solo la app falsa
pub enum RichScript {
    Me,
}

#[cfg(feature = "mock")]
#[allow(dead_code)] // solo la app falsa
pub fn rich_script(action: RichScript) {
    if let Some(c) = current() {
        match action {
            RichScript::Me => card::open_me(&c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn rich(kind: u8, name: &str, details: &str, state: &str) -> Rich {
        Rich {
            kind,
            name: name.into(),
            details: details.into(),
            state: state.into(),
            start_ms: 0,
            end_ms: 0,
            image: "".into(),
            party: "".into(),
        }
    }

    #[test]
    fn card_texts_read_like_discord() {
        let song = rich(2, "Spotify", "Canción", "Uno; Dos");
        let (head, title, sub, note) = texts(&song);
        assert_eq!(
            (head.as_str(), title, sub.as_str(), note),
            ("Escuchando Spotify", "Canción", "Uno, Dos", "")
        );
        let game = rich(0, "Tetris", "Nivel 3", "En grupo");
        let (head, title, sub, note) = texts(&game);
        assert_eq!(
            (head.as_str(), title, sub.as_str(), note),
            ("Jugando a", "Tetris", "Nivel 3", "En grupo")
        );
        let video = rich(3, "YouTube", "", "");
        let (head, title, _, _) = texts(&video);
        assert_eq!((head.as_str(), title), ("Viendo", "YouTube"));
    }

    fn store() -> Store {
        let ready = json!({
            "user": {"id": "1", "username": "yo"}, "session_id": "s",
            "resume_gateway_url": "wss://x",
            "relationships": [
                {"id": "2", "type": 1}, {"id": "3", "type": 1},
                {"id": "4", "type": 1}, {"id": "5", "type": 1}],
            "users": [
                {"id": "2", "username": "zoe"}, {"id": "3", "username": "Ana"},
                {"id": "4", "username": "cris"}, {"id": "5", "username": "bea"}],
            "private_channels": [
                {"id": "20", "type": 1, "recipient_ids": ["2"]},
                {"id": "21", "type": 3, "recipient_ids": ["2", "3"]}]
        });
        let mut s = Store::new();
        let raw = |v: &serde_json::Value| serde_json::value::to_raw_value(v).unwrap();
        s.apply_ready(&raw(&ready)).unwrap();
        let sup = json!({"guilds": [], "merged_presences": {"friends": [
            {"user_id": "2", "status": "idle", "client_status": {"mobile": "idle"},
             "activities": [{"type": 0, "name": "Tetris"}]},
            {"user_id": "3", "status": "online", "activities": []},
            {"user_id": "4", "status": "offline", "activities": []}]}});
        s.apply_dispatch("READY_SUPPLEMENTAL", &raw(&sup)).unwrap();
        s
    }

    #[test]
    fn active_friends_then_other_online_friends() {
        let mut s = store();
        let ids = |s: &Store| active(s).iter().map(|r| r.id).collect::<Vec<_>>();
        assert_eq!(ids(&s), [2, 3]);
        let raw = |v: serde_json::Value| serde_json::value::to_raw_value(&v).unwrap();
        let on = json!({"user": {"id": "3"}, "status": "online",
            "activities": [{"type": 2, "name": "Spotify"}]});
        s.apply_dispatch("PRESENCE_UPDATE", &raw(on)).unwrap();
        assert_eq!(ids(&s), [3, 2], "por nombre");
        // Quien deja de ser amigo ya no sale.
        let gone = json!({"id": "3", "type": 1});
        s.apply_dispatch("RELATIONSHIP_REMOVE", &raw(gone)).unwrap();
        assert_eq!(ids(&s), [2]);
    }

    #[test]
    fn only_rows_in_view_load_pictures() {
        assert!(!in_view(0, (0.0, 0.0)));
        let seen = |view| [0, 1, 2].map(|i| in_view(i, view));
        assert_eq!(seen((0.0, 100.0)), [true, true, false]);
        assert_eq!(seen((80.0, 80.0)), [false, true, true]);
    }

    #[test]
    fn dm_rows_tell_what_the_other_does() {
        let s = store();
        let row = |id: &str| {
            let mut r = ChannelItem {
                id: id.into(),
                ..ChannelItem::default()
            };
            dress(&s, &mut r);
            (r.status.to_string(), r.platform, r.detail.to_string())
        };
        assert_eq!(row("20"), ("idle".into(), 2, "Jugando a Tetris".into()));
        assert_eq!(row("21"), (String::new(), 0, "3 miembros".into()));
        assert_eq!(row("99"), (String::new(), 0, String::new()));
    }
}
