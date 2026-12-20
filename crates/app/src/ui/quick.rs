//! Buscador rápido (Ctrl+K): reúne servidores, canales, hilos activos, MD
//! y personas conocidas al abrir, puntúa con `crate::switcher` en cada
//! pulsación y abre lo elegido con los mismos caminos que la lista de
//! canales y «Nuevo mensaje directo».
//!
//! Memoria: las entradas solo existen mientras el diálogo está abierto; al
//! cerrar se sueltan y queda únicamente la lista de recientes (20 ids).

use std::cell::RefCell;
use std::cmp::Reverse;
use std::rc::Rc;

use dl_core::model::ChannelKind;
use dl_core::store::Store;
use dl_core::text::display_line;
use slint::{ModelRc, SharedString, VecModel};

use super::{Controller, Selection, current, guild_rows, initials, lock, sync_model};
use crate::SuggestItem;
use crate::bridge::UiCommand;
use crate::switcher::{Entry, Kind, MAX_RESULTS, Recent, search};

/// Personas sacadas de los mensajes en caché, como mucho.
const MAX_USERS: usize = 200;

#[derive(Default)]
struct Quick {
    model: Rc<VecModel<SuggestItem>>,
    /// Lo que se puede abrir; vacío con el diálogo cerrado.
    entries: Vec<Entry>,
    /// Índices de `entries` en el orden del modelo.
    shown: Vec<usize>,
    recent: Recent,
}

thread_local! {
    static QUICK: RefCell<Quick> = RefCell::default();
}

pub(super) fn connect(ctrl: &Rc<Controller>) {
    let model = QUICK.with(|q| {
        let mut q = q.borrow_mut();
        // Otra sesión (otra cuenta, quizá): nada de la anterior.
        *q = Quick::default();
        Rc::clone(&q.model)
    });
    let w = &ctrl.window;
    w.set_switcher_items(ModelRc::from(model));
    let weak = Rc::downgrade(ctrl);
    let with = move |f: &dyn Fn(&Controller)| {
        if let Some(c) = weak.upgrade() {
            f(&c);
        }
    };
    let on = with.clone();
    w.on_open_switcher(move || on(&open));
    let on = with.clone();
    w.on_switcher_search(move |text| on(&|_| refresh(&text)));
    let on = with.clone();
    w.on_switcher_chosen(move |i| on(&|c| chosen(c, usize::try_from(i).unwrap_or(usize::MAX))));
    w.on_close_switcher(move || with(&close));
}

/// Una conversación se abrió: sube a «recientes».
pub(super) fn visited(ch: u64) {
    QUICK.with(|q| q.borrow_mut().recent.visit(ch));
}

fn open(c: &Controller) {
    let entries = entries(&lock(&c.store));
    QUICK.with(|q| q.borrow_mut().entries = entries);
    refresh("");
    c.window.set_switcher_open(true);
}

fn close(c: &Controller) {
    c.window.set_switcher_open(false);
    QUICK.with(|q| {
        let mut q = q.borrow_mut();
        q.entries = Vec::new();
        q.shown = Vec::new();
        q.model.set_vec(Vec::new());
    });
}

fn refresh(text: &str) {
    QUICK.with(|q| {
        let mut q = q.borrow_mut();
        let shown = search(&q.entries, text, &q.recent.ids(), MAX_RESULTS);
        let items: Vec<SuggestItem> = shown.iter().map(|&i| item(&q.entries[i])).collect();
        q.shown = shown;
        sync_model(&q.model, items);
    });
}

fn item(e: &Entry) -> SuggestItem {
    let insert = match e.kind {
        Kind::Dm | Kind::Group | Kind::User | Kind::Server => {
            initials(&e.name).chars().take(2).collect::<String>()
        }
        _ => String::new(),
    };
    SuggestItem {
        kind: e.kind.name().into(),
        label: e.name.as_str().into(),
        detail: e.context.as_str().into(),
        insert: insert.into(),
        image: slint::Image::default(),
    }
}

/// Todo lo que el buscador ofrece, en el orden de reposo: MD por actividad,
/// luego cada servidor con sus canales (orden de la lista) y, al final, las
/// personas vistas en los mensajes en caché que no tienen MD abierto.
fn entries(s: &Store) -> Vec<Entry> {
    let me = s.me().id;
    let mut out = Vec::new();
    let mut dms: Vec<_> = s.dms().iter().filter(|c| s.channel_visible(c.id)).collect();
    dms.sort_by_key(|c| Reverse(c.last_message_id.unwrap_or(c.id)));
    let mut seen = vec![me];
    for c in dms {
        let group = c.kind == ChannelKind::GroupDm;
        if let Some((user, _)) = c.dm_avatar() {
            seen.push(*user);
        }
        out.push(Entry {
            kind: if group { Kind::Group } else { Kind::Dm },
            id: c.id,
            name: display_line(&c.name),
            context: if group {
                t!("Grupo")
            } else {
                t!("Mensaje directo")
            }
            .into(),
        });
    }
    let none = |_: &dl_core::model::Channel| (false, 0);
    let mut users: Vec<Entry> = Vec::new();
    for g in s.guilds() {
        let guild = display_line(&g.name);
        out.push(Entry {
            kind: Kind::Server,
            id: g.id,
            name: guild.clone(),
            context: String::new(),
        });
        for row in guild_rows(s, &g.channels, None, &none) {
            let kind = match row.kind.as_str() {
                "text" | "announcement" => Kind::Text,
                "voice" => Kind::Voice,
                "thread" => Kind::Thread,
                _ => continue,
            };
            let Ok(id) = row.id.parse::<u64>() else {
                continue;
            };
            out.push(Entry {
                kind,
                id,
                name: row.name.to_string(),
                context: guild.clone(),
            });
            if kind == Kind::Voice {
                continue;
            }
            for m in s.messages(id).iter().rev() {
                if users.len() >= MAX_USERS {
                    break;
                }
                if seen.contains(&m.author.id) {
                    continue;
                }
                seen.push(m.author.id);
                users.push(Entry {
                    kind: Kind::User,
                    id: m.author.id,
                    name: display_line(m.author.display_name()),
                    context: guild.clone(),
                });
            }
        }
    }
    out.extend(users);
    out
}

fn chosen(c: &Controller, index: usize) {
    let entry = QUICK.with(|q| {
        let q = q.borrow();
        q.shown.get(index).and_then(|&i| q.entries.get(i)).cloned()
    });
    let Some(e) = entry else {
        return;
    };
    close(c);
    match e.kind {
        Kind::Server => c.select(Selection::Guild(e.id)),
        Kind::Text | Kind::Thread | Kind::Dm | Kind::Group => open_channel(c, e.id),
        Kind::Voice => {
            // Como un clic en la lista: muestra el servidor y entra.
            let guild = lock(&c.store).channel_ref(e.id).and_then(|r| r.guild);
            if let Some(g) = guild
                && c.state.borrow().selection != Some(Selection::Guild(g))
            {
                c.select(Selection::Guild(g));
            }
            c.join_voice(e.id);
        }
        Kind::User => {
            // El MD ya existe: se abre; si no, el mismo flujo que
            // «Nuevo mensaje directo» (Discord lo crea y llega DmOpened).
            let existing = lock(&c.store)
                .dms()
                .iter()
                .find(|d| d.kind == ChannelKind::Dm && d.dm_avatar().is_some_and(|a| a.0 == e.id))
                .map(|d| d.id);
            match existing {
                Some(ch) => c.dm_opened(ch),
                None => {
                    c.command(UiCommand::OpenDm(e.id));
                }
            }
        }
    }
}

/// Selecciona el servidor (o los MD) del canal y lo abre, con el foco en
/// el editor.
fn open_channel(c: &Controller, ch: u64) {
    let sel = super::channel_selection(&lock(&c.store), ch);
    let Some(sel) = sel else {
        return;
    };
    if c.state.borrow().selection != Some(sel) {
        c.select_context(sel);
    }
    {
        let mut st = c.state.borrow_mut();
        st.auto_open = None;
        st.auto_candidates.clear();
    }
    c.open(ch);
    c.window.invoke_focus_composer();
}

/// Para la app falsa: abre el buscador con este texto escrito.
#[allow(dead_code)]
pub fn quick_script(text: &'static str) {
    let Some(c) = current() else { return };
    open(&c);
    c.window.set_switcher_preset(SharedString::from(text));
    refresh(text);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_cover_servers_channels_threads_and_dms() {
        let ready = serde_json::json!({
            "user": {"id": 1, "username": "me"}, "session_id": "s",
            "resume_gateway_url": "wss://x.invalid",
            "private_channels": [{
                "id": "50", "type": 1, "last_message_id": "60",
                "recipients": [{"id": "2", "username": "ana", "global_name": "Ana", "avatar": "h"}]
            }],
            "guilds": [{"id": 9, "name": "Rustaceos", "channels": [
                {"id": 10, "type": 4, "name": "charla", "position": 0},
                {"id": 11, "type": 0, "name": "general", "position": 0, "parent_id": "10"},
                {"id": 12, "type": 2, "name": "Sala", "position": 1, "parent_id": "10"}
            ], "threads": [
                {"id": 20, "type": 11, "parent_id": "11", "name": "dudas"},
                {"id": 22, "type": 11, "parent_id": "11", "name": "viejo",
                 "thread_metadata": {"archived": true}}
            ]}]
        });
        let mut s = Store::new();
        s.apply_ready(&serde_json::value::to_raw_value(&ready).unwrap())
            .unwrap();
        let list = entries(&s);
        let got: Vec<(Kind, u64, &str)> = list
            .iter()
            .map(|e| (e.kind, e.id, e.name.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                (Kind::Dm, 50, "Ana"),
                (Kind::Server, 9, "Rustaceos"),
                (Kind::Text, 11, "general"),
                (Kind::Thread, 20, "dudas"),
                (Kind::Voice, 12, "Sala"),
            ]
        );
        // Los canales llevan el servidor al lado; la categoría y el hilo
        // archivado no salen.
        assert_eq!(list[2].context, "Rustaceos");
    }
}
