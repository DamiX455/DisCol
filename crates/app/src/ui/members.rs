//! Lista de miembros (panel derecho plegable, como Discord).
//!
//! En un canal de servidor la lista es la de Discord (op 37 con el canal;
//! la Store guarda solo la del canal abierto). En un MD o un grupo son sus
//! participantes, con el estado que se conozca. Con el panel cerrado no se
//! sigue ninguna lista ni se guardan filas (RAM), y solo se piden los
//! avatares de las filas a la vista.

use super::*;
use crate::MemberRow;
use dl_core::member_list::{Group, ListMember, MemberList, Row, ranges_for};
use dl_core::rich::{Presence, Rich, Riches};

/// Avatar de cada fila.
const ROW_AVATAR: u32 = 32;
/// Filas por encima y por debajo de la vista que ya llevan avatar.
const AVATAR_MARGIN: usize = 8;

/// De dónde sale la lista de la conversación abierta.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Context {
    /// Canal de servidor (un hilo usa la lista de su canal).
    Guild { guild: u64, channel: u64 },
    /// MD o grupo.
    Private(u64),
}

pub fn context_of(store: &Store, open: Option<u64>) -> Option<Context> {
    let ch = open?;
    let r = store.channel_ref(ch)?;
    match (r.guild, r.kind) {
        (None, _) => Some(Context::Private(ch)),
        (Some(guild), ChannelKind::Thread) => store.thread(ch).map(|t| Context::Guild {
            guild,
            channel: t.parent_id,
        }),
        (Some(guild), ChannelKind::Text | ChannelKind::Announcement) => {
            Some(Context::Guild { guild, channel: ch })
        }
        _ => None,
    }
}

/// Una fila ya resuelta, sin imágenes.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub kind: &'static str,
    pub id: u64,
    pub name: String,
    pub username: String,
    pub detail: String,
    /// Juego o música, para la tarjeta.
    pub rich: Riches,
    pub platform: u8,
    /// "" si no se sabe.
    pub status: &'static str,
    pub color: Option<u32>,
    pub avatar: Option<CompactString>,
    pub bot: bool,
}

impl Entry {
    fn group(name: String) -> Self {
        Self {
            kind: "group",
            id: 0,
            name,
            username: String::new(),
            detail: String::new(),
            rich: None,
            platform: 0,
            status: "",
            color: None,
            avatar: None,
            bot: false,
        }
    }

    fn loading() -> Self {
        Self {
            kind: "loading",
            ..Self::group(String::new())
        }
    }

    fn member(m: &ListMember) -> Self {
        Self {
            kind: "member",
            id: m.id,
            name: display_line(&m.name),
            username: display_line(&m.username),
            detail: display_line(&m.activity),
            rich: m.rich.clone(),
            platform: m.platform,
            status: m.status,
            color: m.color,
            avatar: m.avatar.clone(),
            bot: m.bot,
        }
    }

    /// Alguien de un MD o un amigo, con su estado si se conoce.
    pub(super) fn person(
        id: u64,
        name: &str,
        username: &str,
        avatar: Option<CompactString>,
        p: Option<&Presence>,
    ) -> Self {
        Self {
            kind: "member",
            id,
            username: display_line(username),
            detail: p.map(|p| display_line(&p.line)).unwrap_or_default(),
            rich: p.and_then(|p| p.rich.clone()),
            platform: p.map_or(0, |p| p.platform),
            status: p.map_or("", |p| p.status),
            avatar,
            ..Self::group(display_line(name))
        }
    }

    pub(super) fn me(store: &Store) -> Self {
        let me = store.me();
        let (text, emoji) = super::profile::shown_custom(store.my_custom_status(), now_ms());
        let detail = [emoji, text].into_iter().filter(|p| !p.is_empty());
        let rich = dl_core::rich::from_published(&crate::activity::current());
        Self {
            detail: detail.collect::<Vec<_>>().join(" "),
            status: match store.my_status() {
                "invisible" => "offline",
                s => s,
            },
            // En «Invisible» no se publica nada.
            rich: (!rich.is_empty() && store.my_status() != "invisible").then(|| rich.into()),
            platform: dl_core::rich::DESKTOP,
            ..Self::person(
                me.id,
                me.display_name(),
                &me.username,
                me.avatar.clone(),
                None,
            )
        }
    }

    /// El dibujo de lo que hace: 0 nada, 1 + `Rich::kind`.
    fn playing(&self) -> i32 {
        self.rich
            .as_ref()
            .and_then(|r| r.first())
            .map_or(0, |r| 1 + i32::from(r.kind))
    }
}

/// Alguien de quien se sabe por los MD o por los amigos.
pub(super) fn person(store: &Store, id: u64) -> Option<Entry> {
    if id == store.me().id {
        return Some(Entry::me(store));
    }
    let p = store.peer(id);
    if let Some(r) = store.relations().get(id) {
        return Some(Entry::person(id, r.name(), &r.username, r.avatar(), p));
    }
    let mut people = store.dms().iter().flat_map(|d| d.recipients());
    let u = people.find(|u| u.id == id)?;
    Some(Entry::person(
        id,
        u.display_name(),
        &u.username,
        u.avatar.clone(),
        p,
    ))
}

fn group_label(store: &Store, guild: u64, group: Group, count: u32) -> String {
    let name = match group {
        Group::Online => t!("En línea").to_owned(),
        Group::Offline => t!("Desconectado").to_owned(),
        Group::Role(id) => store
            .role_meta(guild, id)
            .map(|m| display_line(&m.name))
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| t!("Rol").to_owned()),
    };
    format!("{} — {count}", name.to_uppercase())
}

/// Las filas de la lista de un canal de servidor.
pub fn guild_entries(store: &Store, list: &MemberList) -> Vec<Entry> {
    list.rows
        .iter()
        .map(|r| match r {
            Row::Group { group, count } => {
                Entry::group(group_label(store, list.guild, *group, *count))
            }
            Row::Member(m) => Entry::member(m),
            Row::Loading => Entry::loading(),
        })
        .collect()
}

/// Las filas de un MD o un grupo (sin cabecera): uno mismo y los demás participantes,
/// con su estado si se conoce.
pub fn private_entries(store: &Store, ch: u64) -> Vec<Entry> {
    let Some(dm) = store.dm(ch) else {
        return Vec::new();
    };
    let me = store.me().id;
    let mut people = vec![Entry::me(store)];
    for u in dm.recipients().iter().filter(|u| u.id != me) {
        people.push(Entry::person(
            u.id,
            u.display_name(),
            &u.username,
            u.avatar.clone(),
            store.peer(u.id),
        ));
    }
    // El título del panel ya cuenta a la gente: sin cabecera de grupo.
    people
}

/// Título del panel.
pub fn title(count: Option<u32>) -> String {
    match count {
        Some(n) if n > 0 => tf!("Miembros — {}", n),
        _ => t!("Miembros").to_owned(),
    }
}

/// Las filas `first..=last` más un margen: las que llevan avatar.
pub fn avatar_window(view: (usize, usize), len: usize) -> std::ops::Range<usize> {
    let start = view.0.saturating_sub(AVATAR_MARGIN);
    let end = view.1.saturating_add(AVATAR_MARGIN + 1).min(len);
    start.min(end)..end
}

#[derive(Default)]
pub(super) struct MembersState {
    open: bool,
    context: Option<Context>,
    /// Se le pidió a Discord una lista (para soltarla al cerrar).
    watching: bool,
    entries: Vec<Entry>,
    /// Filas a la vista (primera, última).
    view: (usize, usize),
    /// Última fila con la que se pidieron tramos.
    asked: u32,
}

pub(super) fn connect(ctrl: &Rc<Controller>) {
    let w = &ctrl.window;
    let weak = Rc::downgrade(ctrl);
    let with = move |f: &dyn Fn(&Controller)| {
        if let Some(c) = weak.upgrade() {
            f(&c);
        }
    };
    let on = with.clone();
    w.on_toggle_members(move || on(&toggle));
    let on = with.clone();
    w.on_members_scrolled(move |first, last| {
        on(&|c| scrolled(c, first.max(0) as usize, last.max(0) as usize))
    });
    let on = with;
    w.on_member_clicked(move |i| on(&|c| clicked(c, i.max(0) as usize)));
}

fn toggle(c: &Controller) {
    let open = {
        let mut st = c.members.borrow_mut();
        st.open = !st.open;
        st.open
    };
    c.window.set_members_open(open);
    if !open {
        card::close(c);
    }
    sync_subscription(c);
    refresh(c);
}

/// La conversación abierta cambió.
pub(super) fn context_changed(c: &Controller) {
    let open = c.state.borrow().open;
    let ctx = context_of(&lock(&c.store), open);
    {
        let mut st = c.members.borrow_mut();
        if st.context == ctx {
            return;
        }
        st.context = ctx;
        st.view = (0, 0);
        st.asked = 0;
        st.entries.clear();
    }
    card::close(c);
    c.window.set_members_available(ctx.is_some());
    sync_subscription(c);
    refresh(c);
}

/// Sigue la lista del canal abierto solo con el panel abierto.
fn sync_subscription(c: &Controller) {
    let (open, ctx, watching, asked) = {
        let st = c.members.borrow();
        (st.open, st.context, st.watching, st.asked)
    };
    match (open, ctx) {
        (true, Some(Context::Guild { guild, channel })) => {
            if c.command(UiCommand::WatchMembers {
                guild,
                channel,
                index: asked,
            }) {
                c.members.borrow_mut().watching = true;
            }
        }
        _ if watching && c.command(UiCommand::UnwatchMembers) => {
            c.members.borrow_mut().watching = false;
        }
        _ => {}
    }
}

fn scrolled(c: &Controller, first: usize, last: usize) {
    let (guild_ctx, asked) = {
        let mut st = c.members.borrow_mut();
        if st.view == (first, last) {
            return;
        }
        st.view = (first, last);
        (matches!(st.context, Some(Context::Guild { .. })), st.asked)
    };
    let last = u32::try_from(last).unwrap_or(u32::MAX);
    if guild_ctx && ranges_for(last) != ranges_for(asked) {
        c.members.borrow_mut().asked = last;
        sync_subscription(c);
    }
    refresh(c);
}

/// Rehace las filas del panel (y pide los avatares a la vista).
pub(super) fn refresh(c: &Controller) {
    let (open, ctx, view) = {
        let st = c.members.borrow();
        (st.open, st.context, st.view)
    };
    let Some(ctx) = ctx.filter(|_| open) else {
        let t = c.window.global::<crate::Theme>();
        t.set_roles_version(t.get_roles_version().wrapping_add(1));
        c.members.borrow_mut().entries = Vec::new();
        if c.member_rows.row_count() > 0 {
            c.member_rows.set_vec(Vec::new());
        }
        return;
    };
    let (entries, count) = {
        let s = lock(&c.store);
        match ctx {
            Context::Guild { guild, channel } => match s.member_list() {
                Some(l) if l.guild == guild && l.channel == channel => {
                    (guild_entries(&s, l), Some(l.member_count))
                }
                _ => (Vec::new(), None),
            },
            Context::Private(ch) => {
                let e = private_entries(&s, ch);
                let n = u32::try_from(e.len()).unwrap_or(u32::MAX);
                (e, Some(n))
            }
        }
    };
    c.window.set_members_title(title(count).into());
    let scale = c.scale();
    let window = avatar_window(view, entries.len());
    let mut wanted = Vec::new();
    let rows: Vec<MemberRow> = {
        let mut cache = c.images.borrow_mut();
        entries
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let image = if window.contains(&i) {
                    let req = e
                        .avatar
                        .as_deref()
                        .and_then(|h| voice_avatar_req(e.id, h, visual::list(ROW_AVATAR), scale));
                    match req {
                        Some(req) => match cache.get(&req.key) {
                            Some(px) => px.image(),
                            None => {
                                wanted.push(req);
                                slint::Image::default()
                            }
                        },
                        None => slint::Image::default(),
                    }
                } else {
                    slint::Image::default()
                };
                MemberRow {
                    kind: e.kind.into(),
                    id: e.id.to_string().into(),
                    name: e.name.as_str().into(),
                    name_style: names::look(e.id),
                    detail: e.detail.as_str().into(),
                    status: e.status.into(),
                    has_color: e.color.is_some(),
                    color: e.color.map(slint_color).unwrap_or_default(),
                    avatar: image,
                    initials: initials(&e.name).into(),
                    bot: e.bot,
                    platform: i32::from(e.platform),
                    playing: e.playing(),
                }
            })
            .collect()
    };
    c.members.borrow_mut().entries = entries;
    if !wanted.is_empty() {
        c.request(wanted);
    }
    sync_model(&c.member_rows, rows);
    let t = c.window.global::<crate::Theme>();
    t.set_roles_version(t.get_roles_version().wrapping_add(1));
}

fn clicked(c: &Controller, index: usize) {
    let entry = c.members.borrow().entries.get(index).cloned();
    if let Some(entry) = entry.filter(|e| e.kind == "member") {
        c.window.global::<crate::Person>().set_left(false);
        let guild = match c.members.borrow().context {
            Some(Context::Guild { guild, .. }) => Some(guild),
            _ => None,
        };
        card::open_card(c, entry, guild);
    }
}

/// Solo se usan los colores recibidos, sin suscribir listas adicionales.
pub(super) fn role_color(c: &Controller, user: u64) -> Option<u32> {
    c.members
        .try_borrow()
        .ok()?
        .entries
        .iter()
        .find(|e| e.id == user)?
        .color
}

/// La fila de alguien en la lista a la vista.
pub(super) fn row_of(c: &Controller, user: u64) -> Option<Entry> {
    let st = c.members.borrow();
    let mut rows = st.entries.iter();
    rows.find(|e| e.id == user && e.kind == "member").cloned()
}

/// Abre (o crea) el MD con `user`.
pub(super) fn message_to(c: &Controller, user: u64) {
    let existing = lock(&c.store)
        .dms()
        .iter()
        .find(|ch| ch.kind == ChannelKind::Dm && ch.dm_avatar().is_some_and(|a| a.0 == user))
        .map(|ch| ch.id);
    match existing {
        Some(ch) => c.dm_opened(ch),
        None => {
            c.command(UiCommand::OpenDm(user));
        }
    }
}

/// La línea de estado si no es solo el título de la actividad.
pub(super) fn custom_line<'a>(line: &'a str, rich: &[Rich]) -> &'a str {
    let same = |r: &Rich| dl_core::member_list::headline(r.kind, &r.name) == line;
    if rich.iter().any(same) { "" } else { line }
}

/// Respuestas de la red para la lista o la tarjeta. `false`: no eran de
/// aquí.
pub(super) fn on_update(c: &Controller, update: &UiUpdate) -> bool {
    match update {
        // Nuestro estado sale en la lista de un MD; lo atiende también el
        // perfil.
        UiUpdate::Me => {
            if matches!(c.members.borrow().context, Some(Context::Private(_))) {
                refresh(c);
            }
            return false;
        }
        UiUpdate::MemberList => {
            refresh(c);
            rich::presences_changed(c);
        }
        _ => return false,
    }
    true
}

/// Llegaron avatares o banners: la lista y la tarjeta los recogen.
pub(super) fn refresh_images(c: &Controller) {
    if c.members.borrow().open {
        refresh(c);
    }
    card::images_changed(c);
    rich::images_changed(c);
}

/// Acciones de la app falsa, sin clics.
#[derive(Debug, Clone, Copy)]
#[allow(dead_code)] // solo la app falsa
pub enum MembersScript {
    Toggle,
    /// La tarjeta de la fila `n`.
    Card(usize),
}

#[allow(dead_code)] // solo la app falsa
pub fn members_script(action: MembersScript) {
    let Some(c) = current() else {
        return;
    };
    match action {
        MembersScript::Toggle => toggle(&c),
        MembersScript::Card(n) => clicked(&c, n),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn store() -> Store {
        let ready = json!({
            "user": {"id": "1", "username": "yo", "global_name": "Yo"},
            "session_id": "s", "resume_gateway_url": "wss://x",
            "guilds": [{"id": "9", "roles": [
                {"id": "20", "permissions": "0", "name": "Mods", "color": 255, "position": 1, "hoist": true}
            ], "channels": [{"id": "5", "type": 0}, {"id": "6", "type": 2}]}],
            "private_channels": [{
                "id": "30", "type": 3, "name": "Grupo",
                "recipients": [
                    {"id": "2", "username": "ana", "global_name": "Ana", "avatar": "h"},
                    {"id": "3", "username": "bea"}
                ]
            }]
        });
        let mut s = Store::new();
        s.apply_ready(&serde_json::value::to_raw_value(&ready).unwrap())
            .unwrap();
        s
    }

    #[test]
    fn contexts() {
        let s = store();
        assert_eq!(
            context_of(&s, Some(5)),
            Some(Context::Guild {
                guild: 9,
                channel: 5
            })
        );
        assert_eq!(context_of(&s, Some(6)), None);
        assert_eq!(context_of(&s, Some(30)), Some(Context::Private(30)));
        assert_eq!(context_of(&s, None), None);
        assert_eq!(context_of(&s, Some(999)), None);
    }

    #[test]
    fn private_list_has_me_and_recipients() {
        let mut s = store();
        let upd = json!({"user": {"id": "2"}, "status": "idle",
                         "activities": [{"type": 0, "name": "Tetris"}]});
        s.apply_dispatch(
            "PRESENCE_UPDATE",
            &serde_json::value::to_raw_value(&upd).unwrap(),
        )
        .unwrap();
        let e = private_entries(&s, 30);
        let names: Vec<&str> = e.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["Yo", "Ana", "bea"]);
        assert_eq!(
            (e[1].status, e[1].detail.as_str()),
            ("idle", "Jugando a Tetris")
        );
        assert_eq!(custom_line(&e[1].detail, e[1].rich.as_deref().unwrap()), "");
        assert_eq!(
            custom_line("Comiendo", e[1].rich.as_deref().unwrap()),
            "Comiendo"
        );
        assert_eq!((e[1].playing(), e[2].playing()), (1, 0));
        // Sin presencia conocida: sin punto de estado.
        assert_eq!(e[2].status, "");
        assert!(private_entries(&s, 999).is_empty());
    }

    #[test]
    fn guild_rows_use_role_names() {
        let mut s = store();
        s.watch_members(9, 5);
        let upd = json!({"guild_id": "9", "id": "everyone", "member_count": 7,
        "ops": [{"op": "SYNC", "range": [0, 99], "items": [
            {"group": {"id": "20", "count": 1}},
            {"member": {"user": {"id": "4", "username": "cris"}, "roles": ["20"],
                        "presence": {"status": "dnd", "activities": []}}},
            {"group": {"id": "offline", "count": 3}}
        ]}]});
        s.apply_dispatch(
            "GUILD_MEMBER_LIST_UPDATE",
            &serde_json::value::to_raw_value(&upd).unwrap(),
        )
        .unwrap();
        let e = guild_entries(&s, s.member_list().unwrap());
        assert_eq!(e[0].name, "MODS — 1");
        assert_eq!(
            (e[1].kind, e[1].status, e[1].color),
            ("member", "dnd", Some(255))
        );
        assert_eq!(e[2].name, "DESCONECTADO — 3");
        assert_eq!(title(Some(7)), "Miembros — 7");
        assert_eq!(title(Some(0)), "Miembros");
    }

    #[test]
    fn avatars_only_near_the_view() {
        assert_eq!(avatar_window((0, 10), 100), 0..19);
        assert_eq!(avatar_window((50, 60), 100), 42..69);
        assert_eq!(avatar_window((95, 99), 100), 87..100);
        assert_eq!(avatar_window((5, 9), 3), 0..3);
        assert_eq!(avatar_window((0, 0), 0), 0..0);
    }
}
