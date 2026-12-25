//! La ficha de una persona (global `Person`): se abre al pulsar un avatar o
//! un nombre en cualquier sitio. Enseña al momento lo que ya sabe la Store
//! y se completa con `GET /users/{id}/profile` y la nota privada; si Discord
//! no da el perfil, lo dice.
//!
//! Memoria: lo de la ficha vive mientras está abierta. Se recuerdan unos
//! pocos perfiles unos minutos, para no repetir peticiones; los avatares y
//! banners animados solo corren con la ventana activa, y de ellos se guarda
//! el archivo y un fotograma.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::{Duration, Instant};

use dl_core::relationships::RelKind;
use dl_core::user_card::{MAX_NOTE, UserCard};
use slint::{ComponentHandle, Image, ModelRc, Timer, TimerMode, VecModel};

use super::members::{Entry, custom_line};
use super::*;
use crate::theme_image;
use crate::{Person, PersonBadge, PersonLine, PersonLink, PersonRole, PersonRow};

const AVATAR: u32 = 104;
const BANNER: f32 = 340.0;
/// «0»: sin el color del avatar.
const TINT_FILE: &str = "perfil-color.ini";
const BADGE: u32 = 20;
const ROW: u32 = 28;
/// Perfiles recordados y por cuánto tiempo.
const MAX_RECENT: usize = 6;
const RECENT_TTL: Duration = Duration::from_secs(300);
/// Lo que se espera a que se abra el MD del mensaje rápido.
const DM_WAIT: Duration = Duration::from_secs(20);
const MIN_FRAME: Duration = Duration::from_millis(40);

struct Open {
    entry: Entry,
    guild: Option<u64>,
    profile: Option<Rc<UserCard>>,
    loading: bool,
    /// La nota como está en Discord; `None` mientras no se sabe.
    note: Option<String>,
    /// Direcciones que se pueden abrir: cuentas y enlaces de la biografía.
    links: Vec<String>,
    /// Imágenes pedidas solo para la ficha, que se sueltan al cerrar.
    keys: Vec<ImageKey>,
    /// Avatar y banner animados.
    clips: [Option<Clip>; 2],
}

struct Recent {
    user: u64,
    guild: Option<u64>,
    at: Instant,
    profile: Rc<UserCard>,
    note: Option<String>,
}

/// Qué hacer cuando se abra el MD.
enum After {
    Say(String),
    Call,
}

#[derive(Default)]
struct State {
    open: Option<Open>,
    recent: VecDeque<Recent>,
    after: Option<(u64, After, Instant)>,
    bio: Rc<VecModel<PersonLine>>,
    badges: Rc<VecModel<PersonBadge>>,
    roles: Rc<VecModel<PersonRole>>,
    connections: Rc<VecModel<PersonLink>>,
    guilds: Rc<VecModel<PersonRow>>,
    friends: Rc<VecModel<PersonRow>>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
    static ANIM: Timer = Timer::default();
}

fn global(c: &Controller) -> Person<'_> {
    c.window.global::<Person>()
}

pub(super) fn connect(ctrl: &Rc<Controller>) {
    let g = ctrl.window.global::<Person>();
    STATE.with_borrow_mut(|s| {
        *s = State::default();
        g.set_bio(ModelRc::from(s.bio.clone()));
        g.set_badges(ModelRc::from(s.badges.clone()));
        g.set_roles(ModelRc::from(s.roles.clone()));
        g.set_connections(ModelRc::from(s.connections.clone()));
        g.set_guilds(ModelRc::from(s.guilds.clone()));
        g.set_friends(ModelRc::from(s.friends.clone()));
    });
    let weak = Rc::downgrade(ctrl);
    let with = move |f: &dyn Fn(&Controller)| {
        if let Some(c) = weak.upgrade() {
            f(&c);
        }
    };
    g.set_tint_on(theme_image::tint_saved(
        crate::prefs::read(TINT_FILE).as_deref(),
    ));
    let on = with.clone();
    g.on_set_tint_on(move |v| {
        on(&|c| {
            crate::prefs::save(TINT_FILE, if v { "1" } else { "0" });
            global(c).set_tint_on(v);
            images_changed(c);
        })
    });
    let on = with.clone();
    g.on_show(move |kind, id, x, y| on(&|c| show(c, &kind, &id, x, y)));
    let on = with.clone();
    g.on_close(move || {
        // Cerrarla cancela el mensaje o la llamada que aún espera su MD.
        STATE.with_borrow_mut(|s| s.after = None);
        on(&close);
    });
    let on = with.clone();
    g.on_retry(move || on(&load));
    let on = with.clone();
    g.on_expanded(move || on(&images_changed));
    let on = with.clone();
    g.on_message(move || on(&message));
    let on = with.clone();
    g.on_call(move || on(&|c| after_dm(c, After::Call)));
    let on = with.clone();
    g.on_save_note(move || on(&save_note));
    let on = with.clone();
    g.on_link(move |url| on(&|c| link(c, &url)));
    let on = with.clone();
    g.on_server_clicked(move |id| {
        on(&|c| {
            if let Ok(id) = id.parse() {
                close(c);
                c.select_context(Selection::Guild(id));
            }
        })
    });
    g.on_edit(move || {
        with(&|c| {
            close(c);
            c.window.invoke_open_profile();
        })
    });
}

// ------------------------------------------------------------ abrir y cerrar

/// Clic en un avatar o un nombre.
fn show(c: &Controller, kind: &str, id: &str, x: f32, y: f32) {
    let g = global(c);
    g.set_left(false);
    g.set_x(x);
    g.set_y(y);
    let guild = guild_of(c);
    let open = c.state.borrow().open;
    let entry = {
        let s = lock(&c.store);
        let user = match kind {
            "message" => id.parse().ok().and_then(|id: u64| {
                let m = s.messages(open?).iter().find(|m| m.id == id)?;
                Some(m.author.id)
            }),
            "dm" => open
                .and_then(|ch| s.dm(ch))
                .filter(|d| d.kind == ChannelKind::Dm)
                .and_then(|d| d.recipients().iter().find(|u| u.id != s.me().id))
                .map(|u| u.id),
            _ => id.parse().ok(),
        };
        user.map(|user| entry_of(c, &s, user, guild, open))
    };
    if let Some(entry) = entry {
        open_card(c, entry, guild);
    }
}

/// El servidor a la vista.
fn guild_of(c: &Controller) -> Option<u64> {
    match c.state.borrow().selection {
        Some(Selection::Guild(g)) => Some(g),
        _ => None,
    }
}

/// Lo que se sabe ya de `user`: su fila de la lista de miembros, los MD y
/// amigos, sus mensajes, la voz o la ficha abierta (amigos en común).
fn entry_of(c: &Controller, s: &Store, user: u64, guild: Option<u64>, open: Option<u64>) -> Entry {
    if user != s.me().id
        && let Some(row) = members::row_of(c, user)
    {
        return row;
    }
    if let Some(e) = members::person(s, user) {
        return e;
    }
    let author = open.and_then(|ch| {
        let m = s.messages(ch).iter().rev().find(|m| m.author.id == user)?;
        let (name, avatar) = s.user_look(guild, &m.author);
        Some(Entry::person(user, &name, &m.author.username, avatar, None))
    });
    if let Some(e) = author {
        return e;
    }
    if let Some((name, avatar)) = guild.and_then(|g| s.user_display(g, user)) {
        return Entry::person(user, &name, "", avatar, None);
    }
    let friend = STATE.with_borrow(|st| {
        let p = st.open.as_ref()?.profile.clone()?;
        p.friends.iter().find(|f| f.id == user).cloned()
    });
    match friend {
        Some(f) => Entry::person(user, &f.name, "", f.avatar.map(Into::into), None),
        None => {
            let name = user_name(s, guild, open, user);
            Entry::person(
                user,
                name.as_deref().unwrap_or(t!("Usuario")),
                "",
                None,
                None,
            )
        }
    }
}

/// Nuestra ficha, sobre el panel de usuario.
pub(super) fn open_me(c: &Controller) {
    c.window.set_status_open(false);
    let g = global(c);
    g.set_left(true);
    g.set_x(80.0);
    g.set_y(f32::from(i16::MAX));
    let me = Entry::me(&lock(&c.store));
    open_card(c, me, guild_of(c));
}

/// La ficha de alguien de «Amigos».
pub(super) fn open_friend(c: &Controller, user: u64) {
    let size = c.window.window().size();
    let w = size.width as f32 / c.window.window().scale_factor();
    show(c, "user", &user.to_string(), w - 336.0, 56.0);
}

/// Abre la ficha de `entry` donde diga el global.
pub(super) fn open_card(c: &Controller, entry: Entry, guild: Option<u64>) {
    close(c);
    let user = entry.id;
    let known = STATE.with_borrow_mut(|s| {
        s.recent.retain(|r| r.at.elapsed() < RECENT_TTL);
        let r = s.recent.iter().find(|r| (r.user, r.guild) == (user, guild));
        r.map(|r| (r.profile.clone(), r.note.clone()))
    });
    let (profile, note) = known.map_or((None, None), |(p, n)| (Some(p), n));
    // Sin la nota también se pide: si no, no se podría editar.
    let me = lock(&c.store).me().id == user;
    let loaded = profile.is_some() && (me || note.is_some());
    STATE.with_borrow_mut(|s| {
        s.open = Some(Open {
            entry,
            guild,
            profile,
            loading: false,
            note,
            links: Vec::new(),
            keys: Vec::new(),
            clips: [None, None],
        });
    });
    show_note(c);
    if loaded {
        fill(c);
    } else {
        load(c);
    }
    global(c).set_open(true);
}

/// Pide el perfil (y la nota).
fn load(c: &Controller) {
    let Some((user, guild)) = STATE.with_borrow_mut(|s| {
        let o = s.open.as_mut()?;
        o.loading = true;
        Some((o.entry.id, o.guild))
    }) else {
        return;
    };
    global(c).set_notice("".into());
    if !c.command(UiCommand::LoadUserCard { user, guild }) {
        STATE.with_borrow_mut(|s| {
            if let Some(o) = &mut s.open {
                o.loading = false;
            }
        });
        global(c).set_notice(t!("No se pudo pedir el perfil.").into());
    }
    fill(c);
}

pub(super) fn close(c: &Controller) {
    save_note(c);
    let Some(open) = STATE.with_borrow_mut(|s| s.open.take()) else {
        return;
    };
    ANIM.with(Timer::stop);
    let g = global(c);
    g.set_open(false);
    c.window
        .global::<crate::PluginShop>()
        .set_friend_date("".into());
    g.set_full(false);
    g.set_zoomed(false);
    g.set_portrait(Image::default());
    g.set_avatar(Image::default());
    g.set_banner(Image::default());
    g.set_decoration(Image::default());
    g.set_draft("".into());
    g.set_note("".into());
    g.set_notice("".into());
    STATE.with_borrow(|s| {
        s.bio.set_vec(Vec::new());
        s.badges.set_vec(Vec::new());
        s.roles.set_vec(Vec::new());
        s.connections.set_vec(Vec::new());
        s.guilds.set_vec(Vec::new());
        s.friends.set_vec(Vec::new());
    });
    {
        let mut cache = c.images.borrow_mut();
        for key in &open.keys {
            cache.remove(key);
        }
    }
    rich::fill_card(c, None);
}

pub(super) fn is_open(c: &Controller) -> bool {
    global(c).get_open()
}

/// La ventana se esconde: ni ficha ni perfiles recordados.
pub(super) fn hidden(c: &Controller) {
    close(c);
    STATE.with_borrow_mut(|s| s.recent = VecDeque::new());
}

/// El estado o la actividad de alguien cambiaron: los de la ficha también.
pub(super) fn sync(c: &Controller) {
    let Some(user) = STATE.with_borrow(|s| s.open.as_ref().map(|o| o.entry.id)) else {
        return;
    };
    let fresh = {
        let s = lock(&c.store);
        if user == s.me().id {
            Some(Entry::me(&s))
        } else {
            members::row_of(c, user).or_else(|| members::person(&s, user))
        }
    };
    if let Some(fresh) = fresh {
        STATE.with_borrow_mut(|s| {
            if let Some(o) = &mut s.open {
                o.entry = fresh;
            }
        });
    }
    fill(c);
}

// ------------------------------------------------------------------ rellenar

/// Imagen por su dirección, en `side` px lógicos.
fn pic(url: Option<String>, side: u32, scale: f32) -> Option<ImageReq> {
    let (url, side) = (url?, scaled(side, scale));
    Some(ImageReq {
        key: ImageKey::Activity(crate::bridge::url_hash(&url), side_key(side)),
        url,
        w: side,
        h: side,
    })
}

fn banner_req(user: u64, hash: &str, scale: f32) -> Option<ImageReq> {
    let side = (BANNER * scale.clamp(1.0, 2.0)) as u32;
    Some(ImageReq {
        url: cdn::banner(user, hash, 600)?,
        key: ImageKey::Banner(user, hash.into(), side_key(side)),
        w: side,
        h: side,
    })
}

/// «4 de marzo de 2021».
fn day(ms: u64, offset_min: i32) -> String {
    let full = messages::full_time(ms, offset_min);
    full.split(", ").nth(1).unwrap_or_default().to_owned()
}

fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// «2 servidores y 1 amigo en común».
fn common(guilds: usize, friends: usize) -> String {
    let parts: Vec<String> = [
        (guilds > 0).then(|| count(guilds, t!("servidor"), t!("servidores"))),
        (friends > 0).then(|| count(friends, t!("amigo"), t!("amigos"))),
    ]
    .into_iter()
    .flatten()
    .collect();
    if parts.is_empty() {
        String::new()
    } else {
        tf!("{} en común", parts.join(t!(" y ")))
    }
}

/// Los roles que existen en el servidor, del más alto al más bajo.
fn role_items(s: &Store, guild: u64, roles: &[u64]) -> Vec<PersonRole> {
    let mut list: Vec<_> = roles
        .iter()
        .filter(|&&r| r != guild)
        .filter_map(|&r| s.role_meta(guild, r))
        .collect();
    list.sort_by_key(|r| std::cmp::Reverse(r.position));
    list.into_iter()
        .map(|r| PersonRole {
            name: display_line(&r.name).into(),
            has_color: r.color != 0,
            color: slint_color(r.color),
        })
        .collect()
}

/// La biografía, renglón a renglón: cada uno se coloca por su cuenta.
fn lines_of(spans: &[(&'static str, String)]) -> Vec<Vec<(&'static str, String)>> {
    let mut lines = Vec::new();
    let mut line = Vec::new();
    for (kind, text) in spans {
        if *kind == "codeblock" {
            line.push((*kind, text.clone()));
            continue;
        }
        for (i, part) in text.split('\n').enumerate() {
            if i > 0 {
                lines.push(std::mem::take(&mut line));
            }
            if !part.is_empty() {
                line.push((*kind, part.to_owned()));
            }
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// Cambió el estilo del nombre de `user`.
pub(super) fn restyle(c: &Controller, user: u64, look: i32) {
    let g = global(c);
    if g.get_id().parse() == Ok(user) {
        g.set_name_style(look);
    }
}

/// Pasa la ficha abierta a la ventana.
fn fill(c: &Controller) {
    let Some((entry, guild, profile, loading, playing)) = STATE.with_borrow(|s| {
        let o = s.open.as_ref()?;
        let playing = o.clips.each_ref().map(Option::is_some);
        let p = o.profile.clone();
        Some((o.entry.clone(), o.guild, p, o.loading, playing))
    }) else {
        return;
    };
    let g = global(c);
    let p = profile.as_deref();
    let e = &entry;
    let scale = c.scale();
    let private = extras::streamer_on(c);
    let text = |f: fn(&UserCard) -> &str| p.map(|p| display_line(f(p))).unwrap_or_default();
    let first = |list: [String; 3]| list.into_iter().find(|s| !s.is_empty()).unwrap_or_default();
    let alias = if private {
        None
    } else {
        super::social::alias(&lock(&c.store), e.id)
    };
    let name = if let Some(alias) = alias {
        alias
    } else if p.is_some() {
        // El apodo, el nombre visible y, si no hay, el de usuario.
        let nick = text(|p| &p.nick);
        first([nick, text(|p| &p.global_name), text(|p| &p.username)])
    } else {
        e.name.clone()
    };
    let username = first([text(|p| &p.username), e.username.clone(), String::new()]);
    let privacy = c.window.global::<crate::Privacy>();
    let avatar = p.and_then(|p| p.avatar.as_deref()).or(e.avatar.as_deref());
    privacy.set_card_warning(super::privacy_ui::warning(
        c, e.id, &name, &username, avatar,
    ));
    let mut wanted = Vec::new();
    let mut keys = Vec::new();
    let mut ask = |req: Option<ImageReq>| {
        if let Some(r) = &req {
            keys.push(r.key.clone());
        }
        profile::cached_or_ask(c, req, &mut wanted)
    };

    let (me, can_call, since, roles, guilds, server) = {
        let s = lock(&c.store);
        let me = s.me().id == e.id;
        let dm = s
            .dms()
            .iter()
            .any(|d| d.kind == ChannelKind::Dm && d.recipients().iter().any(|u| u.id == e.id));
        let friend = s.relations().kind(e.id) == Some(RelKind::Friend);
        let date = crate::plugins::ports::friend_date(
            s.relations().get(e.id).and_then(|r| r.friends_since()),
            private,
            c.offset_min,
            day,
        );
        c.window
            .global::<crate::PluginShop>()
            .set_friend_date(date.into());
        let bot = e.bot || p.is_some_and(|p| p.bot);
        let roles = guild
            .zip(p)
            .map(|(g, p)| role_items(&s, g, &p.roles))
            .unwrap_or_default();
        let mutual = p.map_or(&[][..], |p| &p.mutual_guilds);
        let guilds: Vec<_> = mutual
            .iter()
            .filter(|_| !me)
            .filter_map(|(id, nick)| {
                let g = s.guilds().iter().find(|g| g.id == *id)?;
                let icon = g.icon.as_deref().and_then(|h| cdn::guild_icon(g.id, h, 64));
                Some((g.id, display_line(&g.name), display_line(nick), icon))
            })
            .collect();
        let server = guild
            .map(|g| servers::guild_name_of(&s, g))
            .unwrap_or_default();
        let call = !me && !bot && (dm || friend);
        (me, call, snowflake_ms(e.id), roles, guilds, server)
    };
    g.set_id(e.id.to_string().into());
    g.set_me(me);
    g.set_bot(e.bot || p.is_some_and(|p| p.bot));
    g.set_can_call(can_call);
    g.set_initials(initials(&name).into());
    g.set_name(extras::masked(c, &name).into());
    g.set_name_style(super::names::look(e.id));
    g.set_username(extras::masked(c, &username).into());
    g.set_pronouns(text(|p| &p.pronouns).into());
    g.set_status(e.status.into());
    let line = custom_line(&e.detail, e.rich.as_deref().unwrap_or(&[]));
    g.set_custom(extras::masked(c, line).into());
    g.set_loading(loading);
    g.set_private(private);
    g.set_since(day(since, c.offset_min).into());
    g.set_server(server.into());
    let joined = p.and_then(|p| p.joined_ms);
    let joined = joined.map(|ms| day(ms, c.offset_min));
    g.set_joined(joined.unwrap_or_default().into());

    // El color de acento; con Nitro, el primero de los dos del perfil.
    let theme = p.and_then(|p| p.theme);
    let accent = p.and_then(|p| p.accent).or(theme.map(|t| t[0]));
    g.set_has_accent(accent.is_some());
    g.set_accent(accent.map(slint_color).unwrap_or_default());
    let [primary, secondary] = theme.unwrap_or_default();
    g.set_primary(slint_color(primary));
    g.set_secondary(slint_color(secondary));
    g.set_themed(theme.is_some());

    if g.get_zoomed() {
        let req = portrait_req(avatar, e.id, scale);
        g.set_portrait(ask(req));
    } else if g.get_portrait().size().width > 0 {
        g.set_portrait(Image::default());
        if let Some(req) = portrait_req(avatar, e.id, scale) {
            c.images.borrow_mut().remove(&req.key);
        }
    }
    let [avatar_req, banner_req] = big_reqs(e, p, scale);
    let moving = [avatar_req.as_ref(), banner_req.as_ref()].map(clip_req);
    let face = avatar_req.as_ref().map(|r| r.key.clone());
    let avatar = ask(avatar_req);
    let tint = face
        .filter(|_| g.get_tint_on())
        .and_then(|key| tint_of(key, &avatar));
    g.set_has_tint(tint.is_some());
    if let Some(t) = tint {
        let [fill, ink] = tint_colors(c, t);
        g.set_tint(fill);
        g.set_tint_ink(ink);
    }
    let banner = ask(banner_req);
    // Los que se mueven ya los pone `animate`.
    if !playing[0] {
        g.set_avatar(avatar);
    }
    if !playing[1] {
        g.set_banner(banner);
    }
    let frame = p
        .and_then(|p| p.decoration.as_deref())
        .and_then(|a| cdn::decoration(a, 160));
    g.set_decoration(ask(pic(frame, AVATAR * 6 / 5, scale)));

    let badges = p.map_or(&[][..], |p| &p.badges);
    let names: Vec<&str> = badges.iter().map(|b| b.name.as_str()).collect();
    g.set_badge_names(names.join(" · ").into());
    let badges = badges
        .iter()
        .map(|b| PersonBadge {
            name: b.name.as_str().into(),
            image: ask(pic(cdn::badge(&b.icon), BADGE, scale)),
        })
        .collect();

    // Biografía con el mismo formato que un mensaje.
    let (bio, mut links) = {
        let bio = p.map_or("", |p| &p.bio);
        let open = c.state.borrow().open;
        let mut ids = Vec::new();
        let mut spans = {
            let s = lock(&c.store);
            messages::rich_spans(
                bio,
                &|id| user_name(&s, guild, open, id),
                &|id| channel_name(&s, id),
                &mut ids,
            )
        };
        if private {
            extras::hide_spans(&mut spans);
        }
        let links: Vec<String> = spans
            .iter()
            .filter(|(k, _)| matches!(*k, "link" | "secret"))
            .map(|(_, t)| t.clone())
            .collect();
        let reqs: Vec<_> = ids
            .into_iter()
            .map(|id| pic(cdn::emoji(id, false, 48), EMOJI_SIDE, scale))
            .collect();
        for r in &reqs {
            ask(r.clone());
        }
        let mut images = |k: &ImageKey| c.images.borrow_mut().get(k).map(|px| px.image());
        let mut reqs = &reqs[..];
        let lines = lines_of(&spans)
            .into_iter()
            .map(|line| {
                let emojis = line.iter().filter(|s| s.0 == "emoji-img").count();
                let (mine, rest) = reqs.split_at(emojis.min(reqs.len()));
                reqs = rest;
                PersonLine {
                    spans: span_items(&line, mine, &mut images),
                }
            })
            .collect::<Vec<_>>();
        (lines, links)
    };
    let accounts = p.map_or(&[][..], |p| &p.connections);
    let accounts: Vec<PersonLink> = accounts
        .iter()
        .filter(|_| !private)
        .map(|a| PersonLink {
            service: a.service.into(),
            name: display_line(&a.name).into(),
            url: a.url.as_str().into(),
            verified: a.verified,
        })
        .collect();
    links.extend(accounts.iter().map(|a| a.url.to_string()));

    let total = p.map_or(0, |p| p.friends_total);
    g.set_common(common(guilds.len(), total).into());
    g.set_friends_text(if total > 0 {
        tf!("Amigos en común — {}", total).into()
    } else {
        SharedString::new()
    });
    // Iconos y avatares de las listas: solo en el perfil completo.
    let full = g.get_full();
    let guilds = guilds
        .into_iter()
        .map(|(id, name, nick, icon)| PersonRow {
            id: id.to_string().into(),
            initials: initials(&name).into(),
            detail: if nick.is_empty() {
                SharedString::new()
            } else {
                tf!("Apodo: {}", nick).into()
            },
            image: ask(pic(icon.filter(|_| full), ROW, scale)),
            name: name.into(),
        })
        .collect();
    let friends = p
        .map_or(&[][..], |p| &p.friends)
        .iter()
        .map(|f| {
            let hash = f.avatar.as_deref().filter(|_| full);
            let name = display_line(&f.name);
            let url = hash.and_then(|h| cdn::avatar(f.id, h, 64));
            PersonRow {
                id: f.id.to_string().into(),
                initials: initials(&name).into(),
                image: ask(pic(url, ROW, scale)),
                name: name.into(),
                detail: SharedString::new(),
            }
        })
        .collect();

    STATE.with_borrow_mut(|s| {
        sync_model(&s.bio, bio);
        sync_model(&s.badges, badges);
        sync_model(&s.roles, roles);
        sync_model(&s.connections, accounts);
        sync_model(&s.guilds, guilds);
        sync_model(&s.friends, friends);
        if let Some(o) = &mut s.open {
            o.links = links;
            o.keys = keys;
        }
    });
    if !c.window.global::<crate::Theme>().get_reduce_motion()
        && c.window.global::<crate::Extras>().get_avatars()
    {
        wanted.extend(moving.into_iter().flatten());
    }
    let list = e.rich.as_deref().unwrap_or(&[]);
    rich::fill_card(c, Some((e.id, list, e.platform)));
    c.request(wanted);
}

// El tamaño máximo de un avatar en la caché compartida es de 256 px.
fn portrait_req(hash: Option<&str>, user: u64, scale: f32) -> Option<ImageReq> {
    voice_avatar_req(user, hash?, 256, scale)
}

/// Avatar y banner de la ficha. El avatar propio del servidor sale aunque el
/// perfil no haya llegado.
fn big_reqs(e: &Entry, p: Option<&UserCard>, scale: f32) -> [Option<ImageReq>; 2] {
    let avatar = p.and_then(|p| p.avatar.as_deref()).or(e.avatar.as_deref());
    [
        avatar.and_then(|h| voice_avatar_req(e.id, h, AVATAR, scale)),
        p.and_then(|p| p.banner.as_deref())
            .and_then(|h| banner_req(e.id, h, scale)),
    ]
}

thread_local! {
    /// El color del último avatar de la ficha: se calcula una vez.
    static TINT: RefCell<Option<(ImageKey, theme_image::Rgb)>> = const { RefCell::new(None) };
}

/// El color de la cabecera y su tinta, legible sobre la ficha.
pub(super) fn tint_colors(c: &Controller, t: theme_image::Rgb) -> [slint::Color; 2] {
    let card = c.window.global::<crate::Theme>().get_raised();
    let ink = theme_image::readable(t, [card.red(), card.green(), card.blue()]);
    [t, ink].map(|[r, g, b]| slint::Color::from_rgb_u8(r, g, b))
}

fn tint_of(key: ImageKey, image: &Image) -> Option<theme_image::Rgb> {
    let known = TINT.with_borrow(|t| t.as_ref().filter(|(k, _)| *k == key).map(|t| t.1));
    if known.is_some() {
        return known;
    }
    let color = theme_image::dominant(image.to_rgba8()?.as_bytes())?;
    TINT.set(Some((key, color)));
    Some(color)
}

/// Llegaron imágenes, o se abrió el perfil completo.
pub(super) fn images_changed(c: &Controller) {
    if STATE.with_borrow(|s| s.open.is_some()) {
        fill(c);
    }
}

pub(super) fn on_update(c: &Controller, u: &UiUpdate) -> bool {
    match u {
        UiUpdate::UserCard {
            user,
            guild,
            result,
        } => {
            let mine = STATE.with_borrow_mut(|s| {
                let o = s.open.as_mut()?;
                if (o.entry.id, o.guild) != (*user, *guild) {
                    return None;
                }
                o.loading = false;
                if let Ok(p) = result {
                    let p = Rc::new((**p).clone());
                    o.profile = Some(p.clone());
                    let note = o.note.clone();
                    s.recent.retain(|r| (r.user, r.guild) != (*user, *guild));
                    s.recent.truncate(MAX_RECENT - 1);
                    s.recent.push_front(Recent {
                        user: *user,
                        guild: *guild,
                        at: Instant::now(),
                        profile: p,
                        note,
                    });
                }
                Some(())
            });
            if mine.is_some() {
                let notice = result.as_ref().err().map_or("", String::as_str);
                global(c).set_notice(notice.into());
                fill(c);
            }
        }
        UiUpdate::UserNote { user, note } => {
            remember_note(*user, note);
            let fresh = STATE.with_borrow_mut(|s| {
                let o = s.open.as_mut().filter(|o| o.entry.id == *user)?;
                Some(o.note.replace(note.clone()).is_none())
            });
            // Hasta ahora no se podía escribir: no pisa nada.
            if fresh == Some(true) {
                show_note(c);
            }
        }
        _ => return false,
    }
    true
}

// --------------------------------------------------------------------- nota

fn remember_note(user: u64, note: &str) {
    STATE.with_borrow_mut(|s| {
        for r in s.recent.iter_mut().filter(|r| r.user == user) {
            r.note = Some(note.to_owned());
        }
    });
}

fn show_note(c: &Controller) {
    let note = STATE.with_borrow(|s| s.open.as_ref().and_then(|o| o.note.clone()));
    let g = global(c);
    g.set_note_ready(note.is_some());
    g.set_note(note.unwrap_or_default().into());
}

/// Guarda la nota si cambió. Sin saber la que había no se toca: borraría
/// una que aún no llegó.
fn save_note(c: &Controller) {
    let text = global(c).get_note();
    let note: String = text.trim().chars().take(MAX_NOTE).collect();
    let changed = STATE.with_borrow_mut(|s| {
        let o = s.open.as_mut()?;
        let old = o.note.as_mut()?;
        if old.trim() == note {
            return None;
        }
        old.clone_from(&note);
        Some(o.entry.id)
    });
    if let Some(user) = changed {
        remember_note(user, &note);
        c.command(UiCommand::SaveNote { user, note });
    }
}

// ----------------------------------------------------------------- acciones

/// El mensaje rápido; vacío, solo abre el MD.
fn message(c: &Controller) {
    let text = global(c).get_draft().trim().to_owned();
    after_dm(c, After::Say(text));
}

/// Abre el MD de la ficha y, ya abierto, hace `what`.
fn after_dm(c: &Controller, what: After) {
    let Some(user) = STATE.with_borrow_mut(|s| {
        let user = s.open.as_ref()?.entry.id;
        s.after = Some((user, what, Instant::now()));
        Some(user)
    }) else {
        return;
    };
    members::message_to(c, user);
}

/// Se abrió un MD: si era el de la ficha, se cierra y sigue lo pendiente.
/// Si no se pudo abrir, la ficha sigue con el texto escrito.
pub(super) fn dm_opened(c: &Controller, channel: u64) {
    let Some((user, what, at)) = STATE.with_borrow_mut(|s| s.after.take()) else {
        return;
    };
    let same = lock(&c.store)
        .dm(channel)
        .is_some_and(|d| d.kind == ChannelKind::Dm && d.recipients().iter().any(|u| u.id == user));
    if !same || at.elapsed() > DM_WAIT || c.state.borrow().open != Some(channel) {
        return;
    }
    close(c);
    match what {
        // Pregunta antes, igual que el botón de la cabecera.
        After::Call => c.window.invoke_start_call(),
        After::Say(text) if text.is_empty() => {}
        After::Say(text) => {
            // Lo que no sale se queda en el editor del MD.
            if !c.send(&text, "", &channel.to_string()) {
                c.set_draft(text);
            }
        }
    }
}

/// Solo lo que la ficha enseña.
fn link(c: &Controller, url: &str) {
    let known = STATE.with_borrow(|s| {
        let o = s.open.as_ref();
        o.is_some_and(|o| o.links.iter().any(|l| l == url))
    });
    if known && web_url_ok(url) {
        super::privacy_ui::open_link(c, url, "");
    }
}

// --------------------------------------------------------------- animaciones

/// Un GIF que se decodifica fotograma a fotograma, sin guardarlos.
struct Clip {
    bytes: Arc<[u8]>,
    frames: Option<image::Frames<'static>>,
    side: (u32, u32),
    due: Instant,
}

impl Clip {
    fn new(bytes: Arc<[u8]>, side: (u32, u32)) -> Option<Self> {
        let mut clip = Clip {
            bytes,
            frames: None,
            side,
            due: Instant::now(),
        };
        clip.rewind().then_some(clip)
    }

    fn rewind(&mut self) -> bool {
        use image::{AnimationDecoder, ImageDecoder, codecs::gif::GifDecoder};
        let reader = std::io::Cursor::new(self.bytes.clone());
        self.frames = GifDecoder::new(reader).ok().and_then(|d| {
            let (w, h) = d.dimensions();
            (w <= 1024 && h <= 1024).then(|| d.into_frames())
        });
        self.frames.is_some()
    }

    /// El fotograma siguiente y lo que dura; `None`: el archivo está mal.
    fn next(&mut self) -> Option<(Image, Duration)> {
        for _ in 0..2 {
            if let Some(Ok(frame)) = self.frames.as_mut()?.next() {
                let (ms, per) = frame.delay().numer_denom_ms();
                let mut px = frame.into_buffer();
                let (w, h) = crate::images::fit(px.width(), px.height(), self.side.0, self.side.1);
                if (w, h) != px.dimensions() {
                    px = image::imageops::thumbnail(&px, w, h);
                }
                let px = slint::SharedPixelBuffer::clone_from_slice(px.as_raw(), w, h);
                let wait = Duration::from_millis(u64::from(ms / per.max(1)));
                return Some((Image::from_rgba8(px), wait.max(MIN_FRAME)));
            }
            if !self.rewind() {
                return None;
            }
        }
        None
    }
}

/// El GIF de un avatar o un banner animado que aún no se mueve.
fn clip_req(still: Option<&ImageReq>) -> Option<ImageReq> {
    let still = still?;
    let url = cdn::animated(&still.url)?;
    let slot = usize::from(matches!(still.key, ImageKey::Banner(..)));
    let playing = STATE.with_borrow(|s| s.open.as_ref().is_some_and(|o| o.clips[slot].is_some()));
    (!playing).then(|| ImageReq {
        key: ImageKey::Clip(crate::bridge::url_hash(&url)),
        url,
        w: still.w,
        h: still.h,
    })
}

/// Llegó el archivo de un GIF de la ficha.
pub(super) fn clip_arrived(c: &Controller, hash: u32) {
    let Some(bytes) = crate::images::take_clip(hash) else {
        return;
    };
    let scale = c.scale();
    STATE.with_borrow_mut(|s| {
        let Some(o) = &mut s.open else { return };
        let reqs = big_reqs(&o.entry, o.profile.as_deref(), scale);
        for (slot, still) in reqs.into_iter().enumerate() {
            let Some(still) = still else { continue };
            let url = cdn::animated(&still.url);
            if url.is_some_and(|u| crate::bridge::url_hash(&u) == hash) {
                o.clips[slot] = Clip::new(bytes.clone(), (still.w, still.h));
            }
        }
    });
    animate(c);
}

/// Muestra los fotogramas que tocan y arma el siguiente. Sin foco, sin
/// ventana o sin ficha, se para en el que esté.
pub(super) fn animate(c: &Controller) {
    if !(c.visible.get() && extras::focused() && c.window.global::<crate::Extras>().get_avatars())
        || c.window.global::<crate::Theme>().get_reduce_motion()
    {
        ANIM.with(Timer::stop);
        return;
    }
    let now = Instant::now();
    let mut next = None;
    let mut shown = [None, None];
    STATE.with_borrow_mut(|s| {
        let Some(o) = &mut s.open else { return };
        for (clip, out) in o.clips.iter_mut().zip(&mut shown) {
            let Some(k) = clip else { continue };
            if k.due <= now {
                // Los datos vienen de fuera: un fallo del decodificador no
                // tumba la app.
                match crate::images::catch_decode(|| k.next()).ok().flatten() {
                    Some((image, wait)) => {
                        *out = Some(image);
                        k.due = now + wait;
                    }
                    None => {
                        *clip = None;
                        continue;
                    }
                }
            }
            let due = clip.as_ref().map(|k| k.due);
            next = [next, due].into_iter().flatten().min();
        }
    });
    let g = global(c);
    let [avatar, banner] = shown;
    if let Some(image) = avatar {
        g.set_avatar(image);
    }
    if let Some(image) = banner {
        g.set_banner(image);
    }
    ANIM.with(|t| match next {
        Some(due) => t.start(
            TimerMode::SingleShot,
            due.saturating_duration_since(now),
            || {
                if let Some(c) = current() {
                    animate(&c);
                }
            },
        ),
        None => t.stop(),
    });
}

// ----------------------------------------------------------------- app falsa

/// Acciones de la app falsa, sin clics.
#[cfg(feature = "mock")]
#[derive(Debug, Clone, Copy)]
#[allow(dead_code)] // solo la app falsa
pub enum CardScript {
    /// La ficha de alguien, en (x, y).
    Show(u64, f32, f32),
    Full,
    /// Mensaje rápido.
    Say(&'static str),
    Note(&'static str),
    Close,
}

#[cfg(feature = "mock")]
#[allow(dead_code)] // solo la app falsa
pub fn card_script(action: CardScript) {
    let Some(c) = current() else {
        return;
    };
    let g = global(&c);
    match action {
        CardScript::Show(user, x, y) => show(&c, "user", &user.to_string(), x, y),
        CardScript::Full => {
            g.set_full(true);
            images_changed(&c);
        }
        CardScript::Say(text) => {
            g.set_draft(text.into());
            message(&c);
        }
        CardScript::Note(text) => {
            g.set_note(text.into());
            save_note(&c);
        }
        CardScript::Close => close(&c),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dates_and_counts_read_well() {
        assert_eq!(day(1_614_834_367_000, 0), "4 de marzo de 2021");
        assert_eq!(common(0, 0), "");
        assert_eq!(common(1, 0), "1 servidor en común");
        assert_eq!(common(2, 1), "2 servidores y 1 amigo en común");
    }

    #[test]
    fn bio_uses_chat_markdown_emoji_and_links() {
        let mut ids = Vec::new();
        let spans = messages::rich_spans(
            "**Hola** 😀 <:onda:123456789012345678> https://example.org/",
            &|_| None,
            &|_| None,
            &mut ids,
        );
        assert!(spans.iter().any(|(k, t)| *k == "bold" && t == "Hola"));
        assert!(
            spans
                .iter()
                .any(|(k, t)| *k == "link" && t == "https://example.org/")
        );
        assert_eq!(ids, [123456789012345678]);
    }

    #[test]
    fn the_bio_keeps_its_lines() {
        let spans = [
            ("text", "a\n\nb ".to_owned()),
            ("bold", "c".to_owned()),
            ("codeblock", "x\ny".to_owned()),
            ("text", "\n".to_owned()),
        ];
        let lines = lines_of(&spans);
        let seen: Vec<Vec<&str>> = lines
            .iter()
            .map(|l| l.iter().map(|s| s.1.as_str()).collect())
            .collect();
        assert_eq!(seen, [vec!["a"], vec![], vec!["b ", "c", "x\ny"]]);
        assert!(lines_of(&[]).is_empty());
    }

    #[test]
    fn roles_go_from_the_highest_and_skip_unknown_ones() {
        let ready = json!({
            "user": {"id": "1", "username": "yo"}, "session_id": "s",
            "resume_gateway_url": "wss://x",
            "guilds": [{"id": "9", "channels": [], "roles": [
                {"id": "9", "name": "@everyone", "permissions": "0", "position": 0},
                {"id": "20", "name": "Vip", "permissions": "0", "position": 1},
                {"id": "21", "name": "Mod", "permissions": "0", "position": 2, "color": 255}]}]
        });
        let mut s = Store::new();
        s.apply_ready(&serde_json::value::to_raw_value(&ready).unwrap())
            .unwrap();
        let rows = role_items(&s, 9, &[20, 9, 404, 21]);
        let names: Vec<_> = rows.iter().map(|r| (&*r.name, r.has_color)).collect();
        assert_eq!(names, [("Mod", true), ("Vip", false)]);
    }

    fn gif(frames: u8) -> Arc<[u8]> {
        let mut out = Vec::new();
        {
            let mut enc = image::codecs::gif::GifEncoder::new(&mut out);
            for i in 0..frames {
                let px = image::RgbaImage::from_pixel(20, 10, image::Rgba([i * 90, 0, 0, 255]));
                let delay = image::Delay::from_numer_denom_ms(100, 1);
                enc.encode_frame(image::Frame::from_parts(px, 0, 0, delay))
                    .unwrap();
            }
        }
        out.into()
    }

    #[test]
    fn portrait_is_optional_and_capped() {
        assert!(portrait_req(None, 1, 1.).is_none());
        let req = portrait_req(Some("0123456789abcdef0123456789abcdef"), 1, 3.).unwrap();
        assert_eq!((req.w, req.h), (256, 256));
    }

    #[test]
    fn clips_loop_at_the_asked_size_and_bad_files_stop() {
        let mut clip = Clip::new(gif(2), (10, 10)).unwrap();
        for _ in 0..5 {
            let (image, wait) = clip.next().unwrap();
            assert_eq!((image.size().width, image.size().height), (10, 5));
            assert_eq!(wait, Duration::from_millis(100));
        }
        let cut = Clip::new((&b"GIF89a"[..]).into(), (10, 10));
        assert!(cut.is_none_or(|mut c| c.next().is_none()));
        assert!(Clip::new((&b"nada"[..]).into(), (10, 10)).is_none());
    }
}
