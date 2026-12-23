//! Clic derecho en servidores y canales («Marcar como leído», «Silenciar»),
//! los silenciados en gris, los atajos de navegación (Alt ↑/↓, Esc), los
//! mensajes fijados y los no leídos en la barra de tareas.
//!
//! Memoria: el menú solo guarda su destino mientras está abierto; la lista
//! de fijados existe solo con el panel abierto (como mucho 50 filas) y se
//! suelta al cerrarlo o al cambiar de conversación.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use dl_core::channel_ops::{MuteFor, Pin};
use dl_core::model::{Channel, GuildSettings, Settings};
use dl_core::store::{Ack, Store};
use dl_core::text::display_line;
use slint::{ComponentHandle, ModelRc, Timer, TimerMode, VecModel};

use super::{
    Controller, DMS_ID, Selection, channel_selection, current, dm_channel_items, format_time,
    guild_rows, lock, now_ms, read_of, server_read,
};
use crate::PinItem;
use crate::bridge::{UiCommand, UiUpdate};
use crate::taskbar;

/// Qué se pulsó con el botón derecho.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Dms,
    Guild(u64),
    /// Categoría (con su servidor).
    Category(u64, u64),
    /// Canal o hilo (servidor `None` en los MD).
    Channel(Option<u64>, u64),
}

#[derive(Default)]
struct MenuState {
    target: Option<Target>,
    /// Canal de los fijados abiertos.
    pins_channel: Option<u64>,
    pins: Vec<u64>,
}

thread_local! {
    static MENU: RefCell<MenuState> = RefCell::default();
    /// Despierta las listas cuando acaba el silencio temporal más cercano.
    static MUTE_TIMER: Timer = Timer::default();
    static MUTE_END: Cell<u64> = const { Cell::new(0) };
}

pub(super) fn connect(ctrl: &Rc<Controller>) {
    MENU.with(|m| *m.borrow_mut() = MenuState::default());
    let w = &ctrl.window;
    let weak = Rc::downgrade(ctrl);
    let with = move |f: &dyn Fn(&Controller)| {
        if let Some(c) = weak.upgrade() {
            f(&c);
        }
    };
    let on = with.clone();
    w.on_context_menu(move |id, kind| on(&|c| open_menu(c, &id, &kind)));
    let on = with.clone();
    w.on_menu_action(move |a| on(&|c| menu_action(c, a)));
    let on = with.clone();
    w.on_close_menu(move || on(&close_menu));
    let on = with.clone();
    w.on_nav_channel(move |dir, unread| on(&|c| nav(c, dir, unread)));
    let on = with.clone();
    w.on_mark_open_read(move || on(&mark_open_read));
    let on = with.clone();
    w.on_open_pins(move || on(&open_pins));
    let on = with.clone();
    w.on_pin_jump(move |id| on(&|c| pin_jump(c, &id)));
    let on = with.clone();
    w.global::<crate::Replies>()
        .on_open(move |id| on(&|c| reply_jump(c, &id)));
    w.on_close_pins(move || with(&close_pins));
}

// ---------------------------------------------------------------- objetivos

/// El destino de un clic derecho a partir del id y el tipo de la fila.
pub fn target_of(s: &Store, id: &str, kind: &str) -> Option<Target> {
    if kind == "dms" || id == DMS_ID {
        return Some(Target::Dms);
    }
    let id: u64 = id.parse().ok()?;
    match kind {
        "server" => s
            .guilds()
            .iter()
            .any(|g| g.id == id)
            .then_some(Target::Guild(id)),
        "category" => s
            .guilds()
            .iter()
            .find(|g| g.channels.iter().any(|c| c.id == id))
            .map(|g| Target::Category(g.id, id)),
        _ => {
            let r = s.channel_ref(id)?;
            Some(Target::Channel(r.guild, id))
        }
    }
}

fn name_of(s: &Store, t: Target) -> String {
    let guild = |g: u64| {
        s.guilds()
            .iter()
            .find(|x| x.id == g)
            .map(|x| display_line(&x.name))
            .unwrap_or_default()
    };
    match t {
        Target::Dms => t!("Mensajes directos").into(),
        Target::Guild(g) => guild(g),
        Target::Category(_, id) | Target::Channel(_, id) => s
            .channel_ref(id)
            .map(|r| display_line(r.name))
            .unwrap_or_default(),
    }
}

/// Canales visibles que cubre el destino (los de una categoría, los de un
/// servidor con sus hilos activos, los MD).
fn channels_of(s: &Store, t: Target) -> Vec<u64> {
    match t {
        Target::Channel(_, id) => vec![id],
        Target::Dms => s.dms().iter().map(|c| c.id).collect(),
        Target::Guild(g) | Target::Category(g, _) => {
            let Some(guild) = s.guilds().iter().find(|x| x.id == g) else {
                return Vec::new();
            };
            let none = |_: &Channel| (false, 0);
            guild_rows(s, &guild.channels, None, &none)
                .into_iter()
                .filter(|row| match t {
                    Target::Category(_, cat) => row.parent.as_str() == cat.to_string(),
                    _ => true,
                })
                .filter(|row| row.kind.as_str() != "category")
                .filter_map(|row| row.id.parse().ok())
                .collect()
        }
    }
}

fn has_unread(s: &Store, t: Target) -> bool {
    match t {
        Target::Dms => {
            let (u, m) = server_read(s, Selection::Dms);
            u || m > 0
        }
        Target::Guild(g) => {
            let (u, m) = server_read(s, Selection::Guild(g));
            u || m > 0
        }
        _ => channels_of(s, t)
            .into_iter()
            .any(|ch| s.unread(ch) || s.mention_count(ch) > 0),
    }
}

/// El silencio propio del destino (sin contar el heredado).
fn own_mute(settings: &Settings, t: Target, now: u64) -> Option<Option<u64>> {
    let (guild, channel) = match t {
        Target::Dms => return None,
        Target::Guild(g) => (Some(g), None),
        Target::Category(g, id) => (Some(g), Some(id)),
        Target::Channel(g, id) => (g, Some(id)),
    };
    let gs = settings.guild(guild)?;
    let mute = match channel {
        None => gs.mute,
        Some(id) => gs.channel(id)?.mute,
    };
    mute.active(now).then_some(mute.end_ms)
}

/// «Silenciado hasta las 21:30» / «… hasta el 19/12/2026 08:00»; vacío si
/// es para siempre.
pub fn until_text(end: Option<u64>, now: u64, offset_min: i32) -> String {
    let Some(end) = end else {
        return String::new();
    };
    let when = format_time(end, now, offset_min, false);
    if when.contains('/') {
        tf!("Silenciado hasta el {}", when)
    } else {
        tf!("Silenciado hasta las {}", when)
    }
}

// --------------------------------------------------------------------- menú

fn open_menu(c: &Controller, id: &str, kind: &str) {
    let now = now_ms();
    let (target, name, unread, mute) = {
        let s = lock(&c.store);
        let Some(t) = target_of(&s, id, kind) else {
            return;
        };
        (
            t,
            name_of(&s, t),
            has_unread(&s, t),
            own_mute(s.settings(), t, now),
        )
    };
    MENU.with(|m| m.borrow_mut().target = Some(target));
    super::servers::menu_opened(c, target);
    super::roles::menu_opened(c, target);
    super::guild_settings::menu_opened(c, target);
    super::social::menu_opened(c, target);
    super::threads::menu_opened(c, target);
    let aside = matches!(target, Target::Channel(_, ch) if super::panes::can_open_aside(c, ch));
    c.window.global::<crate::Panes>().set_menu_aside(aside);
    let w = &c.window;
    w.set_menu_kind(
        match target {
            Target::Dms => "dms",
            Target::Guild(_) => "server",
            Target::Category(..) => "category",
            Target::Channel(..) => "channel",
        }
        .into(),
    );
    w.set_menu_name(name.into());
    w.set_menu_unread(unread);
    w.set_menu_muted(mute.is_some());
    w.set_menu_muted_until(until_text(mute.flatten(), now, c.offset_min).into());
    w.set_menu_open(true);
}

fn close_menu(c: &Controller) {
    MENU.with(|m| m.borrow_mut().target = None);
    c.window.set_menu_open(false);
}

fn menu_action(c: &Controller, action: i32) {
    let Some(target) = MENU.with(|m| m.borrow_mut().target.take()) else {
        return;
    };
    c.window.set_menu_open(false);
    // 71: abrir al lado.
    if action == 71 {
        if let Target::Channel(_, ch) = target {
            super::panes::open_aside(c, ch);
        }
        return;
    }
    // 30–39: roles y permisos.
    if (30..40).contains(&action) {
        super::roles::menu_action(c, target, action);
        return;
    }
    // 40–49: ajustes del servidor y perfil propio en él.
    if (40..50).contains(&action) {
        super::guild_settings::menu_action(c, target, action);
        return;
    }
    // 70: avisos y sonidos propios.
    if action == 70 {
        match target {
            Target::Guild(g) => super::sounds_ui::open_server(c, g),
            Target::Channel(None, ch) => {
                let person = lock(&c.store)
                    .dm(ch)
                    .and_then(|d| d.recipients().first().map(|u| u.id));
                if let Some(person) = person {
                    super::sounds_ui::open_person(c, person);
                }
            }
            _ => {}
        }
        return;
    }
    // 60–69: grupos de MD.
    if (60..70).contains(&action) {
        super::social::menu_action(c, target, action);
        return;
    }
    // 50–59: hilos, foros y búsqueda.
    if (50..60).contains(&action) {
        super::threads::menu_action(c, target, action);
        return;
    }
    // 20–25: crear y gestionar servidores.
    if action >= 20 {
        super::servers::menu_action(c, target, action);
        return;
    }
    if action == 10 {
        mark_read(c, target);
        return;
    }
    let Some(mute) = MuteFor::from_choice(action) else {
        return;
    };
    let (guild, channel) = match target {
        Target::Dms => return,
        Target::Guild(g) => (Some(g), None),
        Target::Category(g, id) => (Some(g), Some(id)),
        Target::Channel(g, id) => (g, Some(id)),
    };
    c.command(UiCommand::MuteTarget {
        guild,
        channel,
        mute,
    });
}

pub(super) fn mark_read(c: &Controller, t: Target) {
    let ids = channels_of(&lock(&c.store), t);
    mark_channels(c, ids);
}

/// Reserva el ack de cada canal con algo sin leer y los manda de una vez
/// (uno solo va por la ruta normal de `MarkRead`).
pub(super) fn mark_channels(c: &Controller, ids: impl IntoIterator<Item = u64>) {
    let now = Instant::now();
    let list: Vec<(u64, u64)> = {
        let mut s = lock(&c.store);
        ids.into_iter()
            .filter_map(|ch| match s.plan_ack(ch, now) {
                Ack::Now(last) => Some((ch, last)),
                Ack::No | Ack::Later(_) => None,
            })
            .collect()
    };
    let cmd = match list.as_slice() {
        [] => return,
        [(channel, message)] => UiCommand::MarkRead {
            channel: *channel,
            message: *message,
        },
        _ => UiCommand::AckBulk(list.clone()),
    };
    if !c.command(cmd) {
        let mut s = lock(&c.store);
        for (ch, _) in list {
            s.ack_failed(ch);
        }
    }
}

/// Esc: el canal abierto queda leído aunque no se haya bajado al final.
fn mark_open_read(c: &Controller) {
    // Bajo el inicio o la pantalla de bloqueo no se ve ningún chat.
    if super::space::covering(c) {
        return;
    }
    let Some(ch) = c.state.borrow().open else {
        return;
    };
    let guild = lock(&c.store).channel_ref(ch).and_then(|r| r.guild);
    mark_read(c, Target::Channel(guild, ch));
}

// --------------------------------------------------------------- navegación

/// Siguiente fila abrible en `dir` (±1) desde `open`; sin dar la vuelta.
/// `rows`: (id, tiene algo sin leer) en el orden de la lista.
pub fn step(rows: &[(u64, bool)], open: Option<u64>, dir: i32, unread_only: bool) -> Option<u64> {
    let ok = |r: &&(u64, bool)| !unread_only || r.1;
    let pos = open.and_then(|o| rows.iter().position(|r| r.0 == o));
    match (pos, dir >= 0) {
        (Some(p), true) => rows[p + 1..].iter().find(ok).map(|r| r.0),
        (Some(p), false) => rows[..p].iter().rev().find(ok).map(|r| r.0),
        (None, true) => rows.iter().find(ok).map(|r| r.0),
        (None, false) => rows.iter().rev().find(ok).map(|r| r.0),
    }
}

const OPENABLE: [&str; 4] = ["text", "announcement", "thread", "dm"];

/// Filas abribles de una selección: (id, sin leer o con menciones), sin
/// las silenciadas cuando se buscan no leídos.
fn nav_rows(s: &Store, sel: Selection, open: Option<u64>, unread_only: bool) -> Vec<(u64, bool)> {
    let read = |c: &Channel| read_of(s, c);
    let rows = match sel {
        Selection::Dms => dm_channel_items(s.dms(), open, &read),
        Selection::Guild(g) => s
            .guilds()
            .iter()
            .find(|x| x.id == g)
            .map(|x| guild_rows(s, &x.channels, open, &read))
            .unwrap_or_default(),
    };
    let now = now_ms();
    let muted = muted_channels(s.settings(), sel, now);
    rows.into_iter()
        .filter(|r| OPENABLE.contains(&r.kind.as_str()))
        .filter_map(|r| {
            let id: u64 = r.id.parse().ok()?;
            let quiet = unread_only
                && (muted.contains(&format!(";{id};"))
                    || (!r.parent.is_empty() && muted.contains(&format!(";{};", r.parent))));
            Some((id, !quiet && (r.unread || r.mentions > 0)))
        })
        .collect()
}

fn nav(c: &Controller, dir: i32, unread_only: bool) {
    let (sel, open) = {
        let st = c.state.borrow();
        (st.selection, st.open)
    };
    let Some(sel) = sel else {
        return;
    };
    let target = {
        let s = lock(&c.store);
        let here = step(
            &nav_rows(&s, sel, open, unread_only),
            open,
            dir,
            unread_only,
        );
        // Sin más no leídos aquí: el primero de los servidores siguientes
        // (o anteriores), en el orden del carril.
        here.or_else(|| {
            if !unread_only {
                return None;
            }
            let mut order: Vec<Selection> = vec![Selection::Dms];
            order.extend(s.guilds().iter().map(|g| Selection::Guild(g.id)));
            let pos = order.iter().position(|x| *x == sel)?;
            let others: Vec<Selection> = if dir >= 0 {
                order[pos + 1..].to_vec()
            } else {
                order[..pos].iter().rev().copied().collect()
            };
            others.into_iter().find_map(|other| {
                let rows = nav_rows(&s, other, None, true);
                step(&rows, None, dir, true)
            })
        })
    };
    if let Some(ch) = target {
        go_to(c, ch);
    }
}

pub(super) fn go_to(c: &Controller, ch: u64) {
    let Some(sel) = channel_selection(&lock(&c.store), ch) else {
        return;
    };
    focus(c, sel);
    c.open(ch);
}

/// Pasa a `sel` sin abrir nada: lo que se abra después lo eligió el usuario.
pub(super) fn focus(c: &Controller, sel: Selection) {
    super::space::leave(c);
    if c.state.borrow().selection != Some(sel) {
        c.select_context(sel);
    }
    let mut st = c.state.borrow_mut();
    st.auto_open = None;
    st.auto_candidates.clear();
}

// ---------------------------------------------------------------- silencios

/// Ids silenciados ahora mismo en `sel` (canales y categorías): ";a;b;".
pub fn muted_channels(settings: &Settings, sel: Selection, now: u64) -> String {
    let guild = match sel {
        Selection::Dms => None,
        Selection::Guild(g) => Some(g),
    };
    let mut out = String::from(";");
    if let Some(gs) = settings.guild(guild) {
        for o in &gs.channel_overrides {
            if o.mute.active(now) {
                out.push_str(&format!("{};", o.channel_id));
            }
        }
    }
    out
}

/// Servidores silenciados ahora mismo: ";a;b;".
pub fn muted_guilds(settings: &Settings, now: u64) -> String {
    let mut out = String::from(";");
    for gs in &settings.guilds {
        if let Some(g) = gs.guild_id
            && gs.mute.active(now)
        {
            out.push_str(&format!("{g};"));
        }
    }
    out
}

/// Fin más cercano de un silencio temporal aún activo.
fn next_mute_end(settings: &Settings, now: u64) -> Option<u64> {
    let ends = |gs: &GuildSettings| {
        std::iter::once(gs.mute)
            .chain(gs.channel_overrides.iter().map(|o| o.mute))
            .filter(|m| m.active(now))
            .filter_map(|m| m.end_ms)
            .collect::<Vec<_>>()
    };
    settings.guilds.iter().flat_map(ends).min()
}

/// Cuando acaba un silencio, las listas se vuelven a pintar.
fn arm_mute_timer(settings: &Settings, now: u64, generation: u64) {
    let Some(end) = next_mute_end(settings, now) else {
        return;
    };
    if MUTE_END.with(|e| e.get()) == end && MUTE_TIMER.with(Timer::running) {
        return;
    }
    MUTE_END.with(|e| e.set(end));
    let wait = Duration::from_millis(end.saturating_sub(now) + 500);
    MUTE_TIMER.with(|t| {
        t.start(TimerMode::SingleShot, wait, move || {
            if let Some(c) = current().filter(|c| c.generation == generation) {
                c.refresh_servers();
                c.refresh_channels();
            }
        });
    });
}

/// Tras rehacer el carril (store ya bloqueado): servidores silenciados y
/// no leídos en el título y la barra de tareas.
pub(super) fn after_servers(c: &Controller, s: &Store, items: &[crate::ServerItem]) {
    let now = now_ms();
    c.window
        .set_muted_servers(muted_guilds(s.settings(), now).into());
    arm_mute_timer(s.settings(), now, c.generation);
    let (unread, mentions) = items.iter().fold((false, 0u32), |(u, m), i| {
        (
            u || i.unread,
            m.saturating_add(u32::try_from(i.mentions).unwrap_or(0)),
        )
    });
    let badge = taskbar::badge(unread, mentions);
    let title = taskbar::title(badge);
    if c.window.get_window_title().as_str() != title {
        c.window.set_window_title(title.into());
    }
    if c.visible.get()
        && let Some(h) = crate::system::native_hwnd(c.window.window())
    {
        taskbar::apply(h, badge);
    }
}

/// Tras rehacer la lista de canales (store ya bloqueado).
pub(super) fn after_channels(c: &Controller, s: &Store, sel: Option<Selection>) {
    let muted = sel.map_or_else(
        || ";".to_owned(),
        |sel| muted_channels(s.settings(), sel, now_ms()),
    );
    if c.window.get_muted_channels().as_str() != muted {
        c.window.set_muted_channels(muted.into());
    }
}

/// La ventana se ocultó: al volver, el botón de la barra de tareas es otro.
pub(super) fn hidden() {
    taskbar::forget();
}

// ------------------------------------------------------------------ fijados

/// La conversación cambió: los fijados de la anterior se cierran.
pub(super) fn conversation_changed(c: &Controller) {
    if MENU.with(|m| m.borrow().pins_channel.is_some()) {
        close_pins(c);
    }
}

fn open_pins(c: &Controller) {
    let Some(ch) = c.state.borrow().open else {
        return;
    };
    MENU.with(|m| {
        let mut m = m.borrow_mut();
        m.pins_channel = Some(ch);
        m.pins.clear();
    });
    let w = &c.window;
    w.set_pins(ModelRc::default());
    w.set_pins_error("".into());
    w.set_pins_loading(true);
    w.set_pins_open(true);
    if !c.command(UiCommand::LoadPins(ch)) {
        w.set_pins_loading(false);
        w.set_pins_error(t!("No se pudieron pedir los fijados.").into());
    }
}

pub(super) fn close_pins(c: &Controller) {
    MENU.with(|m| {
        let mut m = m.borrow_mut();
        m.pins_channel = None;
        m.pins = Vec::new();
    });
    let w = &c.window;
    w.set_pins_open(false);
    w.set_pins_loading(false);
    // Suelta las filas.
    w.set_pins(ModelRc::default());
}

/// Fila del panel de un fijado.
pub fn pin_item(p: &Pin, now: u64, offset_min: i32) -> PinItem {
    PinItem {
        id: p.id.to_string().into(),
        author: p.author.as_str().into(),
        time: format_time(p.ms, now, offset_min, false).into(),
        text: p.text.as_str().into(),
    }
}

/// `true` si la actualización era de este módulo.
pub(super) fn on_update(c: &Controller, u: &UiUpdate) -> bool {
    let UiUpdate::Pins { channel, pins } = u else {
        return false;
    };
    if MENU.with(|m| m.borrow().pins_channel) != Some(*channel) {
        return true;
    }
    let w = &c.window;
    w.set_pins_loading(false);
    match pins {
        Some(list) => {
            let now = now_ms();
            let rows: Vec<PinItem> = list
                .iter()
                .map(|p| PinItem {
                    text: super::extras::masked(c, &p.text).into(),
                    ..pin_item(p, now, c.offset_min)
                })
                .collect();
            MENU.with(|m| m.borrow_mut().pins = list.iter().map(|p| p.id).collect());
            w.set_pins(ModelRc::from(Rc::new(VecModel::from(rows))));
        }
        None => w.set_pins_error(t!("No se pudieron cargar los mensajes fijados.").into()),
    }
    true
}

fn pin_jump(c: &Controller, id: &str) {
    close_pins(c);
    let open = c.state.borrow().open;
    if let (Some(ch), Ok(id)) = (open, id.parse()) {
        super::search::jump(c, ch, id);
    }
}

/// Al mensaje original de la respuesta `id`.
fn reply_jump(c: &Controller, id: &str) {
    let (Some(ch), Ok(id)) = (c.state.borrow().open, id.parse::<u64>()) else {
        return;
    };
    let original = {
        let s = lock(&c.store);
        s.messages(ch)
            .iter()
            .find(|m| m.id == id)
            .and_then(|m| m.referenced_id)
    };
    if let Some(original) = original {
        super::search::jump(c, ch, original);
    }
}

/// Guion del app mock (capturas sin clics).
#[allow(dead_code, reason = "solo lo usa el app mock")]
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AppScript {
    /// Menú de un servidor del carril, en (x, y).
    ServerMenu(u64, f32, f32),
    /// Menú de un canal, en (x, y).
    ChannelMenu(u64, f32, f32),
    /// Silencia un canal (opción 0–5 del menú).
    MuteChannel(u64, i32),
    Settings,
    Pins,
    Zoom(i32),
    /// Cambia una preferencia de la app (`AppPrefs.toggle`: "compact"…).
    Toggle(&'static str),
}

#[allow(dead_code)]
pub fn app_script(a: AppScript) {
    let Some(c) = current() else {
        return;
    };
    let w = &c.window;
    match a {
        AppScript::ServerMenu(id, x, y) | AppScript::ChannelMenu(id, x, y) => {
            w.set_menu_x(x);
            w.set_menu_y(y);
            let kind = if matches!(a, AppScript::ServerMenu(..)) {
                "server"
            } else {
                "channel"
            };
            open_menu(&c, &id.to_string(), kind);
        }
        AppScript::MuteChannel(id, choice) => {
            let guild = lock(&c.store).channel_ref(id).and_then(|r| r.guild);
            MENU.with(|m| m.borrow_mut().target = Some(Target::Channel(guild, id)));
            menu_action(&c, choice);
        }
        AppScript::Settings => w.invoke_open_settings(),
        AppScript::Pins => open_pins(&c),
        AppScript::Zoom(d) => w.global::<crate::AppPrefs>().invoke_zoom_step(d),
        AppScript::Toggle(k) => w.global::<crate::AppPrefs>().invoke_toggle(k.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dl_core::model::{ChannelOverride, Mute};

    #[test]
    fn step_moves_without_wrapping_and_skips_read_rows() {
        let rows = [(1, false), (2, true), (3, false), (4, true)];
        assert_eq!(step(&rows, Some(1), 1, false), Some(2));
        assert_eq!(step(&rows, Some(1), -1, false), None);
        assert_eq!(step(&rows, Some(4), 1, false), None);
        assert_eq!(step(&rows, Some(3), -1, false), Some(2));
        assert_eq!(step(&rows, Some(2), 1, true), Some(4));
        assert_eq!(step(&rows, Some(4), -1, true), Some(2));
        assert_eq!(step(&rows, Some(4), 1, true), None);
        // Nada abierto: el primero o el último.
        assert_eq!(step(&rows, None, 1, true), Some(2));
        assert_eq!(step(&rows, None, -1, false), Some(4));
        assert_eq!(step(&[], Some(1), 1, false), None);
    }

    fn settings() -> Settings {
        let mute = |end: Option<u64>| Mute {
            muted: true,
            end_ms: end,
        };
        Settings {
            guilds: vec![
                GuildSettings {
                    guild_id: Some(9),
                    mute: mute(Some(5_000)),
                    channel_overrides: vec![
                        ChannelOverride {
                            channel_id: 5,
                            mute: mute(None),
                            level: None,
                        },
                        ChannelOverride {
                            channel_id: 6,
                            mute: mute(Some(1_000)),
                            level: None,
                        },
                        ChannelOverride {
                            channel_id: 7,
                            mute: Mute::default(),
                            level: None,
                        },
                    ],
                    ..Default::default()
                },
                GuildSettings {
                    guild_id: Some(10),
                    mute: Mute::default(),
                    ..Default::default()
                },
            ],
            unreadable: false,
        }
    }

    #[test]
    fn muted_ids_follow_active_mutes() {
        let s = settings();
        assert_eq!(muted_channels(&s, Selection::Guild(9), 500), ";5;6;");
        // El silencio de 6 acabó.
        assert_eq!(muted_channels(&s, Selection::Guild(9), 2_000), ";5;");
        assert_eq!(muted_channels(&s, Selection::Guild(10), 0), ";");
        assert_eq!(muted_channels(&s, Selection::Dms, 0), ";");
        assert_eq!(muted_guilds(&s, 500), ";9;");
        assert_eq!(muted_guilds(&s, 6_000), ";");
        assert_eq!(next_mute_end(&s, 500), Some(1_000));
        assert_eq!(next_mute_end(&s, 2_000), Some(5_000));
        assert_eq!(next_mute_end(&s, 6_000), None);
    }

    #[test]
    fn own_mute_reads_guild_and_channel_but_not_dms() {
        let s = settings();
        assert_eq!(own_mute(&s, Target::Guild(9), 500), Some(Some(5_000)));
        assert_eq!(own_mute(&s, Target::Channel(Some(9), 5), 500), Some(None));
        assert_eq!(own_mute(&s, Target::Channel(Some(9), 7), 500), None);
        assert_eq!(own_mute(&s, Target::Category(9, 6), 2_000), None);
        assert_eq!(own_mute(&s, Target::Dms, 0), None);
        assert_eq!(own_mute(&s, Target::Guild(10), 0), None);
    }

    #[test]
    fn until_text_names_the_hour_or_the_date() {
        let day = 86_400_000u64;
        let now = 20_000 * day + 10 * 3_600_000;
        assert_eq!(until_text(None, now, 0), "");
        assert_eq!(
            until_text(Some(now + 3_600_000), now, 0),
            "Silenciado hasta las 11:00"
        );
        let later = until_text(Some(now + day), now, 0);
        assert!(later.starts_with("Silenciado hasta el "), "{later}");
    }
}
