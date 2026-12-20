//! Tarjetas de invitación bajo un mensaje. Las filas dicen qué invitaciones
//! llevan ([`dress`]); al verse en pantalla se pide su vista previa, de una
//! en una y una sola vez por código.
//!
//! Memoria: como mucho [`MAX_CARDS`] fichas (texto, unos cientos de bytes
//! cada una), que se sueltan al cambiar de canal. Las imágenes van por la
//! caché de siempre.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use dl_core::cdn;
use dl_core::guild_ops::{self as ops, InvitePreview};
use dl_core::invite_card::{CardKind, InviteCard, InviteLink, find_links};
use dl_core::store::Store;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use super::{
    Controller, IMAGE_HEADROOM, ImageLookup, ImageReq, RowData, civil, current, format_time,
    image_of, initials, lock, now_ms, scaled, servers, side_key, slint_color, snowflake_ms,
};
use crate::bridge::{ImageKey, ServerOp, ServerReply, UiCommand, UiUpdate, url_hash};
use crate::{InviteItem, Invites};

/// Tarjetas por mensaje.
const PER_MESSAGE: usize = 3;
const MAX_CARDS: usize = 32;
/// Una petición sin respuesta tras esto ya no frena a las demás.
const LOST: Duration = Duration::from_secs(30);
const RETRY: Duration = Duration::from_secs(1);
/// Índice de las imágenes de la tarjeta en `ImageKey::EmbedThumb` (los
/// embeds usan del 0 al 101).
const IMAGE_INDEX: u8 = 200;

const BANNER: (u32, u32) = (300, 169);
const ICON: u32 = 64;
const BADGE: u32 = 16;

#[derive(Debug, Clone)]
enum Look {
    Waiting,
    Asked,
    Ready(Rc<InviteCard>),
    Gone,
    Failed,
}

#[derive(Default)]
struct State {
    cards: Vec<(InviteLink, Look)>,
    /// La petición en curso, también si su canal ya se cerró.
    asking: Option<(InviteLink, Instant)>,
    /// Código al que se está entrando.
    joining: Option<String>,
}

impl State {
    fn look(&self, link: &InviteLink) -> Option<&Look> {
        self.cards.iter().find(|c| c.0 == *link).map(|c| &c.1)
    }

    /// Una tarjeta en pantalla: la apunta si es nueva.
    fn want(&mut self, link: &InviteLink) {
        if self.look(link).is_none() {
            if self.cards.len() >= MAX_CARDS {
                self.cards.remove(0);
            }
            self.cards.push((link.clone(), Look::Waiting));
        }
    }

    /// La siguiente que se puede pedir: la última vista, si no hay otra en
    /// curso.
    fn next(&mut self, now: Instant) -> Option<InviteLink> {
        if self
            .asking
            .as_ref()
            .is_some_and(|(_, at)| now.saturating_duration_since(*at) < LOST)
        {
            return None;
        }
        let (link, look) = self
            .cards
            .iter_mut()
            .rev()
            .find(|c| matches!(c.1, Look::Waiting))?;
        *look = Look::Asked;
        self.asking = Some((link.clone(), now));
        Some(link.clone())
    }

    /// Llegó la respuesta. `true` si cambia algo en el canal abierto.
    fn answer(&mut self, link: &InviteLink, card: Result<Option<InviteCard>, ()>) -> bool {
        if self.asking.as_ref().is_some_and(|a| a.0 == *link) {
            self.asking = None;
        }
        let Some((_, look)) = self.cards.iter_mut().find(|c| c.0 == *link) else {
            return false;
        };
        *look = match card {
            Ok(Some(card)) => Look::Ready(Rc::new(card)),
            Ok(None) => Look::Gone,
            Err(()) => Look::Failed,
        };
        true
    }
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

/// Lo que enseña una tarjeta.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct InviteData {
    pub link: InviteLink,
    /// 0 cargando, 1 lista, 2 no válida, 3 no se pudo cargar.
    pub phase: u8,
    /// 0 servidor, 1 grupo, 2 amistad.
    pub kind: u8,
    pub name: String,
    pub tag: String,
    pub verified: bool,
    pub partnered: bool,
    pub online: String,
    pub members: String,
    pub founded: String,
    pub about: String,
    pub traits: Vec<String>,
    pub event: String,
    pub event_info: String,
    pub color: Option<u32>,
    pub banner: Option<ImageReq>,
    pub icon: Option<ImageReq>,
    pub badge: Option<ImageReq>,
    pub inside: bool,
    pub joining: bool,
}

/// «5747», «12.345»: con punto solo a partir de cinco cifras.
fn number(n: u64) -> String {
    if n < 10_000 {
        n.to_string()
    } else {
        ops::thousands(n)
    }
}

const MONTHS: [&str; 12] = [
    "ene", "feb", "mar", "abr", "may", "jun", "jul", "ago", "sept", "oct", "nov", "dic",
];

/// «Est. sept 2026», de la fecha que lleva el id del servidor.
fn founded(guild: u64, offset_min: i32) -> String {
    let local = snowflake_ms(guild) as i64 + i64::from(offset_min) * 60_000;
    let (year, month, _) = civil(local.div_euclid(86_400_000));
    let month = t!(MONTHS[(month as usize).saturating_sub(1).min(11)]);
    tf!("Est. {} {}", month, year)
}

fn picture(message: u64, url: String, w: u32, h: u32) -> ImageReq {
    ImageReq {
        key: ImageKey::EmbedThumb(
            message,
            IMAGE_INDEX,
            url_hash(&url),
            side_key(w),
            side_key(h),
        ),
        url,
        w,
        h,
    }
}

/// Dónde y cuándo se dibuja.
struct View {
    message: u64,
    scale: f32,
    offset_min: i32,
    now: u64,
}

impl InviteData {
    fn empty(link: InviteLink, phase: u8) -> Self {
        InviteData {
            link,
            phase,
            kind: 0,
            name: String::new(),
            tag: String::new(),
            verified: false,
            partnered: false,
            online: String::new(),
            members: String::new(),
            founded: String::new(),
            about: String::new(),
            traits: Vec::new(),
            event: String::new(),
            event_info: String::new(),
            color: None,
            banner: None,
            icon: None,
            badge: None,
            inside: false,
            joining: false,
        }
    }

    fn ready(link: InviteLink, c: &InviteCard, store: &Store, v: &View) -> Self {
        let mut d = InviteData::empty(link, 1);
        let icon_side = scaled(ICON, v.scale);
        let badge_side = scaled(BADGE, v.scale);
        let shot = |url: String, w, h| picture(v.message, url, w, h);
        d.name.clone_from(&c.name);
        d.about = c.description.clone().unwrap_or_default();
        d.online = c
            .online
            .map(|n| tf!("{} en línea", number(n)))
            .unwrap_or_default();
        d.members = match c.members {
            Some(1) => t!("1 miembro").into(),
            Some(n) => tf!("{} miembros", number(n)),
            None => String::new(),
        };
        match (c.kind, c.id) {
            (CardKind::Guild, Some(id)) => {
                d.tag = c.tag.clone().unwrap_or_default();
                d.verified = c.verified;
                d.partnered = c.partnered && !c.verified;
                d.founded = founded(id, v.offset_min);
                d.traits.clone_from(&c.traits);
                d.color = c.color;
                d.inside = store.guilds().iter().any(|g| g.id == id);
                d.banner = c
                    .banner
                    .as_deref()
                    .and_then(|h| cdn::guild_banner(id, h, 512))
                    .map(|u| shot(u, BANNER.0, BANNER.1));
                d.icon = c
                    .icon
                    .as_deref()
                    .and_then(|h| cdn::guild_icon(id, h, icon_side))
                    .map(|u| shot(u, icon_side, icon_side));
                d.badge = c
                    .badge
                    .as_deref()
                    .and_then(|h| cdn::guild_tag_badge(id, h, badge_side))
                    .map(|u| shot(u, badge_side, badge_side));
                if let Some(e) = &c.event {
                    d.event.clone_from(&e.name);
                    let when = e
                        .start_ms
                        .map(|ms| format_time(ms, v.now, v.offset_min, false));
                    d.event_info = when
                        .into_iter()
                        .chain(e.place.clone())
                        .collect::<Vec<_>>()
                        .join(" · ");
                }
            }
            (CardKind::Friend, _) => d.kind = 2,
            (_, id) => {
                d.kind = 1;
                if d.name.is_empty() {
                    d.name = t!("Grupo sin nombre").into();
                }
                d.inside = id.is_some_and(|id| store.dm(id).is_some());
                d.icon = id
                    .zip(c.icon.as_deref())
                    .and_then(|(id, h)| cdn::group_icon(id, h, icon_side))
                    .map(|u| shot(u, icon_side, icon_side));
            }
        }
        d
    }

    pub fn images(&self) -> impl Iterator<Item = &ImageReq> {
        self.banner.iter().chain(&self.icon).chain(&self.badge)
    }

    pub fn item(&self, img: ImageLookup) -> InviteItem {
        let traits: Vec<SharedString> = self.traits.iter().map(Into::into).collect();
        InviteItem {
            key: key_of(&self.link),
            phase: self.phase.into(),
            kind: self.kind.into(),
            name: self.name.as_str().into(),
            initials: initials(&self.name).into(),
            tag: self.tag.as_str().into(),
            verified: self.verified,
            partnered: self.partnered,
            online: self.online.as_str().into(),
            members: self.members.as_str().into(),
            founded: self.founded.as_str().into(),
            about: self.about.as_str().into(),
            traits: if traits.is_empty() {
                ModelRc::default()
            } else {
                ModelRc::new(VecModel::from(traits))
            },
            event: self.event.as_str().into(),
            event_info: self.event_info.as_str().into(),
            has_color: self.color.is_some(),
            color: slint_color(self.color.unwrap_or(0)),
            banner: image_of(self.banner.as_ref(), img),
            icon: image_of(self.icon.as_ref(), img),
            badge: image_of(self.badge.as_ref(), img),
            inside: self.inside,
            joining: self.joining,
        }
    }
}

/// Lo que identifica la tarjeta en un clic.
fn key_of(link: &InviteLink) -> SharedString {
    match link.event {
        Some(e) => slint::format!("{}?{e}", link.code),
        None => link.code.as_str().into(),
    }
}

/// Invitaciones que se leen en el texto de la fila. Un spoiler, un bloque de
/// código o un dato tapado por el modo streamer no las enseña.
fn links_of(r: &RowData) -> Vec<InviteLink> {
    let mut out = Vec::new();
    if r.pending || r.failed {
        return out;
    }
    for (kind, text) in &r.spans {
        if matches!(*kind, "text" | "bold" | "italic" | "link") {
            find_links(text, PER_MESSAGE, &mut out);
        }
    }
    out
}

/// Pone en cada fila sus tarjetas, con lo que ya se sabe de ellas. Va
/// después de tapar lo privado y a las personas bloqueadas.
pub(super) fn dress(c: &Controller, rows: &mut [RowData]) {
    let store = lock(&c.store);
    let (scale, now) = (c.scale(), now_ms());
    STATE.with_borrow(|s| {
        for r in rows {
            let v = View {
                message: r.id.parse().unwrap_or(0),
                scale,
                offset_min: c.offset_min,
                now,
            };
            r.invites = links_of(r)
                .into_iter()
                .map(|link| {
                    let joining = s.joining.as_deref() == Some(link.code.as_str());
                    let mut d = match s.look(&link) {
                        None | Some(Look::Waiting | Look::Asked) => InviteData::empty(link, 0),
                        Some(Look::Ready(c)) => InviteData::ready(link, c, &store, &v),
                        Some(Look::Gone) => InviteData::empty(link, 2),
                        Some(Look::Failed) => InviteData::empty(link, 3),
                    };
                    d.joining = joining;
                    d
                })
                .collect();
        }
    });
}

/// Estas filas están en pantalla: se piden las tarjetas que falten.
pub(super) fn rows_shown(c: &Controller, ids: &[String]) {
    let mut any = false;
    for r in &c.state.borrow().data {
        if !r.invites.is_empty() && ids.contains(&r.id) {
            any = true;
            STATE.with_borrow_mut(|s| r.invites.iter().for_each(|i| s.want(&i.link)));
        }
    }
    if any {
        pump(c);
    }
}

fn pump(c: &Controller) {
    if !c.visible.get() {
        return;
    }
    if c.commands.capacity() <= IMAGE_HEADROOM {
        if STATE.with_borrow(|s| s.cards.iter().any(|c| matches!(c.1, Look::Waiting))) {
            slint::Timer::single_shot(RETRY, || {
                if let Some(c) = current() {
                    pump(&c);
                }
            });
        }
        return;
    }
    if let Some(link) = STATE.with_borrow_mut(|s| s.next(Instant::now())) {
        c.command(UiCommand::Server(ServerOp::Card(link)));
    }
}

/// Otro canal: las fichas del anterior se sueltan.
pub(super) fn conversation_changed() {
    STATE.with_borrow_mut(|s| {
        s.cards = Vec::new();
        s.joining = None;
    });
}

/// `true`: la respuesta era de una tarjeta.
pub(super) fn on_update(c: &Controller, u: &UiUpdate) -> bool {
    match u {
        UiUpdate::Server(ServerReply::Card { link, card }) => {
            let card = match card {
                Ok(card) => Ok(card.as_deref().cloned()),
                Err(()) => Err(()),
            };
            if STATE.with_borrow_mut(|s| s.answer(link, card)) {
                c.refresh_messages();
            }
            pump(c);
            true
        }
        UiUpdate::Server(
            ServerReply::Joined(_) | ServerReply::Captcha(_) | ServerReply::Failed(_),
        ) => {
            if STATE.with_borrow_mut(|s| s.joining.take()).is_some() {
                c.refresh_messages();
            }
            false
        }
        // Se entró o se salió de un servidor: cambia el botón.
        UiUpdate::Guilds => {
            if STATE.with_borrow(|s| !s.cards.is_empty()) {
                c.refresh_messages();
            }
            false
        }
        _ => false,
    }
}

pub(super) fn connect(ctrl: &Rc<Controller>) {
    STATE.with_borrow_mut(|s| *s = State::default());
    let weak = Rc::downgrade(ctrl);
    ctrl.window.global::<Invites>().on_press(move |key| {
        if let Some(c) = weak.upgrade() {
            press(&c, &key);
        }
    });
}

/// El botón de una tarjeta: lo que hace depende de cómo está.
fn press(c: &Controller, key: &str) {
    let found = STATE.with_borrow(|s| s.cards.iter().find(|c| key_of(&c.0) == key).cloned());
    let Some((link, look)) = found else {
        return;
    };
    match look {
        Look::Failed => {
            STATE.with_borrow_mut(|s| {
                s.cards.retain(|c| c.0 != link);
                s.want(&link);
            });
            c.refresh_messages();
            pump(c);
        }
        Look::Ready(card) => enter(c, &link, &card),
        Look::Waiting | Look::Asked | Look::Gone => {}
    }
}

fn enter(c: &Controller, link: &InviteLink, card: &InviteCard) {
    let inside = {
        let s = lock(&c.store);
        card.id.filter(|&id| match card.kind {
            CardKind::Guild => s.guilds().iter().any(|g| g.id == id),
            CardKind::Group => s.dm(id).is_some(),
            CardKind::Friend => false,
        })
    };
    match (card.kind, inside) {
        (CardKind::Guild, Some(id)) => servers::open_when_listed(id),
        (CardKind::Group, Some(id)) => super::show_channel(id),
        // Aceptar una amistad se hace en Discord.
        (CardKind::Friend, _) => crate::system::open_url(&ops::invite_url(&link.code)),
        _ => {
            if STATE.with_borrow(|s| s.joining.is_some()) {
                return;
            }
            let sent = servers::join_from_card(
                c,
                InvitePreview {
                    code: link.code.clone(),
                    guild_id: card.id.filter(|_| card.kind == CardKind::Guild),
                    name: card.name.clone(),
                    icon: card.icon.clone(),
                    members: card.members,
                    online: card.online,
                },
            );
            if sent {
                STATE.with_borrow_mut(|s| s.joining = Some(link.code.clone()));
                c.refresh_messages();
            }
        }
    }
}

/// Guion de la app falsa: el botón de la tarjeta con este código.
#[cfg(feature = "mock")]
#[allow(dead_code)] // solo la app falsa
pub fn invite_script(code: &str) {
    if let Some(c) = current() {
        press(&c, code);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dl_core::invite_card::parse;

    fn link(code: &str) -> InviteLink {
        InviteLink {
            code: code.into(),
            event: None,
        }
    }

    fn card() -> InviteCard {
        parse(
            br#"{"code":"a1","type":0,"approximate_member_count":12345,"approximate_presence_count":515,
            "guild":{"id":"1420070400000000000","name":"Faro Azul","icon":"aa","banner":"bb","features":["PARTNERED"]},
            "profile":{"tag":"FARO","badge_hash":"cc"}}"#,
        )
        .unwrap()
    }

    #[test]
    fn one_request_at_a_time_and_once_per_code() {
        let now = Instant::now();
        let mut s = State::default();
        for code in ["a1", "b2", "a1"] {
            s.want(&link(code));
        }
        assert_eq!(s.cards.len(), 2);
        let first = s.next(now).unwrap();
        assert_eq!(first, link("b2"), "la última que se vio");
        assert_eq!(s.next(now), None, "una en curso");
        assert!(s.answer(&first, Ok(None)));
        assert_eq!(s.next(now), Some(link("a1")));
        assert!(s.answer(&link("a1"), Err(())));
        assert_eq!(s.next(now), None, "ninguna se repite sola");
        assert!(matches!(s.look(&link("b2")), Some(Look::Gone)));
        assert!(matches!(s.look(&link("a1")), Some(Look::Failed)));
    }

    #[test]
    fn a_lost_or_late_answer_does_not_block() {
        let now = Instant::now();
        let mut s = State::default();
        s.want(&link("a1"));
        let old = s.next(now).unwrap();
        // Cambio de canal con la petición en curso.
        s.cards.clear();
        s.want(&link("b2"));
        assert_eq!(s.next(now), None);
        assert!(!s.answer(&old, Ok(Some(card()))));
        assert_eq!(s.next(now), Some(link("b2")));
        s.want(&link("c3"));
        assert_eq!(s.next(now + LOST), Some(link("c3")));
    }

    #[test]
    fn the_cards_kept_are_bounded() {
        let mut s = State::default();
        for i in 0..MAX_CARDS * 3 {
            s.want(&link(&format!("cod{i}")));
        }
        assert_eq!(s.cards.len(), MAX_CARDS);
        assert!(
            s.look(&link(&format!("cod{}", MAX_CARDS * 3 - 1)))
                .is_some()
        );
    }

    #[test]
    fn what_a_server_card_shows() {
        let v = View {
            message: 9,
            scale: 1.0,
            offset_min: 0,
            now: 0,
        };
        let d = InviteData::ready(link("a1"), &card(), &Store::new(), &v);
        assert_eq!((d.phase, d.kind, d.name.as_str()), (1, 0, "Faro Azul"));
        assert_eq!(
            (d.online.as_str(), d.members.as_str()),
            ("515 en línea", "12.345 miembros")
        );
        let month = MONTHS.iter().any(|m| {
            d.founded == format!("Est. {m} 2025") || d.founded == format!("Est. {m} 2026")
        });
        assert!(month, "{}", d.founded);
        assert!(d.partnered && !d.verified && !d.inside && !d.joining);
        assert!(d.about.is_empty() && d.event.is_empty());
        let urls: Vec<&str> = d.images().map(|i| i.url.as_str()).collect();
        assert_eq!(urls.len(), 3);
        assert!(urls.iter().all(|u| cdn::allowed(u)));
        // Tres imágenes distintas del mismo mensaje.
        let keys: std::collections::HashSet<_> = d.images().map(|i| &i.key).collect();
        assert_eq!(keys.len(), 3);
        assert_eq!(number(5747), "5747");
    }

    #[test]
    fn the_founding_month_comes_from_the_id() {
        // 2021-03-15 12:00 UTC.
        let id = (1_615_809_600_000u64 - 1_420_070_400_000) << 22;
        assert_eq!(founded(id, 0), "Est. mar 2021");
    }
}
