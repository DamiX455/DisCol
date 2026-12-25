//! Barra lateral: carpetas de servidores, banner del servidor, lista de
//! canales plegada a iconos, ancho de las columnas y barras que se esconden
//! solas.
//!
//! Las carpetas son las de la cuenta (`Store::folders`) y aquí solo se leen;
//! cuáles están abiertas y si la lista está plegada es cosa de este PC
//! (`lateral.ini`, sin secretos). Los servidores de una carpeta cerrada
//! siguen en el modelo con `hidden`, para que abra y cierre con animación,
//! pero su icono no se descarga hasta abrirla.

use std::collections::HashSet;
use std::path::PathBuf;

use dl_core::folders::GuildFolder;
use i_slint_core::window::WindowInner;

use super::*;
use crate::Sidebar;

/// Delante del id de una carpeta en `ServerItem::id`.
const FOLDER: &str = "carpeta:";
/// Lado de cada icono del mosaico.
const MINI_SIDE: u32 = 18;
/// El banner que se ve: el ancho de la lista y la proporción de Discord.
const BANNER_BOX: (f32, f32) = (240., 135.);
/// Letras de un canal en la lista plegada.
const SHORT_NAME: usize = 3;

// ------------------------------------------------------------ preferencias

/// Anchos de fábrica y límites (px lógicos), los mismos que `Sidebar`.
const FACTORY: f32 = 240.;
const CHANNELS: (f32, f32) = (200., 420.);
const MEMBERS: (f32, f32) = (160., 420.);
/// Lo que tarda en esconderse una barra (ms): de fábrica y límites.
const DELAY: i64 = 600;
const DELAYS: (i64, i64) = (200, 3000);

/// Dos chats en paralelo, para recordarlos al cerrar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Pair {
    pub main: u64,
    pub second: u64,
    /// El segundo está a la izquierda.
    pub flipped: bool,
}

#[derive(Debug, Clone, PartialEq)]
struct Prefs {
    folded: bool,
    offline_folded: bool,
    /// Ids de las carpetas abiertas.
    open: Vec<u64>,
    channels: f32,
    members: f32,
    /// Parte del primer chat, de los dos en paralelo.
    split: f32,
    auto_left: bool,
    auto_right: bool,
    delay: i64,
    pair: Option<Pair>,
}

impl Default for Prefs {
    fn default() -> Prefs {
        Prefs {
            folded: false,
            offline_folded: true,
            open: Vec::new(),
            channels: FACTORY,
            members: FACTORY,
            split: 0.5,
            auto_left: false,
            auto_right: false,
            delay: DELAY,
            pair: None,
        }
    }
}

/// Un número del archivo dentro de sus límites, o el de fábrica.
fn within(v: &str, (min, max): (f32, f32), factory: f32) -> f32 {
    v.parse()
        .ok()
        .filter(|n: &f32| n.is_finite())
        .map_or(factory, |n| n.clamp(min, max))
}

impl Prefs {
    fn parse(s: &str) -> Prefs {
        let mut p = Prefs::default();
        for (k, v) in s.lines().filter_map(|l| l.split_once('=')) {
            match k.trim() {
                "plegada" => p.folded = v.trim() == "1",
                "abiertas" => {
                    p.open = v
                        .split(',')
                        .filter_map(|id| id.trim().parse().ok())
                        .take(dl_core::store::MAX_GUILDS)
                        .collect();
                }
                "canales" => p.channels = within(v.trim(), CHANNELS, FACTORY),
                "miembros" => p.members = within(v.trim(), MEMBERS, FACTORY),
                "reparto" => p.split = within(v.trim(), (0.1, 0.9), 0.5),
                "esconder-canales" => p.auto_left = v.trim() == "1",
                "plegar-desconectados" => p.offline_folded = v.trim() != "0",
                "esconder-miembros" => p.auto_right = v.trim() == "1",
                "retardo" => {
                    p.delay = v
                        .trim()
                        .parse()
                        .map_or(DELAY, |n: i64| n.clamp(DELAYS.0, DELAYS.1));
                }
                "dos-chats" => {
                    let mut part = v.trim().split(',');
                    let mut id = || part.next()?.trim().parse().ok().filter(|&id| id != 0);
                    if let (Some(main), Some(second)) = (id(), id())
                        && main != second
                    {
                        let flipped = part.next() == Some("1");
                        p.pair = Some(Pair {
                            main,
                            second,
                            flipped,
                        });
                    }
                }
                _ => {}
            }
        }
        p
    }

    fn to_text(&self) -> String {
        let open: Vec<String> = self.open.iter().map(u64::to_string).collect();
        let mut text = format!(
            "plegada={}\nabiertas={}\ncanales={:.0}\nmiembros={:.0}\nreparto={:.3}\n\
             esconder-canales={}\nesconder-miembros={}\nretardo={}\n",
            u8::from(self.folded),
            open.join(","),
            self.channels,
            self.members,
            self.split,
            u8::from(self.auto_left),
            u8::from(self.auto_right),
            self.delay,
        );
        text.push_str(&format!(
            "plegar-desconectados={}\n",
            u8::from(self.offline_folded)
        ));
        if let Some(p) = self.pair {
            text.push_str(&format!(
                "dos-chats={},{},{}\n",
                p.main,
                p.second,
                u8::from(p.flipped)
            ));
        }
        text
    }
}

fn path() -> Option<PathBuf> {
    // Las pruebas y la app falsa no tocan las preferencias reales.
    if crate::prefs::is_volatile() {
        return None;
    }
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(
        PathBuf::from(base)
            .join("DiscordLigero")
            .join("lateral.ini"),
    )
}

#[derive(Default)]
struct State {
    /// `None` hasta leer el archivo la primera vez.
    prefs: Option<Prefs>,
    /// El banner que se ve o se está pidiendo.
    banner: Option<ImageKey>,
    selection: Option<Selection>,
    /// Última posición del ratón (px lógicos), solo con `watching`.
    pointer: Option<(f32, f32)>,
    calls: HashMap<u64, Instant>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

fn prefs<T>(f: impl FnOnce(&mut Prefs) -> T) -> T {
    STATE.with_borrow_mut(|s| {
        f(s.prefs.get_or_insert_with(|| {
            path()
                .and_then(|p| std::fs::read_to_string(p).ok())
                .map(|s| Prefs::parse(&s))
                .unwrap_or_default()
        }))
    })
}

fn save() {
    let (Some(path), text) = (path(), prefs(|p| p.to_text())) else {
        return;
    };
    let saved = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(&path, text));
    if let Err(e) = saved {
        eprintln!("ui: no se pudo guardar el estado de la barra lateral: {e}");
    }
}

/// Los dos chats que había al cerrar.
pub(super) fn pair() -> Option<Pair> {
    prefs(|p| p.pair)
}

/// Recuerda los dos chats (`None`: uno solo). Solo escribe si cambia.
pub(super) fn set_pair(pair: Option<Pair>) {
    if prefs(|p| std::mem::replace(&mut p.pair, pair) != pair) {
        save();
    }
}

// ------------------------------------------------------- anchos y bordes

/// El ratón sobre cada barra: hasta `left` y desde `right` (px de la
/// ventana). Fuera de la ventana, en ninguna.
fn hot(x: Option<f32>, left: f32, right: f32, width: f32) -> (bool, bool) {
    match x {
        Some(x) if x >= 0. && x <= width => (x < left, right < width && x >= right),
        _ => (false, false),
    }
}

/// Hay que seguir al ratón: alguna barra se esconde sola o hay dos chats.
fn watching(c: &Controller) -> bool {
    prefs(|p| p.auto_left || p.auto_right) || panes::split(c)
}

/// Un evento de la ventana, antes que Slint. Sin barras que se escondan ni
/// dos chats no hace nada.
pub(super) fn input(c: &Controller, event: &WindowEvent) {
    match event {
        WindowEvent::CursorMoved { position, .. } if watching(c) => {
            let scale = c.window.window().scale_factor().max(0.1) as f64;
            pointer(
                c,
                Some(((position.x / scale) as f32, (position.y / scale) as f32)),
            );
        }
        WindowEvent::CursorLeft { .. } if watching(c) => pointer(c, None),
        WindowEvent::MouseInput {
            state: ElementState::Pressed,
            ..
        } => {
            if let Some((x, y)) = STATE.with_borrow(|s| s.pointer) {
                panes::pressed(c, x, y);
            }
        }
        _ => {}
    }
}

/// El ratón está en `at` (px lógicos de la ventana).
pub(super) fn pointer(c: &Controller, at: Option<(f32, f32)>) {
    STATE.with_borrow_mut(|s| s.pointer = at);
    let w = &c.window;
    let x = at.map(|p| p.0).filter(|_| !w.get_covered());
    let (left, right) = hot(x, w.get_left_zone(), w.get_right_zone(), width(c));
    let g = w.global::<Sidebar>();
    if g.get_hot_left() != left {
        g.set_hot_left(left);
    }
    if g.get_hot_right() != right {
        g.set_hot_right(right);
    }
}

fn width(c: &Controller) -> f32 {
    let w = c.window.window();
    w.size().to_logical(w.scale_factor()).width
}

/// Un menú desplegado o el teclado dentro de la barra: no se esconde.
fn busy(c: &Controller, right: bool) -> bool {
    let inner = WindowInner::from_pub(c.window.window());
    if !inner.active_popups().is_empty() {
        return true;
    }
    let Some(item) = inner.focus_item.borrow().upgrade() else {
        return false;
    };
    let g = item.geometry();
    let from = item.map_to_window(g.origin).x;
    if right {
        from >= c.window.get_right_zone()
    } else {
        // La ventana entera también tiene el foco a veces: esa no cuenta.
        from + g.size.width <= c.window.get_left_zone()
    }
}

fn connect_columns(c: &Rc<Controller>) {
    let g = c.window.global::<Sidebar>();
    prefs(|p| {
        g.set_channels_width(p.channels);
        g.set_members_width(p.members);
        g.set_split(p.split);
        g.set_auto_left(p.auto_left);
        g.set_auto_right(p.auto_right);
        g.set_auto_delay(p.delay);
    });
    g.on_resized(|| {
        let Some(c) = current() else { return };
        let g = c.window.global::<Sidebar>();
        let new = (g.get_channels_width(), g.get_members_width(), g.get_split());
        let changed = prefs(|p| {
            let old = (p.channels, p.members, p.split);
            (p.channels, p.members, p.split) = new;
            old != new
        });
        if changed {
            save();
        }
    });
    g.on_set_auto(|which, on| {
        let Some(c) = current() else { return };
        let g = c.window.global::<Sidebar>();
        prefs(|p| match which.as_str() {
            "left" => p.auto_left = on,
            _ => p.auto_right = on,
        });
        save();
        g.set_auto_left(prefs(|p| p.auto_left));
        g.set_auto_right(prefs(|p| p.auto_right));
        g.set_shown_left(false);
        g.set_shown_right(false);
    });
    g.on_set_delay(|ms| {
        let Some(c) = current() else { return };
        let ms = i64::from(ms).clamp(DELAYS.0, DELAYS.1);
        if prefs(|p| std::mem::replace(&mut p.delay, ms) != ms) {
            save();
            c.window.global::<Sidebar>().set_auto_delay(ms);
        }
    });
    g.on_busy(|right| current().is_some_and(|c| busy(&c, right)));
}

pub(super) fn connect(c: &Rc<Controller>) {
    connect_columns(c);
    let g = c.window.global::<Sidebar>();
    g.set_folded(prefs(|p| p.folded));
    g.set_offline_folded(prefs(|p| p.offline_folded));
    g.on_toggle_offline(|| {
        let Some(c) = current() else { return };
        let folded = prefs(|p| {
            p.offline_folded = !p.offline_folded;
            p.offline_folded
        });
        c.window.global::<Sidebar>().set_offline_folded(folded);
        save();
    });
    STATE.with_borrow_mut(|s| s.calls = HashMap::new());
    g.on_voice_minutes(|id| {
        id.parse::<u64>()
            .ok()
            .and_then(|id| STATE.with_borrow(|s| s.calls.get(&id).map(|at| minutes(at.elapsed()))))
            .unwrap_or_default()
    });
    g.on_fold(|on| {
        prefs(|p| p.folded = on);
        save();
        if let Some(c) = current() {
            c.window.global::<Sidebar>().set_folded(on);
            // Nombres cortos y banner.
            c.refresh_channels();
        }
    });
}

// ---------------------------------------------------------------- carpetas

/// Un clic en el carril: `true` si era una carpeta (la abre o la cierra).
pub(super) fn toggle_folder(c: &Controller, id: &str) -> bool {
    let Some(id) = id.strip_prefix(FOLDER) else {
        return false;
    };
    if let Ok(id) = id.parse::<u64>() {
        prefs(|p| {
            let before = p.open.len();
            p.open.retain(|&o| o != id);
            if p.open.len() == before {
                p.open.push(id);
            }
        });
        save();
        c.refresh_servers();
    }
    true
}

/// Servidores dentro de una carpeta cerrada.
pub(super) fn closed_guilds(s: &Store) -> HashSet<u64> {
    prefs(|p| {
        s.folders()
            .iter()
            .filter(|f| f.id.is_some_and(|id| !p.open.contains(&id)))
            .flat_map(|f| f.guilds.iter().copied())
            .collect()
    })
}

/// Las filas del carril (MD y servidores) en el orden de la cuenta, con la
/// cabecera de cada carpeta. Un servidor que no está en la lista (recién
/// añadido) va arriba, como en Discord.
fn arrange(
    items: Vec<ServerItem>,
    folders: &[GuildFolder],
    open: &dyn Fn(u64) -> bool,
) -> Vec<ServerItem> {
    let listed: HashSet<u64> = folders
        .iter()
        .flat_map(|f| f.guilds.iter().copied())
        .collect();
    let mut out = Vec::with_capacity(items.len() + folders.len());
    let mut pool: HashMap<u64, ServerItem> = HashMap::new();
    for item in items {
        match item.id.parse::<u64>() {
            Ok(id) if listed.contains(&id) => {
                pool.insert(id, item);
            }
            _ => out.push(item),
        }
    }
    for f in folders {
        let mut inside: Vec<ServerItem> =
            f.guilds.iter().filter_map(|id| pool.remove(id)).collect();
        let Some(id) = f.id.filter(|_| !inside.is_empty()) else {
            out.append(&mut inside);
            continue;
        };
        let open = open(id);
        let (has_tint, tint) = match f.color {
            Some(c) => (true, slint::Color::from_argb_encoded(0xFF00_0000 | c)),
            None => (false, slint::Color::default()),
        };
        // Cerrada resume lo de dentro; abierta, cada uno lleva lo suyo.
        let closed = |any: bool| !open && any;
        out.push(ServerItem {
            id: format!("{FOLDER}{id}").into(),
            name: if f.name.is_empty() {
                t!("Carpeta").into()
            } else {
                display_line(&f.name).into()
            },
            unread: closed(inside.iter().any(|i| i.unread)),
            selected: closed(inside.iter().any(|i| i.selected)),
            mentions: if open {
                0
            } else {
                inside
                    .iter()
                    .fold(0, |n: i32, i| n.saturating_add(i.mentions))
            },
            folder: true,
            open,
            has_tint,
            tint,
            ..Default::default()
        });
        let last = inside.len() - 1;
        out.extend(inside.into_iter().enumerate().map(|(i, item)| ServerItem {
            inside: true,
            hidden: !open,
            last: i == last,
            has_tint,
            tint,
            ..item
        }));
    }
    out
}

/// [`arrange`] con el estado guardado y el mosaico de las cerradas.
pub(super) fn with_folders(
    c: &Controller,
    s: &Store,
    items: Vec<ServerItem>,
    wanted: &mut Vec<ImageReq>,
) -> Vec<ServerItem> {
    if s.folders().is_empty() {
        return items;
    }
    let mut items = prefs(|p| arrange(items, s.folders(), &|id| p.open.contains(&id)));
    let scale = c.scale();
    let mut cache = c.images.borrow_mut();
    for at in 0..items.len() {
        if !items[at].folder || items[at].open {
            continue;
        }
        // Las cuatro filas que siguen a la cabecera (todas suyas).
        let inside: Vec<(u64, SharedString)> = items[at + 1..]
            .iter()
            .take_while(|i| i.inside && !i.folder)
            .take(4)
            .filter_map(|i| Some((i.id.parse().ok()?, i.initials.clone())))
            .collect();
        let mut mini = inside.into_iter().map(|(id, initials)| {
            let hash = s
                .guilds()
                .iter()
                .find(|g| g.id == id)
                .and_then(|g| g.icon.as_deref());
            let req = hash.and_then(|h| guild_icon_side(id, h, MINI_SIDE, scale));
            let icon = match req.as_ref().map(|r| cache.get(&r.key)) {
                Some(Some(px)) => px.image(),
                _ => {
                    wanted.extend(req);
                    slint::Image::default()
                }
            };
            crate::MiniServer { icon, initials }
        });
        let item = &mut items[at];
        for slot in [
            &mut item.mini_a,
            &mut item.mini_b,
            &mut item.mini_c,
            &mut item.mini_d,
        ] {
            if let Some(m) = mini.next() {
                *slot = m;
            }
        }
    }
    items
}

// ------------------------------------------------------------------ canales

/// Nombre de un canal en la lista plegada: sus primeras letras, sin emojis
/// ni separadores («💬・general» → «gen»).
fn short_name(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_alphanumeric())
        .take(SHORT_NAME)
        .collect()
}

/// Índice del grupo real de Discord, independiente del idioma y de los nombres de roles.
fn offline_index(rows: &[dl_core::member_list::Row]) -> i32 {
    use dl_core::member_list::{Group, Row};
    rows.iter()
        .position(|row| {
            matches!(
                row,
                Row::Group {
                    group: Group::Offline,
                    ..
                }
            )
        })
        .and_then(|i| i32::try_from(i).ok())
        .unwrap_or(-1)
}

pub(super) fn sync_offline(c: &Controller, store: &Store) {
    let context = members::context_of(store, c.state.borrow().open);
    let index = store
        .member_list()
        .filter(|l| {
            context
                == Some(members::Context::Guild {
                    guild: l.guild,
                    channel: l.channel,
                })
        })
        .map_or(-1, |l| offline_index(&l.rows));
    c.window.global::<Sidebar>().set_offline_index(index);
}

// Discord no entrega la hora de inicio de las salas de servidor.
// Conserva la primera observación al cambiar de servidor, incluso sin reloj visible.
fn minutes(age: Duration) -> i32 {
    i32::try_from(age.as_secs() / 60).unwrap_or(i32::MAX)
}

fn observe(calls: &mut HashMap<u64, Instant>, channel: u64, occupied: bool, now: Instant) {
    if !occupied {
        calls.remove(&channel);
    } else if !calls.contains_key(&channel) {
        if calls.len() >= 512
            && let Some((&old, _)) = calls.iter().min_by_key(|(_, at)| **at)
        {
            calls.remove(&old);
        }
        calls.insert(channel, now);
    }
}

pub(super) fn voice_changed(channel: u64, occupied: bool) {
    STATE.with_borrow_mut(|s| observe(&mut s.calls, channel, occupied, Instant::now()));
}

/// Con la lista plegada, cada canal lleva su nombre corto.
pub(super) fn dress(items: &mut [ChannelItem]) {
    for item in items.iter().filter(|i| i.kind == "voice") {
        if let Ok(channel) = item.id.parse() {
            voice_changed(channel, item.members.row_count() != 0);
        }
    }
    if !prefs(|p| p.folded) {
        return;
    }
    for item in items
        .iter_mut()
        .filter(|i| !matches!(i.kind.as_str(), "dm" | "category" | "voice"))
    {
        item.initials = short_name(&item.name).into();
    }
}

// ------------------------------------------------------------------- banner

fn banner_req(guild: u64, hash: &str, scale: f32) -> Option<ImageReq> {
    // Al tamaño que se ve; por encima del 200 % ya no se nota.
    let scale = if scale.is_finite() {
        scale.clamp(1., 2.)
    } else {
        1.
    };
    let (w, h) = (
        (BANNER_BOX.0 * scale).ceil() as u32,
        (BANNER_BOX.1 * scale).ceil() as u32,
    );
    Some(ImageReq {
        url: cdn::banner(guild, hash, w)?,
        key: ImageKey::Banner(guild, hash.into(), side_key(w)),
        w,
        h,
    })
}

/// El banner del servidor elegido. Al cambiar de servidor, plegar la lista o
/// esconder la ventana, el anterior se suelta.
pub(super) fn banner(c: &Controller, s: &Store, sel: Option<Selection>) -> Option<ImageReq> {
    let previous = STATE.with_borrow_mut(|state| std::mem::replace(&mut state.selection, sel));
    let theme = c.window.global::<crate::Theme>();
    if previous.is_some()
        && sel.is_some()
        && previous != sel
        && c.visible.get()
        && theme.get_slide_server()
        && !theme.get_reduce_motion()
    {
        theme.set_server_change(theme.get_server_change().wrapping_add(1));
    }
    let req = match sel {
        Some(Selection::Guild(id))
            if c.visible.get() && !theme.get_ultra() && !prefs(|p| p.folded) =>
        {
            s.guilds()
                .iter()
                .find(|g| g.id == id)
                .and_then(|g| banner_req(id, g.banner.as_deref()?, c.scale()))
        }
        _ => None,
    };
    let key = req.as_ref().map(|r| r.key.clone());
    let old = STATE.with_borrow_mut(|s| {
        (s.banner != key).then(|| std::mem::replace(&mut s.banner, key.clone()))
    });
    let g = c.window.global::<Sidebar>();
    g.set_has_banner(req.is_some());
    let mut cache = c.images.borrow_mut();
    if let Some(old) = old {
        g.set_banner(slint::Image::default());
        if let Some(old) = old {
            cache.remove(&old);
        }
    }
    let req = req?;
    match cache.get(&req.key) {
        Some(px) => {
            if g.get_banner().size().width == 0 {
                g.set_banner(px.image());
            }
            None
        }
        // Ya está en pantalla aunque la caché lo haya soltado: no se repite.
        None => (g.get_banner().size().width == 0).then_some(req),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: u64, mentions: i32, selected: bool) -> ServerItem {
        ServerItem {
            id: id.to_string().into(),
            unread: mentions > 0,
            mentions,
            selected,
            ..Default::default()
        }
    }

    fn rail() -> Vec<ServerItem> {
        let dms = ServerItem {
            id: DMS_ID.into(),
            ..Default::default()
        };
        vec![
            dms,
            item(1, 2, false),
            item(2, 3, true),
            item(3, 0, false),
            item(4, 0, false),
        ]
    }

    fn folder(id: Option<u64>, guilds: &[u64]) -> GuildFolder {
        GuildFolder {
            id,
            name: "Juegos".into(),
            color: Some(0x11_2233),
            guilds: guilds.into(),
        }
    }

    fn ids(items: &[ServerItem]) -> Vec<&str> {
        items.iter().map(|i| i.id.as_str()).collect()
    }

    #[test]
    fn a_closed_folder_sums_what_is_inside() {
        // El 4 no está en la lista de la cuenta: arriba. El 99 ya no existe.
        let folders = [folder(None, &[3]), folder(Some(9), &[2, 99, 1])];
        let out = arrange(rail(), &folders, &|_| false);
        assert_eq!(ids(&out), [DMS_ID, "4", "3", "carpeta:9", "2", "1"]);
        let head = &out[3];
        assert!(head.folder && !head.open && head.unread && head.selected);
        assert_eq!((head.mentions, head.name.as_str()), (5, "Juegos"));
        assert_eq!(head.tint, slint::Color::from_rgb_u8(0x11, 0x22, 0x33));
        assert!(out[4].inside && out[4].hidden && !out[4].last);
        assert!(out[5].hidden && out[5].last);
        assert!(!out[2].inside);
    }

    #[test]
    fn an_open_folder_leaves_the_badges_to_its_servers() {
        let folders = [folder(Some(9), &[2, 1]), folder(Some(8), &[77])];
        let out = arrange(rail(), &folders, &|id| id == 9);
        // La carpeta 8 no tiene ningún servidor nuestro: no sale.
        assert_eq!(ids(&out), [DMS_ID, "3", "4", "carpeta:9", "2", "1"]);
        let head = &out[3];
        assert!(head.open && !head.unread && !head.selected && head.mentions == 0);
        assert!(!out[4].hidden && out[4].selected && out[4].mentions == 3);
    }

    #[test]
    fn offline_uses_the_group_not_its_label() {
        use dl_core::member_list::{Group, Row};
        let rows = [
            Row::Group {
                group: Group::Role(42),
                count: 1,
            },
            Row::Loading,
            Row::Group {
                group: Group::Offline,
                count: 8,
            },
        ];
        assert_eq!(offline_index(&rows[..2]), -1);
        assert_eq!(offline_index(&rows), 2);
        assert!(Prefs::parse("").offline_folded);
    }

    #[test]
    fn age_follows_occupancy_not_speaker_changes() {
        let mut calls = HashMap::new();
        let now = Instant::now();
        observe(&mut calls, 7, true, now);
        observe(&mut calls, 7, true, now + Duration::from_secs(59));
        assert_eq!(minutes(now + Duration::from_secs(61) - calls[&7]), 1);
        observe(&mut calls, 7, false, now);
        assert!(calls.is_empty());
        for channel in 1..=513 {
            observe(
                &mut calls,
                channel,
                true,
                now + Duration::from_secs(channel),
            );
        }
        assert_eq!(calls.len(), 512);
        assert!(!calls.contains_key(&1));
    }

    #[test]
    fn state_round_trip() {
        let p = Prefs {
            folded: true,
            offline_folded: false,
            open: vec![3, 9],
            channels: 312.,
            members: 180.,
            split: 0.4,
            auto_left: true,
            auto_right: true,
            delay: 900,
            pair: Some(Pair {
                main: 5,
                second: 7,
                flipped: true,
            }),
        };
        assert_eq!(Prefs::parse(&p.to_text()), p);
        assert_eq!(Prefs::parse(""), Prefs::default());
        assert_eq!(
            Prefs::parse("plegada=x\nabiertas=1,basura, 2\nsobra").open,
            [1, 2]
        );
    }

    #[test]
    fn broken_widths_fall_back_to_the_limits() {
        let p =
            Prefs::parse("canales=9999\nmiembros=NaN\nreparto=-3\nretardo=1\ndos-chats=5,5,0\n");
        assert_eq!((p.channels, p.members, p.split), (420., FACTORY, 0.1));
        assert_eq!((p.delay, p.pair), (DELAYS.0, None));
        assert_eq!(Prefs::parse("dos-chats=5").pair, None);
        // Lo de antes de esta versión: todo lo nuevo, de fábrica.
        assert_eq!(Prefs::parse("plegada=0\nabiertas=\n"), Prefs::default());
    }

    #[test]
    fn the_pointer_wakes_only_the_bar_under_it() {
        // Izquierda escondida (10 px), derecha apagada.
        assert_eq!(hot(Some(4.), 10., 1100., 1100.), (true, false));
        assert_eq!(hot(Some(40.), 10., 1100., 1100.), (false, false));
        assert_eq!(hot(Some(1099.), 0., 1094., 1100.), (false, true));
        assert_eq!(hot(Some(1100.), 0., 1100., 1100.), (false, false));
        assert_eq!(hot(None, 10., 900., 1100.), (false, false));
    }

    /// 760 px es el mínimo de la ventana: cede la columna, nunca el chat.
    #[test]
    fn columns_give_way_before_the_chat() {
        i_slint_backend_testing::init_no_event_loop();
        let w = AppWindow::new().unwrap();
        let g = w.global::<Sidebar>();
        g.set_channels_width(CHANNELS.1);
        g.set_members_width(MEMBERS.1);
        assert_eq!(g.get_factory(), FACTORY);
        assert_eq!((g.get_channels_min(), g.get_column_max()), CHANNELS);
        assert_eq!((g.get_members_min(), g.get_column_max()), MEMBERS);
        let chat = g.get_chat_min();
        for (window, both) in [(760., true), (760., false), (1100., true), (1920., true)] {
            let room = window - 72.;
            let ch = g.invoke_channels_fit(room, chat, both);
            let me = if both {
                g.invoke_members_fit(room - ch, chat)
            } else {
                0.
            };
            assert!(room - ch - me >= chat, "{window}: {ch} + {me}");
            assert!(ch >= CHANNELS.0 && (!both || me >= MEMBERS.0));
        }
        // Con sitio, los anchos elegidos.
        assert_eq!(g.invoke_channels_fit(1848., chat, true), 420.);
        assert_eq!(g.invoke_members_fit(1428., chat), 420.);
        // Dos chats a 900 px: los miembros no caben y ceden del todo.
        let two = 2. * g.get_pane_min() + g.get_handle();
        let ch = g.invoke_channels_fit(828., two, true);
        assert_eq!(g.invoke_members_fit(828. - ch, two), 0.);
        assert!(828. - ch >= two);
        // El reparto nunca deja un chat por debajo de su mínimo.
        for split in [0.1, 0.5, 0.9] {
            g.set_split(split);
            let main = g.invoke_split_fit(700.);
            assert!((260. ..=440.).contains(&main), "{main}");
        }
        g.set_split(0.1);
        assert_eq!(g.invoke_split_fit(400.), 200.);
    }

    /// Entre plegar la lista y dejar el chat por debajo de su mínimo, se
    /// pliega; el margen de la barra que flota también cuenta.
    #[test]
    fn the_list_folds_before_squeezing_the_chat() {
        i_slint_backend_testing::init_no_event_loop();
        for floating in [false, true] {
            let w = AppWindow::new().unwrap();
            let g = w.global::<Sidebar>();
            g.set_floating(floating);
            w.show().unwrap();
            let margin = if floating { 2. * g.get_pad() } else { 0. };
            let least = 72. + CHANNELS.0 + g.get_chat_min() + margin;
            for (width, tight) in [(least + 8., false), (least - 4., true)] {
                w.window().set_size(slint::LogicalSize::new(width, 700.));
                i_slint_backend_testing::testing_backend::mock_elapsed_time(50);
                assert_eq!(g.get_tight(), tight, "flota {floating}, {width} px");
            }
        }
    }

    /// Arrastrar cambia el ancho en vivo y solo avisa (guarda) al soltar.
    #[test]
    fn dragging_saves_once_and_double_click_resets() {
        i_slint_backend_testing::init_no_event_loop();
        // El tirador va en el canto de la columna; la que flota lo tiene
        // 10 px más adentro.
        for (floating, edge) in [(false, 312.), (true, 322.)] {
            drag_the_edge(floating, edge);
        }
    }

    fn drag_the_edge(floating: bool, edge: f32) {
        use slint::platform::{PointerEventButton, WindowEvent as Ev};
        let w = AppWindow::new().unwrap();
        w.global::<Sidebar>().set_floating(floating);
        // La intro tapa la ventana y se queda con el primer clic.
        w.global::<crate::Theme>().set_logo_intro(false);
        w.window().set_size(slint::LogicalSize::new(1100., 700.));
        let saves = Rc::new(Cell::new(0));
        let n = Rc::clone(&saves);
        let g = w.global::<Sidebar>();
        g.on_resized(move || n.set(n.get() + 1));
        w.show().unwrap();
        i_slint_backend_testing::testing_backend::mock_elapsed_time(400);
        let at = |x: f32| slint::LogicalPosition::new(x, 300.);
        let button = PointerEventButton::Left;
        let send = |e| w.window().dispatch_event(e);
        send(Ev::PointerMoved { position: at(edge) });
        send(Ev::PointerPressed {
            position: at(edge),
            button,
        });
        for by in [8., 28., 60.] {
            send(Ev::PointerMoved {
                position: at(edge + by),
            });
        }
        assert!((g.get_channels_width() - 300.).abs() < 1.5);
        assert!(g.get_dragging() && saves.get() == 0);
        send(Ev::PointerReleased {
            position: at(edge + 60.),
            button,
        });
        assert!(!g.get_dragging() && saves.get() == 1);
        i_slint_backend_testing::testing_backend::mock_elapsed_time(900);
        for _ in 0..2 {
            send(Ev::PointerPressed {
                position: at(edge + 60.),
                button,
            });
            send(Ev::PointerReleased {
                position: at(edge + 60.),
                button,
            });
        }
        assert_eq!(g.get_channels_width(), FACTORY);
    }

    #[test]
    fn short_names_skip_decoration() {
        assert_eq!(short_name("💬・general"), "gen");
        assert_eq!(short_name("c-d"), "cd");
        assert_eq!(short_name("──"), "");
    }

    #[test]
    fn banner_is_asked_at_the_size_shown() {
        let r = banner_req(5, "abc123", 1.5).unwrap();
        assert_eq!((r.w, r.h), (360, 203));
        assert!(r.url.contains("/banners/5/abc123"));
        assert!(banner_req(5, "../x", 1.).is_none());
    }
}
