//! Barra lateral: carpetas de servidores, banner del servidor y lista de
//! canales plegada a iconos.
//!
//! Las carpetas son las de la cuenta (`Store::folders`) y aquí solo se leen;
//! cuáles están abiertas y si la lista está plegada es cosa de este PC
//! (`lateral.ini`, sin secretos). Los servidores de una carpeta cerrada
//! siguen en el modelo con `hidden`, para que abra y cierre con animación,
//! pero su icono no se descarga hasta abrirla.

use std::collections::HashSet;
use std::path::PathBuf;

use dl_core::folders::GuildFolder;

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

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Prefs {
    folded: bool,
    /// Ids de las carpetas abiertas.
    open: Vec<u64>,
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
                _ => {}
            }
        }
        p
    }

    fn to_text(&self) -> String {
        let open: Vec<String> = self.open.iter().map(u64::to_string).collect();
        format!(
            "plegada={}\nabiertas={}\n",
            u8::from(self.folded),
            open.join(",")
        )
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

pub(super) fn connect(c: &Rc<Controller>) {
    let g = c.window.global::<Sidebar>();
    g.set_folded(prefs(|p| p.folded));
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
                "Carpeta".into()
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

/// Con la lista plegada, cada canal lleva su nombre corto.
pub(super) fn dress(items: &mut [ChannelItem]) {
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
    let req = match sel {
        Some(Selection::Guild(id)) if c.visible.get() && !prefs(|p| p.folded) => s
            .guilds()
            .iter()
            .find(|g| g.id == id)
            .and_then(|g| banner_req(id, g.banner.as_deref()?, c.scale())),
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
    fn state_round_trip() {
        let p = Prefs {
            folded: true,
            open: vec![3, 9],
        };
        assert_eq!(Prefs::parse(&p.to_text()), p);
        assert_eq!(Prefs::parse(""), Prefs::default());
        assert_eq!(
            Prefs::parse("plegada=x\nabiertas=1,basura, 2\nsobra").open,
            [1, 2]
        );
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
