//! Selector de GIF, stickers y emojis (y solo emojis al reaccionar). Las
//! listas existen mientras está abierto y la ventana solo recibe las filas a
//! la vista; al cerrarlo se suelta todo, también los GIF animados.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::io::Cursor;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use dl_core::media::{self, Gif, StickerInfo, USE_EXTERNAL_EMOJIS, USE_EXTERNAL_STICKERS};
use dl_core::model::Sticker;
use image::codecs::gif::GifDecoder;
use image::codecs::webp::WebPDecoder;
use image::{AnimationDecoder, DynamicImage, Frames, ImageDecoder};
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};

use super::chat_gif::picker_sources;
use super::picker::{Pick, guild_emojis};
use super::voice_notes::next_tag;
use super::{
    Controller, ImageReq, NOT_SENT_YET, current, display_line, emoji_req_side, is_pending_id, lock,
    messages, sync_model,
};
use crate::bridge::{ImageKey, UiCommand, UiUpdate};
use crate::compose;
use crate::net::{MediaOp, MediaReply};
use crate::{PickCell, PickTitle, QuickEmoji, QuickReact, Selector as Ui, images, video_quality};

/// Emojis recordados.
const MAX_RECENT: usize = 30;
/// Emojis de servidores que se ofrecen como mucho.
const MAX_CUSTOM: usize = 4000;
const EMOJI_SIDE: u32 = 28;
const STICKER_SIDE: u32 = 85;
/// Espera antes de buscar GIF.
const SEARCH_DELAY: Duration = Duration::from_millis(350);
/// Bytes de una miniatura de GIF, y lado máximo de su lienzo.
const MAX_GIF: usize = 1024 * 1024;
const MAX_GIF_SIDE: u32 = 640;
/// Ritmo de los GIF a la vista.
const ANIMATE: Duration = Duration::from_millis(80);
const NITRO: &str = "Necesita Nitro";

const GIF: i32 = 0;
const STICKERS: i32 = 1;
const EMOJIS: i32 = 2;

// Lo que enseña la pestaña de GIF sin buscar nada.
const FAVORITES: i32 = 0;
const TRENDING: i32 = 1;
const REACTIONS: i32 = 3;

/// Alto del título de una sección.
const TITLE_H: f32 = 28.;
/// Los stickers recibidos valen este rato.
const STICKERS_FRESH: Duration = Duration::from_secs(10 * 60);

/// Primera entrada y título de cada sección; vacío si no hay títulos.
type Sections = Vec<(usize, SharedString)>;

#[derive(Debug, Clone, PartialEq)]
enum Entry {
    Emoji {
        pick: Pick,
        detail: Rc<str>,
        blocked: &'static str,
    },
    Sticker {
        info: StickerInfo,
        blocked: &'static str,
    },
    /// El GIF y la etiqueta de su descarga (0: sin pedir).
    Gif(Gif),
}

/// Un GIF a la vista: se decodifica cuadro a cuadro desde sus bytes.
struct Moving {
    index: usize,
    data: Arc<[u8]>,
    frames: Option<Frames<'static>>,
    image: slint::Image,
    due: Instant,
    /// Una imagen fija: se enseña y no se vuelve a decodificar.
    still: bool,
}

#[derive(Default)]
struct State {
    open: bool,
    tab: i32,
    query: String,
    entries: Vec<Entry>,
    /// Primera fila a la vista.
    row: usize,
    sections: Sections,
    /// Qué GIF se ven sin buscar.
    view: i32,
    favorites: Option<Vec<Gif>>,
    /// Últimos resultados visibles para filtrarlos sin otra consulta.
    last_gifs: Vec<Gif>,
    /// De dónde salen los stickers (0: los de Discord), en orden.
    sources: Vec<(u64, SharedString)>,
    stickers: Vec<(u64, Vec<StickerInfo>)>,
    /// Petición de lista que se espera; las demás llegan tarde.
    waiting: Option<u32>,
    /// Descargas pedidas: etiqueta, índice del GIF y cuál de sus
    /// direcciones es. Etiqueta 0: ya no queda ninguna por probar.
    files: Vec<(u32, usize, usize)>,
    /// Petición de enlaces nuevos en curso, y los que ya se pidieron.
    renewing: Option<u32>,
    renewed: HashSet<String>,
    tiles: Vec<Tile>,
    hover: Option<usize>,
    moving: Vec<Moving>,
    cells: Option<Rc<VecModel<PickCell>>>,
}

/// Server id and its stickers.
type StickersByGuild = Vec<(u64, Vec<StickerInfo>)>;

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
    static SEARCH: Timer = Timer::default();
    static MOVE: Timer = Timer::default();
    static KEPT: RefCell<Option<(Instant, StickersByGuild)>> = const { RefCell::new(None) };
    static FOCUS: Cell<bool> = const { Cell::new(false) };
    /// Recientes cuando no hay archivo (app falsa y pruebas).
    static VOLATILE: RefCell<String> = const { RefCell::new(String::new()) };
}

fn state<T>(f: impl FnOnce(&mut State) -> T) -> T {
    STATE.with(|s| f(&mut s.borrow_mut()))
}

#[derive(Clone, Copy)]
struct Tile {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

/// Dos fotos por línea, con el mismo alto interior y 6 px de separación.
fn mosaic(entries: &[Entry]) -> Vec<Tile> {
    let ratio = |e: &Entry| match e {
        Entry::Gif(g) if g.width > 0 && g.height > 0 => g.width as f32 / g.height as f32,
        _ => 1.5,
    };
    let mut y = 0.;
    let mut tiles = Vec::with_capacity(entries.len());
    for pair in entries.chunks(2) {
        let a = ratio(&pair[0]);
        let b = pair.get(1).map_or(a, ratio);
        let h = (368. / (a + b)).clamp(70., 196.) + 6.;
        let w = (368. * a / (a + b)).clamp(46., 322.) + 6.;
        tiles.push(Tile { x: 0., y, w, h });
        if pair.len() == 2 {
            tiles.push(Tile {
                x: w,
                y,
                w: 380. - w,
                h,
            });
        }
        y += h;
    }
    tiles
}

impl State {
    /// Cambia de pestaña. La lista que pidió la anterior ya no se espera: la de
    /// GIF contaría como los stickers del primer servidor, vacíos.
    fn turn(&mut self, tab: i32) {
        if std::mem::replace(&mut self.tab, tab) != tab {
            self.waiting = None;
        }
        self.query.clear();
    }

    fn range(&self) -> (usize, usize) {
        if self.tiles.is_empty() {
            return window(self.row, self.tab, &self.sections, self.entries.len());
        }
        let top = self.row as f32 * 16.;
        (
            self.tiles.partition_point(|t| t.y + t.h <= top),
            self.tiles.partition_point(|t| t.y < top + 352.),
        )
    }

    fn playing(&self) -> bool {
        self.hover.is_some_and(|i| {
            self.moving
                .iter()
                .any(|m| m.index == i && !m.still && !m.data.is_empty())
        })
    }
}

/// Columnas, celda (ancho y alto en px) y filas que caben.
fn layout(tab: i32) -> (usize, f32, f32, usize) {
    match tab {
        GIF => (2, 190., 112., 3),
        STICKERS => (4, 95., 95., 4),
        _ => (10, 38., 38., 8),
    }
}

/// Los trozos de la rejilla: título, primera entrada, última (sin incluir) y
/// altura a la que empieza la primera fila.
fn blocks(tab: i32, sections: &Sections, total: usize) -> Vec<(Option<usize>, usize, usize, f32)> {
    let (cols, _, h, _) = layout(tab);
    if sections.is_empty() {
        return vec![(None, 0, total, 0.)];
    }
    let mut y = 0.;
    (0..sections.len())
        .map(|i| {
            let (start, end) = (
                sections[i].0,
                sections.get(i + 1).map_or(total, |next| next.0),
            );
            let top = y + TITLE_H;
            y = top + (end - start).div_ceil(cols) as f32 * h;
            (Some(i), start, end, top)
        })
        .collect()
}

/// Columna y altura de la entrada `i`.
fn place(tab: i32, sections: &Sections, total: usize, i: usize) -> (usize, f32) {
    let (cols, _, h, _) = layout(tab);
    let all = blocks(tab, sections, total);
    let Some(b) = all.iter().find(|b| (b.1..b.2).contains(&i)) else {
        return (0, 0.);
    };
    ((i - b.1) % cols, b.3 + ((i - b.1) / cols) as f32 * h)
}

/// Lo que se entrega a la ventana si arriba del todo está la altura
/// `row` × celda: lo que se ve y una fila de margen por cada lado.
fn window(row: usize, tab: i32, sections: &Sections, total: usize) -> (usize, usize) {
    let (cols, _, h, rows) = layout(tab);
    let top = row as f32 * h;
    let (from, to) = (top - h, top + (rows + 2) as f32 * h);
    let (mut first, mut last) = (total, 0);
    for (_, start, end, y) in blocks(tab, sections, total) {
        let row_at = |edge: f32| ((edge - y) / h).ceil().max(0.) as usize;
        let start_at = start + row_at(from).min((end - start).div_ceil(cols)) * cols;
        let end_at = start + row_at(to).min((end - start).div_ceil(cols)) * cols;
        if start_at < end.min(end_at) {
            first = first.min(start_at);
            last = last.max(end.min(end_at));
        }
    }
    (first, last.max(first))
}

pub(super) fn connect(ctrl: &Rc<Controller>) {
    let g = ctrl.window.global::<Ui>();
    let weak = Rc::downgrade(ctrl);
    let with = move |f: &dyn Fn(&Controller)| {
        if let Some(c) = weak.upgrade() {
            f(&c);
        }
    };
    let on = with.clone();
    g.on_pick_tab(move |tab| on(&|c| pick_tab(c, tab)));
    let on = with.clone();
    g.on_search(move |q| on(&|c| search(c, &q)));
    let on = with.clone();
    g.on_pick_view(move |view| {
        on(&|c| {
            state(|s| {
                s.view = view;
                s.query = String::new();
            });
            SEARCH.with(Timer::stop);
            let g = c.window.global::<Ui>();
            g.set_query("".into());
            g.set_gif_view(view);
            fill(c);
        });
    });
    let on = with.clone();
    g.on_hover_gif(move |index, over| {
        on(&|c| {
            let Ok(index) = usize::try_from(index) else {
                return;
            };
            let fetch = state(|s| {
                if s.tab != GIF || !s.open {
                    return false;
                }
                if over {
                    s.hover = Some(index);
                } else if s.hover == Some(index) {
                    s.hover = None;
                }
                for m in &mut s.moving {
                    if Some(m.index) != s.hover {
                        m.pause();
                    }
                }
                over && s
                    .moving
                    .iter()
                    .any(|m| m.index == index && !m.still && m.data.is_empty())
                    && !s.files.iter().any(|f| f.1 == index)
            });
            if fetch {
                ask_file(c, index, 0);
            }
            animate(c);
        })
    });
    g.on_row_height(|i| state(|s| s.tiles.get(i as usize).map_or(layout(s.tab).2, |t| t.h)));
    g.on_row_y(|i| {
        state(|s| {
            if let Some(t) = s.tiles.get(i as usize) {
                return t.y;
            }
            place(
                s.tab,
                &s.sections,
                s.entries.len(),
                usize::try_from(i).unwrap_or(0),
            )
            .1
        })
    });
    let on = with;
    g.on_view(move |row| {
        on(&|c| {
            state(|s| s.row = usize::try_from(row).unwrap_or(0));
            show(c);
        });
    });
    let weak = Rc::downgrade(ctrl);
    g.on_send(move |i, reply, channel| {
        weak.upgrade().is_some_and(|c| {
            send(
                &c,
                usize::try_from(i).unwrap_or(usize::MAX),
                &reply,
                &channel,
            )
        })
    });
    let weak = Rc::downgrade(ctrl);
    ctrl.window.global::<QuickReact>().on_pick(move |id, key| {
        if let Some(c) = weak.upgrade() {
            quick_react(&c, &id, &key);
        }
    });
}

// -------------------------------------------------------------- recientes

fn recent_path() -> Option<std::path::PathBuf> {
    if cfg!(test) || crate::prefs::is_volatile() {
        return None;
    }
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(
        std::path::PathBuf::from(base)
            .join("DiscordLigero")
            .join("emojis.txt"),
    )
}

fn recent_line(p: &Pick) -> Option<String> {
    match p {
        Pick::Unicode(e) => Some((*e).to_owned()),
        Pick::Custom { id, name, animated } => {
            Some(format!("{}:{name}:{id}", if *animated { "a" } else { "" }))
        }
        _ => None,
    }
}

/// Cada línea es un emoji y, tras un tabulador, cuántas veces se eligió (1 en
/// las guardadas por versiones anteriores).
fn parse_uses(text: &str) -> Vec<(Pick, u32)> {
    text.lines()
        .take(MAX_RECENT)
        .filter_map(|l| {
            let (line, count) = l.split_once('\t').unwrap_or((l, "1"));
            let pick = parse_recent(line).pop()?;
            Some((pick, count.parse().unwrap_or(1)))
        })
        .collect()
}

fn parse_recent(text: &str) -> Vec<Pick> {
    text.lines()
        .take(MAX_RECENT)
        .filter_map(|l| {
            if let Some(e) = compose::EMOJIS.iter().find(|e| e.0 == l) {
                return Some(Pick::Unicode(e.0));
            }
            let mut parts = l.split(':');
            let animated = match parts.next()? {
                "a" => true,
                "" => false,
                _ => return None,
            };
            let name = display_line(parts.next()?);
            let id = parts.next()?.parse().ok()?;
            (parts.next().is_none() && !name.is_empty()).then_some(Pick::Custom {
                id,
                name,
                animated,
            })
        })
        .collect()
}

fn recents() -> Vec<Pick> {
    let mut list = uses();
    // Orden estable: a igual frecuencia gana el más reciente.
    list.sort_by_key(|u| std::cmp::Reverse(u.1));
    list.into_iter().map(|u| u.0).collect()
}

/// Los recordados, el último primero, con sus veces.
fn uses() -> Vec<(Pick, u32)> {
    let text = match recent_path() {
        Some(p) => std::fs::read_to_string(p).unwrap_or_default(),
        None => VOLATILE.with_borrow(String::clone),
    };
    parse_uses(&text)
}

pub(super) fn remember(pick: &Pick) {
    let Some(line) = recent_line(pick) else {
        return;
    };
    let old = uses();
    let before = old.iter().find(|u| u.0 == *pick).map_or(0, |u| u.1);
    let mut lines = vec![format!("{line}\t{}", before.saturating_add(1))];
    for (p, n) in old.iter().filter(|u| u.0 != *pick) {
        if let Some(l) = recent_line(p).filter(|_| lines.len() < MAX_RECENT) {
            lines.push(format!("{l}\t{n}"));
        }
    }
    let text = lines.join("\n");
    match recent_path() {
        Some(p) => {
            if let Err(e) = std::fs::write(p, text) {
                eprintln!("ui: no se pudieron guardar los emojis recientes: {e}");
            }
        }
        None => VOLATILE.set(text),
    }
}

// ----------------------------------------------------------- barra rápida

/// Los tres que más se usan de los que valen aquí (a igualdad, el último
/// usado); lo que falte, con los de siempre.
fn top_three(uses: &[(Pick, u32)], usable: &dyn Fn(&Pick) -> bool) -> Vec<Pick> {
    let mut sorted: Vec<&(Pick, u32)> = uses.iter().filter(|u| usable(&u.0)).collect();
    sorted.sort_by_key(|u| std::cmp::Reverse(u.1));
    let mut out: Vec<Pick> = sorted.into_iter().take(3).map(|u| u.0.clone()).collect();
    for e in ["👍", "❤️", "😂"] {
        if let Some(e) = compose::EMOJIS.iter().find(|x| x.0 == e).map(|x| x.0)
            && out.len() < 3
            && !out.contains(&Pick::Unicode(e))
        {
            out.push(Pick::Unicode(e));
        }
    }
    out
}

/// Rehace los tres emojis de la barra que sale sobre un mensaje.
pub(super) fn refresh_quick(c: &Controller) {
    let nitro = media::expressions_anywhere(video_quality::premium_type());
    let here: Vec<(u64, bool)> = {
        let store = lock(&c.store);
        let open = c.state.borrow().open;
        open.and_then(|ch| store.channel_ref(ch))
            .and_then(|ch| ch.guild)
            .map(|g| guild_emojis(&store, g))
            .unwrap_or_default()
            .into_iter()
            .map(|(id, _, animated)| (id, animated))
            .collect()
    };
    let picks = top_three(&uses(), &|p| match p {
        Pick::Unicode(_) => true,
        Pick::Custom { id, .. } => here.iter().any(|e| e.0 == *id && (nitro || !e.1)),
        _ => false,
    });
    let g = c.window.global::<QuickReact>();
    let old = g.get_emojis();
    let mut missing = Vec::new();
    let items: Vec<QuickEmoji> = picks
        .iter()
        .filter_map(|p| {
            let key: SharedString = p.reaction_key()?.into();
            let (label, image) = match p {
                Pick::Custom { id, name, .. } => {
                    let req = emoji_req_side(*id, EMOJI_SIDE, c.scale())?;
                    let image = c.images.borrow_mut().get(&req.key).map(|px| px.image());
                    // La caché suelta lo que no está en una fila a la vista:
                    // la que ya tiene la barra sigue valiendo.
                    let image = image.or_else(|| {
                        old.iter()
                            .find(|o| o.key == key && o.image.size().width > 0)
                            .map(|o| o.image)
                    });
                    if image.is_none() {
                        missing.push(req);
                    }
                    (format!(":{name}:").into(), image.unwrap_or_default())
                }
                _ => (key.clone(), slint::Image::default()),
            };
            Some(QuickEmoji { key, label, image })
        })
        .collect();
    if !old.iter().eq(items.iter().cloned()) {
        g.set_emojis(ModelRc::new(VecModel::from(items)));
    }
    c.request(missing);
}

/// Un emoji de la barra: pone la reacción, o la quita si ya es nuestra.
fn quick_react(c: &Controller, id: &str, key: &str) {
    let (there, mine) = {
        let st = c.state.borrow();
        let found = st
            .data
            .iter()
            .find(|r| r.id == id)
            .and_then(|r| r.reactions.iter().find(|r| r.key == key));
        (found.is_some(), found.is_some_and(|r| r.me))
    };
    c.react(id, key, !there);
    if !mine {
        let used = uses().into_iter().map(|u| u.0);
        let pick = used
            .filter(|p| p.reaction_key().as_deref() == Some(key))
            .chain(parse_recent(key))
            .next();
        if let Some(p) = pick {
            // La barra no cambia de orden bajo el ratón: al abrir otro canal.
            remember(&p);
        }
    }
}

// ----------------------------------------------------------------- listas

fn emoji_entries(c: &Controller, query: &str) -> Vec<Entry> {
    let nitro = media::expressions_anywhere(video_quality::premium_type());
    let store = lock(&c.store);
    let open = c.state.borrow().open;
    let here = open
        .and_then(|ch| store.channel_ref(ch))
        .and_then(|ch| ch.guild);
    let guild = here.and_then(|g| store.guilds().iter().find(|x| x.id == g));
    let external =
        open.is_none_or(|ch| media::allowed_in(guild, ch, store.me().id, USE_EXTERNAL_EMOJIS));
    let blocked = |from: u64, animated: bool| {
        if Some(from) == here {
            if animated && !nitro { t!(NITRO) } else { "" }
        } else if !nitro {
            t!(NITRO)
        } else if !external {
            t!("Este canal no admite emojis de otros servidores")
        } else {
            ""
        }
    };
    // Cada emoji propio con su servidor, el abierto primero.
    let mut guilds: Vec<(u64, Rc<str>)> = store
        .guilds()
        .iter()
        .map(|g| (g.id, display_line(&g.name).into()))
        .collect();
    guilds.sort_by_key(|g| Some(g.0) != here);
    let mut custom: Vec<(u8, u64, Entry)> = Vec::new();
    for (g, name) in &guilds {
        for (id, emoji, animated) in guild_emojis(&store, *g) {
            if custom.len() >= MAX_CUSTOM {
                break;
            }
            if let Some(rank) = compose::rank(query, &emoji) {
                custom.push((
                    rank,
                    id,
                    Entry::Emoji {
                        pick: Pick::Custom {
                            id,
                            name: emoji,
                            animated,
                        },
                        detail: Rc::clone(name),
                        blocked: blocked(*g, animated),
                    },
                ));
            }
        }
    }
    drop(store);
    let mut out = Vec::new();
    if query.is_empty() {
        let recent: Rc<str> = t!("Frecuentes y recientes").into();
        for pick in recents() {
            let (blocked, detail) = match &pick {
                Pick::Custom { id, .. } => match custom.iter().find(|e| e.1 == *id) {
                    Some((
                        _,
                        _,
                        Entry::Emoji {
                            blocked, detail, ..
                        },
                    )) => (*blocked, Rc::clone(detail)),
                    // Ya no estamos en su servidor o lo borraron.
                    _ => continue,
                },
                _ => ("", Rc::clone(&recent)),
            };
            out.push(Entry::Emoji {
                pick,
                detail,
                blocked,
            });
        }
    } else {
        custom.sort_by_key(|e| e.0);
    }
    // Los de este servidor, los normales y, al final, los de los demás.
    let name_here: Option<Rc<str>> =
        here.and_then(|h| guilds.iter().find(|g| g.0 == h).map(|g| Rc::clone(&g.1)));
    let (mine, others): (Vec<Entry>, Vec<Entry>) = custom.into_iter().map(|e| e.2).partition(|e| {
        matches!(e, Entry::Emoji { detail, .. }
                if name_here.as_ref().is_some_and(|n| Rc::ptr_eq(n, detail)))
    });
    out.extend(mine);
    out.extend(
        compose::emoji_matches(query, usize::MAX)
            .into_iter()
            .map(|e| Entry::Emoji {
                pick: Pick::Unicode(e),
                detail: compose::emoji_index()
                    .iter()
                    .find(|x| x.0 == e)
                    .and_then(|x| x.1.split(' ').next())
                    .unwrap_or_default()
                    .into(),
                blocked: "",
            }),
    );
    out.extend(others);
    out
}

/// Los stickers de cada origen ya recibido, uno tras otro, y dónde empieza
/// cada uno.
fn sticker_entries(c: &Controller, query: &str) -> (Vec<Entry>, Sections) {
    let (mut out, mut sections) = (Vec::new(), Sections::new());
    let store = lock(&c.store);
    let open = c.state.borrow().open;
    let here = open
        .and_then(|ch| store.channel_ref(ch))
        .and_then(|ch| ch.guild);
    let anywhere = media::expressions_anywhere(video_quality::premium_type());
    let guild = here.and_then(|g| store.guilds().iter().find(|x| x.id == g));
    let me = store.me().id;
    let allowed = open.is_none_or(|ch| media::allowed_in(guild, ch, me, USE_EXTERNAL_STICKERS));
    state(|s| {
        for (source, title) in &s.sources {
            let Some(list) = s.stickers.iter().find(|l| l.0 == *source) else {
                // Lo que sigue aún no llegó: se añade detrás, en orden.
                break;
            };
            let external = if *source == 0 || here == Some(*source) {
                ""
            } else if !anywhere {
                t!(NITRO)
            } else if !allowed {
                t!("Este canal no admite stickers de otros servidores")
            } else {
                ""
            };
            let mut hits: Vec<(u8, &StickerInfo)> = list
                .1
                .iter()
                .filter_map(|s| {
                    let rank =
                        compose::rank(query, &s.name).or_else(|| compose::rank(query, &s.tags))?;
                    Some((rank, s))
                })
                .collect();
            if hits.is_empty() {
                continue;
            }
            if !query.is_empty() {
                hits.sort_by_key(|h| h.0);
            }
            sections.push((out.len(), title.clone()));
            out.extend(hits.into_iter().map(|(_, info)| Entry::Sticker {
                blocked: if info.available {
                    external
                } else {
                    t!("El servidor perdió las mejoras que pide")
                },
                info: info.clone(),
            }));
        }
    });
    (out, sections)
}

/// Filtra por título los resultados ya cargados. No transmite la consulta.
fn reactions<'a>(gifs: impl Iterator<Item = &'a Gif>, query: &str) -> Vec<Gif> {
    let query = query.to_lowercase();
    let mut matches = Vec::new();
    for gif in gifs.filter(|g| !g.url.is_empty()) {
        let title = gif.title.to_lowercase();
        let hit = if query.is_empty() {
            [
                "react", "laugh", "cry", "angry", "thanks", "applause", "lol", "happy", "wow",
                "risa", "llor", "gracias", "aplauso", "sorpresa", "feliz", "enojo",
            ]
            .iter()
            .any(|word| title.contains(*word))
        } else {
            title.contains(&query)
        };
        if hit && !matches.iter().any(|g: &Gif| g.url == gif.url) {
            matches.push(gif.clone());
            if matches.len() == 60 {
                break;
            }
        }
    }
    matches
}

/// Rehace la lista de la pestaña; la que falte se pide.
fn fill(c: &Controller) {
    let (tab, view, query) = state(|s| (s.tab, s.view, s.query.trim().to_owned()));
    match tab {
        STICKERS => fill_stickers(c, &query, false),
        GIF => {
            if view == REACTIONS {
                let gifs = state(|s| {
                    reactions(
                        s.last_gifs.iter().chain(s.favorites.iter().flatten()),
                        &query,
                    )
                });
                set_entries(
                    c,
                    gifs.into_iter().map(Entry::Gif).collect(),
                    Sections::new(),
                    t!(
                        "Sin coincidencias en los GIF cargados. Abre Favoritos o Tendencias antes de filtrar."
                    ),
                );
                return;
            }
            if query.is_empty()
                && view == FAVORITES
                && let Some(list) = state(|s| s.favorites.clone())
            {
                show_gifs(c, list);
                return;
            }
            let req = if !query.is_empty() {
                media::gif_search(&query)
            } else {
                match view {
                    FAVORITES => media::favorite_gifs(),
                    TRENDING => media::gif_trending(),
                    _ => media::gif_categories(),
                }
            };
            ask(c, req);
        }
        _ => set_entries(
            c,
            emoji_entries(c, &query),
            Sections::new(),
            t!("Ningún emoji coincide."),
        ),
    }
}

/// `more`: llegó otro origen y se añade al final, sin mover la lista.
fn fill_stickers(c: &Controller, query: &str, more: bool) {
    let next = state(|s| {
        let known = |id: u64| s.stickers.iter().any(|l| l.0 == id);
        s.sources.iter().map(|x| x.0).find(|id| !known(*id))
    });
    let (entries, sections) = sticker_entries(c, query);
    let status = if next.is_some() {
        t!("Cargando…")
    } else if query.is_empty() {
        t!("No hay stickers.")
    } else {
        t!("Ningún sticker coincide.")
    };
    let waiting = state(|s| s.waiting.filter(|_| next.is_some()));
    if more {
        let total = entries.len();
        state(|s| {
            s.entries = entries;
            s.sections = sections;
        });
        let g = c.window.global::<Ui>();
        g.set_status(if total == 0 { status } else { "" }.into());
        show(c);
    } else {
        set_entries(c, entries, sections, status);
    }
    // De uno en uno: un servidor cada vez, sin ráfagas.
    if waiting.is_some() {
        state(|s| s.waiting = waiting);
    } else if let Some(source) = next {
        let req = if source == 0 {
            media::sticker_packs()
        } else {
            media::guild_stickers(source)
        };
        let tag = next_tag();
        let sent = c.command(UiCommand::Media(MediaOp::List { tag, req }));
        state(|s| s.waiting = sent.then_some(tag));
    }
}

fn show_gifs(c: &Controller, gifs: Vec<Gif>) {
    let favorites = state(|s| s.view == FAVORITES && s.query.trim().is_empty());
    let entries = gifs.into_iter().map(Entry::Gif).collect();
    set_entries(
        c,
        entries,
        Sections::new(),
        if favorites {
            t!("Aún no tienes GIF favoritos. Márcalos con la estrella en Discord.")
        } else {
            t!("Ningún GIF coincide.")
        },
    );
}

fn ask(c: &Controller, req: dl_core::rest::Request) {
    let tag = next_tag();
    let sent = c.command(UiCommand::Media(MediaOp::List { tag, req }));
    let status = if sent { t!("Cargando…") } else { "" };
    set_entries(c, Vec::new(), Sections::new(), status);
    state(|s| s.waiting = sent.then_some(tag));
}

/// Cambia la lista entera. `empty`: lo que se dice si no hay nada.
fn set_entries(c: &Controller, entries: Vec<Entry>, sections: Sections, empty: &str) {
    let none = entries.is_empty();
    let dropped = state(|s| {
        s.tiles = if s.tab == GIF {
            mosaic(&entries)
        } else {
            Vec::new()
        };
        s.hover = None;
        s.entries = entries;
        s.sections = sections;
        s.row = 0;
        s.waiting = None;
        s.moving = Vec::new();
        !std::mem::take(&mut s.files).is_empty()
    });
    if dropped {
        c.command(UiCommand::Media(MediaOp::DropFiles));
    }
    let g = c.window.global::<Ui>();
    g.set_status(if none { empty } else { "" }.into());
    g.set_epoch(g.get_epoch().wrapping_add(1));
    show(c);
}

// --------------------------------------------------------------- ventana

fn cell(
    e: &Entry,
    picture: &mut dyn FnMut(&ImageReq) -> Option<slint::Image>,
    scale: f32,
) -> PickCell {
    let (kind, label, detail, blocked, req): (&str, SharedString, &str, &str, Option<ImageReq>) =
        match e {
            Entry::Emoji {
                pick: Pick::Custom { id, name, .. },
                detail,
                blocked,
            } => (
                "image",
                format!(":{name}:").into(),
                detail,
                blocked,
                emoji_req_side(*id, EMOJI_SIDE, scale),
            ),
            Entry::Emoji {
                pick,
                detail,
                blocked,
            } => (
                "emoji",
                match pick {
                    Pick::Unicode(e) => (*e).into(),
                    _ => SharedString::new(),
                },
                detail,
                blocked,
                None,
            ),
            Entry::Sticker { info, blocked } => {
                let req = sticker_req(info);
                // Los de formato Lottie no se pueden dibujar aquí: su nombre.
                let kind = if req.is_some() { "image" } else { "name" };
                let name = info.name.as_str().into();
                (kind, name, &info.tags, blocked, req)
            }
            Entry::Gif(gif) => (
                if gif.url.is_empty() {
                    "category"
                } else {
                    "gif"
                },
                gif.title.as_str().into(),
                "",
                "",
                None,
            ),
        };
    PickCell {
        kind: kind.into(),
        label,
        detail: detail.into(),
        blocked: blocked.into(),
        image: req.and_then(|r| picture(&r)).unwrap_or_default(),
        tile_x: 0.,
        tile_w: 0.,
        tile_h: 0.,
        column: 0,
        y: 0.,
    }
}

fn sticker_req(s: &StickerInfo) -> Option<ImageReq> {
    Some(ImageReq {
        key: ImageKey::Attachment(s.id, STICKER_SIDE as u16, STICKER_SIDE as u16),
        url: messages::sticker_url(&Sticker {
            id: s.id,
            name: "".into(),
            format: s.format,
        })?,
        w: STICKER_SIDE,
        h: STICKER_SIDE,
    })
}

/// Entrega las celdas a la vista y pide lo que les falte.
fn show(c: &Controller) {
    if !state(|s| s.open) {
        return;
    }
    let scale = c.scale();
    let mut missing: Vec<ImageReq> = Vec::new();
    let (tab, first, total, cells, gifs, titles, height) = state(|s| {
        let total = s.entries.len();
        let (first, last) = s.range();
        let mut cache = c.images.borrow_mut();
        let mut picture = |r: &ImageReq| {
            let found = cache.get(&r.key).map(|px| px.image());
            if found.is_none() {
                missing.push(r.clone());
            }
            found
        };
        let mut cells: Vec<PickCell> = s.entries[first..last]
            .iter()
            .map(|e| cell(e, &mut picture, scale))
            .collect();
        for (i, cell) in cells.iter_mut().enumerate() {
            if let Some(t) = s.tiles.get(first + i) {
                (cell.tile_x, cell.y, cell.tile_w, cell.tile_h) = (t.x, t.y, t.w, t.h);
                continue;
            }
            let (column, y) = place(s.tab, &s.sections, total, first + i);
            (cell.column, cell.y) = (column as i32, y);
        }
        let all = blocks(s.tab, &s.sections, total);
        let (cols, _, h, _) = layout(s.tab);
        let height = all
            .last()
            .map_or(0., |b| b.3 + (b.2 - b.1).div_ceil(cols) as f32 * h);
        let height = s.tiles.last().map_or(height, |t| t.y + t.h);
        let titles: Vec<PickTitle> = all
            .iter()
            .filter(|b| b.1 < last && b.2 > first)
            .filter_map(|b| {
                Some(PickTitle {
                    text: s.sections[b.0?].1.clone(),
                    y: b.3 - TITLE_H,
                })
            })
            .collect();
        // Los GIF que salieron de la vista se sueltan.
        s.hover = s.hover.filter(|i| (first..last).contains(i));
        s.moving.retain(|m| (first..last).contains(&m.index));
        for m in &s.moving {
            cells[m.index - first].image = m.image.clone();
        }
        let now = unix_now();
        let gifs: Vec<usize> = (first..last)
            .filter(|i| !s.moving.iter().any(|m| m.index == *i))
            .filter(|i| !s.files.iter().any(|f| f.1 == *i))
            // Un enlace caducado espera a su renovación.
            .filter(|i| {
                matches!(&s.entries[*i], Entry::Gif(g)
                    if !(media::expired(&g.src, now) && !s.renewed.contains(&g.src)))
            })
            .collect();
        (s.tab, first, total, cells, gifs, titles, height)
    });
    let g = c.window.global::<Ui>();
    let (cols, w, h, _) = layout(tab);
    g.set_titles(ModelRc::new(VecModel::from(titles)));
    g.set_grid_height(height);
    g.set_columns(cols as i32);
    g.set_cell_w(w);
    g.set_cell_h(if tab == GIF { 16. } else { h });
    g.set_total(i32::try_from(total).unwrap_or(i32::MAX));
    g.set_first(i32::try_from(first).unwrap_or(0));
    if let Some(model) = state(|s| s.cells.clone()) {
        sync_model(&model, cells);
    }
    c.request(missing);
    for index in gifs {
        ask_file(c, index, 0);
    }
    renew(c, first);
    animate(c);
}

/// Pide la dirección `attempt` de la miniatura `index`; si ya no quedan, la
/// deja apuntada para no repetir.
fn ask_file(c: &Controller, index: usize, attempt: usize) {
    let url = state(|s| match s.entries.get(index) {
        Some(Entry::Gif(g)) => picker_sources(g).into_iter().nth(attempt),
        _ => None,
    });
    let Some(url) = url else {
        state(|s| s.files.push((0, index, attempt)));
        return;
    };
    let tag = next_tag();
    let op = MediaOp::File {
        tag,
        url,
        max: MAX_GIF,
        sticky: false,
    };
    // Cola llena: se vuelve a pedir al mover la lista.
    if c.commands.try_send(UiCommand::Media(op)).is_ok() {
        state(|s| s.files.push((tag, index, attempt)));
    }
}

fn unix_now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |d| d.as_secs())
}

/// Los enlaces de adjuntos caducan en un día. Pide de una vez los nuevos de
/// lo que se ve y lo que sigue, y solo si hay alguno caducado a la vista.
fn renew(c: &Controller, first: usize) {
    let now = unix_now();
    let urls = state(|s| {
        let mut out: Vec<String> = Vec::new();
        if s.renewing.is_some() {
            return out;
        }
        let (_, last) = s.range();
        for (i, e) in s.entries.iter().enumerate().skip(first) {
            if i >= last || out.len() == media::MAX_REFRESH {
                break;
            }
            if let Entry::Gif(g) = e
                && media::expired(&g.src, now)
                && !s.renewed.contains(&g.src)
                && !out.contains(&g.src)
            {
                out.push(g.src.clone());
            }
        }
        out
    });
    if urls.is_empty() {
        return;
    }
    let tag = next_tag();
    let req = media::refresh_urls(&urls);
    if c.commands
        .try_send(UiCommand::Media(MediaOp::List { tag, req }))
        .is_ok()
    {
        state(|s| {
            s.renewing = Some(tag);
            // Aunque falle, no se piden otra vez sin fin.
            s.renewed.extend(urls);
        });
    }
}

/// Llegaron los enlaces nuevos (o no): se siguen cargando las miniaturas.
/// `url` no cambia: es lo que se envía, y Discord lo renueva por su cuenta.
fn renewed(c: &Controller, body: &Result<Vec<u8>, String>) {
    let new = body
        .as_ref()
        .map_or_else(|_| Vec::new(), |b| media::parse_refreshed(b));
    state(|s| {
        s.renewing = None;
        let entries = s.entries.iter_mut().filter_map(|e| match e {
            Entry::Gif(g) => Some(g),
            _ => None,
        });
        let kept = s.favorites.iter_mut().flatten();
        for g in entries.chain(kept).chain(&mut s.last_gifs) {
            if let Some((_, u)) = new.iter().find(|p| p.0 == g.src) {
                g.src.clone_from(u);
            }
        }
    });
    show(c);
}

// -------------------------------------------------------------- animación

/// GIF o WebP. `true`: es una imagen fija.
fn decoder(data: &Arc<[u8]>) -> Option<(Frames<'static>, bool)> {
    let fits = |(w, h): (u32, u32)| (1..=MAX_GIF_SIDE).contains(&w.max(h)) && w.min(h) > 0;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(16 * 1024 * 1024);
    let reader = Cursor::new(Arc::clone(data));
    if data.starts_with(b"GIF8") {
        let mut d = GifDecoder::new(reader).ok()?;
        if !fits(d.dimensions()) {
            return None;
        }
        d.set_limits(limits).ok()?;
        return Some((d.into_frames(), false));
    }
    let mut d = WebPDecoder::new(reader).ok()?;
    if !fits(d.dimensions()) {
        return None;
    }
    d.set_limits(limits).ok()?;
    if d.has_animation() {
        return Some((d.into_frames(), false));
    }
    let px = DynamicImage::from_decoder(d).ok()?.into_rgba8();
    let one = std::iter::once(Ok(image::Frame::new(px)));
    Some((Frames::new(Box::new(one)), true))
}

impl Moving {
    fn pause(&mut self) {
        self.frames = None;
        if self.data.len() > 64 * 1024 || self.still {
            self.data = Arc::from([]);
        }
    }

    fn new(index: usize, data: Arc<[u8]>) -> Option<Self> {
        let mut m = Moving {
            index,
            data,
            frames: None,
            image: slint::Image::default(),
            due: Instant::now(),
            still: false,
        };
        m.step(Instant::now()).then_some(m)
    }

    /// El cuadro siguiente; al acabar vuelve a empezar. `false`: roto.
    fn step(&mut self, now: Instant) -> bool {
        // Los bytes son ajenos: un fallo del decodificador no tumba la app.
        let data = Arc::clone(&self.data);
        let mut frames = self.frames.take();
        let next = images::catch_decode(move || {
            let mut still = false;
            let frame = match frames.as_mut().and_then(Iterator::next) {
                Some(Ok(f)) => f,
                _ => {
                    let (list, one) = decoder(&data)?;
                    still = one;
                    frames.insert(list).next()?.ok()?
                }
            };
            Some((frame, frames, still))
        });
        let Ok(Some((frame, frames, still))) = next else {
            return false;
        };
        self.still = still;
        self.frames = frames.filter(|_| !still);
        if still {
            self.data = Arc::from([]);
        }
        let (num, den) = frame.delay().numer_denom_ms();
        let delay = Duration::from_millis(u64::from(num / den.max(1)).clamp(60, 2000));
        self.due = now + delay;
        let rgba = frame.into_buffer();
        let rgba = if rgba.width() > 240 || rgba.height() > 196 {
            DynamicImage::ImageRgba8(rgba)
                .thumbnail(240, 196)
                .into_rgba8()
        } else {
            rgba
        };
        let mut px = slint::SharedPixelBuffer::<slint::Rgb8Pixel>::new(rgba.width(), rgba.height());
        for (to, from) in px.make_mut_slice().iter_mut().zip(rgba.pixels()) {
            let [r, g, b, a] = from.0;
            let on_black = |v: u8| (u16::from(v) * u16::from(a) / 255) as u8;
            *to = slint::Rgb8Pixel::new(on_black(r), on_black(g), on_black(b));
        }
        self.image = slint::Image::from_rgb8(px);
        true
    }
}

/// Solo el GIF señalado conserva su decodificador.
fn animate(c: &Controller) {
    let wanted = FOCUS.get()
        && c.visible.get()
        && !c.window.global::<crate::Theme>().get_reduce_motion()
        && state(|s| s.playing());
    MOVE.with(|t| {
        if wanted == t.running() {
            return;
        }
        if wanted {
            t.start(TimerMode::Repeated, ANIMATE, tick);
        } else {
            t.stop();
        }
    });
}

fn tick() {
    let Some(c) = current() else {
        MOVE.with(Timer::stop);
        return;
    };
    if !FOCUS.get() || !c.visible.get() || c.window.global::<crate::Theme>().get_reduce_motion() {
        MOVE.with(Timer::stop);
        return;
    }
    let now = Instant::now();
    let changed = state(|s| {
        let index = s.hover?;
        let (first, last) = s.range();
        if !(first..last).contains(&index) {
            s.hover = None;
            return None;
        }
        let m = s.moving.iter_mut().find(|m| m.index == index)?;
        if m.still || m.due > now {
            return None;
        }
        if !m.step(now) {
            m.still = true;
            m.pause();
            return None;
        }
        Some((index - first, m.image.clone()))
    });
    put_image(changed);
    animate(&c);
}

fn put_image(changed: Option<(usize, slint::Image)>) {
    let Some((row, image)) = changed else { return };
    let Some(model) = state(|s| s.cells.clone()) else {
        return;
    };
    if let Some(mut cell) = model.row_data(row) {
        cell.image = image;
        model.set_row_data(row, cell);
    }
}

/// El foco de la ventana cambió.
pub(super) fn focus(c: &Controller, focused: bool) {
    if FOCUS.replace(focused) != focused {
        if !focused {
            state(|s| {
                s.hover = None;
                for m in &mut s.moving {
                    m.pause();
                }
            });
        }
        animate(c);
    }
}

// --------------------------------------------------------------- acciones

fn pick_tab(c: &Controller, tab: i32) {
    let tab = tab.clamp(GIF, EMOJIS);
    state(|s| s.turn(tab));
    SEARCH.with(Timer::stop);
    let g = c.window.global::<Ui>();
    g.set_query("".into());
    g.set_tab(tab);
    if tab == STICKERS && state(|s| s.sources.is_empty()) {
        fill_sources(c);
    }
    fill(c);
}

/// De dónde pueden salir stickers (o sonidos): el servidor `here`, Discord
/// y los demás servidores.
pub(super) fn sources(c: &Controller, here: Option<u64>) -> (Vec<u64>, Vec<SharedString>) {
    let store = lock(&c.store);
    let mut ids: Vec<u64> = here.into_iter().collect();
    ids.push(0);
    ids.extend(
        store
            .guilds()
            .iter()
            .map(|g| g.id)
            .filter(|g| Some(*g) != here),
    );
    let names = ids
        .iter()
        .map(|id| match id {
            0 => "Discord".into(),
            id => store
                .guilds()
                .iter()
                .find(|g| g.id == *id)
                .map(|g| display_line(&g.name).into())
                .unwrap_or_default(),
        })
        .collect();
    (ids, names)
}

fn fill_sources(c: &Controller) {
    let here = c.state.borrow().open.and_then(|ch| {
        lock(&c.store)
            .channel_ref(ch)
            .and_then(|channel| channel.guild)
    });
    let (ids, names) = sources(c, here);
    // Los de Discord, al final: antes van los de los servidores.
    let mut list: Vec<_> = ids.into_iter().zip(names).collect();
    list.sort_by_key(|s| s.0 == 0);
    state(|s| s.sources = list);
}

fn search(c: &Controller, query: &str) {
    let tab = state(|s| {
        s.query = query.to_owned();
        s.tab
    });
    if tab != GIF || state(|s| s.view == REACTIONS) {
        fill(c);
        return;
    }
    let generation = c.generation;
    SEARCH.with(|t| {
        t.start(TimerMode::SingleShot, SEARCH_DELAY, move || {
            if let Some(c) = current().filter(|c| c.generation == generation)
                && state(|s| s.open && s.tab == GIF)
            {
                fill(&c);
            }
        });
    });
}

/// GIF o sticker `index`. `true` si el selector puede cerrarse.
fn send(c: &Controller, index: usize, reply: &str, draft_channel: &str) -> bool {
    let Some(entry) = state(|s| s.entries.get(index).cloned()) else {
        return false;
    };
    match entry {
        Entry::Gif(gif) if gif.url.is_empty() => {
            let g = c.window.global::<Ui>();
            // Una categoría busca su nombre.
            state(|s| s.query = gif.title.clone());
            g.set_query(gif.title.into());
            fill(c);
            false
        }
        Entry::Gif(gif) => {
            if !c.attach.borrow().files.is_empty() {
                c.show_error(t!("Envía o quita antes los archivos elegidos."));
                return false;
            }
            c.send(&gif.url, reply, draft_channel)
        }
        Entry::Sticker { info, blocked } => {
            let Some(channel) = c.draft_target(draft_channel) else {
                return false;
            };
            if !blocked.is_empty() {
                return false;
            }
            if let Some(locked) = super::composer_lock(&lock(&c.store), channel) {
                c.show_error(&format!("{locked}."));
                return false;
            }
            if is_pending_id(reply) {
                c.show_error(t!(NOT_SENT_YET));
                return false;
            }
            c.command(UiCommand::Media(MediaOp::Sticker {
                channel,
                sticker: info.id,
                reply_to: reply.parse().ok(),
            }))
        }
        Entry::Emoji { .. } => false,
    }
}

pub(super) fn on_update(c: &Controller, u: &UiUpdate) -> bool {
    match u {
        UiUpdate::Media(MediaReply::List { tag, body }) if state(|s| s.waiting == Some(*tag)) => {
            listed(c, body);
            true
        }
        UiUpdate::Media(MediaReply::List { tag, body }) if state(|s| s.renewing == Some(*tag)) => {
            renewed(c, body);
            true
        }
        UiUpdate::Media(MediaReply::File { tag, body }) => {
            let asked = state(|s| {
                let at = s.files.iter().position(|f| f.0 == *tag)?;
                Some(s.files.remove(at))
            });
            let Some((_, index, attempt)) = asked else {
                return false;
            };
            // Descartar respuestas tardías antes de abrir el códec.
            if !c.visible.get()
                || !state(|s| {
                    let (a, b) = s.range();
                    (a..b).contains(&index)
                })
            {
                return true;
            }
            let moving = body
                .as_ref()
                .and_then(|b| Moving::new(index, Arc::clone(b)));
            if let Some(mut m) = moving {
                let at = state(|s| {
                    let (first, last) = s.range();
                    if !(first..last).contains(&index) {
                        return None;
                    }
                    let image = m.image.clone();
                    if s.hover != Some(index) {
                        m.pause();
                    }
                    s.moving.retain(|old| old.index != index);
                    s.moving.push(m);
                    Some((index - first, image))
                });
                put_image(at);
                animate(c);
            } else {
                // No llegó o no se entiende: la dirección siguiente.
                ask_file(c, index, attempt + 1);
            }
            true
        }
        _ => false,
    }
}

fn listed(c: &Controller, body: &Result<Vec<u8>, String>) {
    const UNREADABLE: &str = "La respuesta de Discord no se pudo leer.";
    if state(|s| s.tab) != GIF {
        // Un servidor que falla no deja a los demás sin stickers.
        let list = body.as_ref().ok().and_then(|b| media::parse_stickers(b));
        let query = state(|s| {
            s.waiting = None;
            let known = |id: u64| s.stickers.iter().any(|l| l.0 == id);
            let next = s.sources.iter().map(|x| x.0).find(|id| !known(*id));
            if let Some(source) = next {
                s.stickers.push((source, list.unwrap_or_default()));
            }
            s.query.trim().to_owned()
        });
        fill_stickers(c, &query, true);
        return;
    }
    let failed = |text: &str| set_entries(c, Vec::new(), Sections::new(), text);
    let body = match body {
        Ok(b) => b,
        Err(text) => {
            failed(&tf!("No se pudo cargar: {}", text));
            return;
        }
    };
    if state(|s| s.view == FAVORITES && s.query.trim().is_empty()) {
        let Some(list) = media::parse_favorites(body) else {
            failed(t!(UNREADABLE));
            return;
        };
        state(|s| s.favorites = Some(list.clone()));
        show_gifs(c, list);
        return;
    }
    match media::parse_gifs(body) {
        Some(gifs) => {
            if gifs.iter().any(|g| !g.url.is_empty()) {
                state(|s| s.last_gifs = gifs.clone());
            }
            show_gifs(c, gifs);
        }
        None => failed(t!(UNREADABLE)),
    }
}

impl Controller {
    /// Abre el selector para el editor (`target` vacío) o para reaccionar al
    /// mensaje `target`.
    pub(super) fn open_picker(&self, target: &str) {
        if !target.is_empty() && is_pending_id(target) {
            self.show_error(t!(NOT_SENT_YET));
            return;
        }
        self.state.borrow_mut().picker_target = target.to_owned();
        let model = Rc::new(VecModel::default());
        let g = self.window.global::<Ui>();
        g.set_reacting(!target.is_empty());
        g.set_gif_view(FAVORITES);
        g.set_cells(ModelRc::from(Rc::clone(&model)));
        state(|s| {
            *s = State {
                open: true,
                cells: Some(model),
                stickers: KEPT
                    .take()
                    .filter(|k| k.0.elapsed() < STICKERS_FRESH)
                    .map_or_else(Vec::new, |k| k.1),
                ..State::default()
            };
        });
        pick_tab(self, EMOJIS);
        self.window.set_picker_open(true);
    }

    pub(super) fn close_picker(&self) {
        self.window.set_picker_open(false);
        self.state.borrow_mut().picker_target.clear();
        let old = state(std::mem::take);
        if !old.open {
            return;
        }
        // Solo los nombres: reabrir no repite una petición por servidor.
        if !old.stickers.is_empty() {
            KEPT.set(Some((Instant::now(), old.stickers)));
        }
        SEARCH.with(Timer::stop);
        MOVE.with(Timer::stop);
        if !old.files.is_empty() {
            self.command(UiCommand::Media(MediaOp::DropFiles));
        }
        let g = self.window.global::<Ui>();
        g.set_cells(ModelRc::default());
        g.set_titles(ModelRc::default());
        g.set_total(0);
        g.set_query("".into());
        g.set_status("".into());
    }

    /// Emoji `index` elegido: una reacción para el mensaje apuntado, o texto
    /// en `cursor` del editor; devuelve el cursor nuevo.
    pub(super) fn picker_chosen(&self, index: usize, text: &str, cursor: usize) -> usize {
        let pick = state(|s| match s.entries.get(index) {
            Some(Entry::Emoji {
                pick, blocked: "", ..
            }) => Some(pick.clone()),
            _ => None,
        });
        let target = self.state.borrow().picker_target.clone();
        self.close_picker();
        let Some(pick) = pick else {
            return cursor;
        };
        remember(&pick);
        refresh_quick(self);
        if !target.is_empty() {
            if let Some(key) = pick.reaction_key() {
                self.react(&target, &key, true);
            }
            return cursor;
        }
        let (shown, token) = pick.editor_text();
        if let Some(token) = token {
            self.state.borrow_mut().mentions.add(&shown, &token);
        }
        let cursor = cursor.min(text.len());
        if !text.is_char_boundary(cursor) {
            return cursor;
        }
        let (new, pos) = compose::complete(text, cursor, cursor, &shown);
        self.set_draft(new);
        pos
    }
}

/// Llegó alguna imagen: las celdas a la vista se repasan.
pub(super) fn refresh_images(c: &Controller) {
    if state(|s| s.open && s.tab != GIF) {
        show(c);
    }
    // Alguno de los tres de la barra esperaba su imagen.
    let waiting = |e: QuickEmoji| e.key != e.label && e.image.size().width == 0;
    if c.window
        .global::<QuickReact>()
        .get_emojis()
        .iter()
        .any(waiting)
    {
        refresh_quick(c);
    }
}

/// Acciones de la app falsa, sin clics.
#[cfg(feature = "mock")]
#[derive(Debug, Clone, Copy)]
#[allow(dead_code)] // solo la app falsa
pub enum SelectorScript {
    /// Abre el selector en esta pestaña.
    Tab(i32),
    Search(&'static str),
    /// Favoritos, tendencias o categorías de GIF.
    Source(i32),
    Focus,
    View(i32),
    /// Elige la celda.
    Pick(usize),
    Close,
}

#[cfg(feature = "mock")]
#[allow(dead_code)] // solo la app falsa
pub fn selector_script(action: SelectorScript) {
    let Some(c) = current() else {
        return;
    };
    let g = c.window.global::<Ui>();
    match action {
        SelectorScript::Tab(tab) => {
            if !state(|s| s.open) {
                c.open_picker("");
            }
            pick_tab(&c, tab);
        }
        SelectorScript::Search(q) => {
            g.set_query(q.into());
            search(&c, q);
        }
        SelectorScript::Source(i) => {
            g.invoke_pick_view(i);
        }
        SelectorScript::Focus => focus(&c, true),
        SelectorScript::View(row) => g.invoke_view(row),
        SelectorScript::Pick(i) => {
            let channel = c.state.borrow().open.unwrap_or_default().to_string();
            if state(|s| s.tab) == EMOJIS {
                c.picker_chosen(i, "", 0);
            } else if send(&c, i, "", &channel) {
                c.close_picker();
            }
        }
        SelectorScript::Close => c.close_picker(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_gif_list_on_its_way_is_not_taken_for_stickers() {
        let mut s = State {
            tab: GIF,
            query: "gato".into(),
            waiting: Some(7),
            ..State::default()
        };
        s.turn(STICKERS);
        assert_eq!((s.tab, s.waiting), (STICKERS, None));
        assert!(s.query.is_empty());
        // Volver a pulsar la misma no repite lo que ya viene.
        s.waiting = Some(8);
        s.turn(STICKERS);
        assert_eq!(s.waiting, Some(8));
    }

    #[test]
    fn section_windows_match_the_visible_grid() {
        let sections = vec![(0, "A".into()), (13, "B".into()), (36, "C".into())];
        for row in 0..20 {
            let hits: Vec<_> = (0..72)
                .filter(|&i| {
                    let y = place(STICKERS, &sections, 72, i).1;
                    let top = row as f32 * 95.;
                    (top - 95. ..top + 570.).contains(&y)
                })
                .collect();
            let first = hits.first().copied().unwrap_or(72);
            assert_eq!(
                window(row, STICKERS, &sections, 72),
                (first, hits.last().map_or(first, |i| i + 1))
            );
        }
    }

    #[test]
    fn two_hundred_gif_rows_only_play_the_hovered_thumbnail() {
        let entries: Vec<_> = (0..400)
            .map(|i| {
                Entry::Gif(Gif {
                    width: if i % 2 == 0 { 200 } else { 100 },
                    height: 100,
                    title: String::new(),
                    url: String::new(),
                    src: String::new(),
                })
            })
            .collect();
        let mut s = State {
            tiles: mosaic(&entries),
            entries,
            tab: GIF,
            ..Default::default()
        };
        for pair in s.tiles.as_chunks::<2>().0 {
            assert!((pair[0].w + pair[1].w - 380.).abs() < 0.01);
            assert!(((pair[0].w - 6.) / (pair[0].h - 6.) - 2.).abs() < 0.01);
            assert_eq!(pair[0].y, pair[1].y);
        }
        for i in 0..200 {
            s.row = (s.tiles[i * 2].y / 16.) as usize;
            let (first, last) = s.range();
            assert!((first..last).contains(&(i * 2)));
            assert!(last - first <= 8);
        }
        let index = s.range().0;
        let mut tile = Moving::new(index, gif(3)).unwrap();
        tile.pause();
        assert!(tile.frames.is_none());
        s.moving.push(tile);
        assert!(!s.playing());
        s.hover = Some(index);
        assert!(s.playing());
        s.hover = None;
        assert!(!s.playing());
    }

    #[test]
    fn only_the_visible_rows_are_handed_out() {
        let none = Sections::new();
        assert_eq!(window(0, EMOJIS, &none, 5000), (0, 100));
        assert_eq!(window(10, EMOJIS, &none, 5000), (90, 200));
        assert_eq!(window(0, GIF, &none, 5), (0, 5));
        assert_eq!(window(99, STICKERS, &none, 8), (8, 8));
    }

    #[test]
    fn each_server_starts_its_own_row() {
        // 5 de un servidor (dos filas) y 40 de otro.
        let s: Sections = vec![(0, "A".into()), (5, "B".into())];
        assert_eq!(place(STICKERS, &s, 45, 0), (0, TITLE_H));
        assert_eq!(place(STICKERS, &s, 45, 4), (0, TITLE_H + 95.));
        assert_eq!(place(STICKERS, &s, 45, 5), (0, 2. * TITLE_H + 190.));
        assert_eq!(place(STICKERS, &s, 45, 8), (3, 2. * TITLE_H + 190.));
        let (first, last) = window(0, STICKERS, &s, 45);
        assert_eq!(first, 0);
        assert!((17..=25).contains(&last), "{last}");
        // Abajo del todo no se entrega el principio.
        assert!(window(9, STICKERS, &s, 45).0 > 5);
    }

    #[test]
    fn recents_round_trip_without_repeats() {
        let custom = Pick::Custom {
            id: 9,
            name: "hola".into(),
            animated: true,
        };
        let smile = Pick::Unicode(compose::EMOJIS[0].0);
        remember(&smile);
        remember(&custom);
        remember(&smile);
        remember(&smile);
        remember(&custom);
        assert_eq!(recents(), vec![smile, custom]);
        assert!(parse_recent("basura\n:x\nb:x:1\n::1").is_empty());
        assert_eq!(uses()[0].1, 2);
        for e in compose::EMOJIS {
            remember(&Pick::Unicode(e.0));
        }
        assert_eq!(recents().len(), MAX_RECENT);
    }

    #[test]
    fn reactions_are_local_and_unique() {
        let gifs = ["Wow", "Gato", "Gracias"].map(|title| Gif {
            title: title.into(),
            url: title.into(),
            ..Gif::default()
        });
        assert_eq!(reactions(gifs.iter().chain(gifs.iter()), "").len(), 2);
        assert_eq!(reactions(gifs.iter(), "GAT"), vec![gifs[1].clone()]);
    }

    #[test]
    fn quick_bar_takes_the_most_used() {
        // Una línea sin número es de una versión anterior.
        let list = parse_uses("😂\t2\n:gato:9\t7\n👍\n❤️\t2\n😂\tx");
        assert_eq!(
            list.iter().map(|u| u.1).collect::<Vec<_>>(),
            [2, 7, 1, 2, 1]
        );
        let names = |picks: Vec<Pick>| -> Vec<String> {
            picks.iter().filter_map(Pick::reaction_key).collect()
        };
        let top = names(top_three(&list, &|_| true));
        assert_eq!(top, ["gato:9", "😂", "❤️"]);
        // El emoji de otro servidor no vale aquí.
        let top = names(top_three(&list, &|p| matches!(p, Pick::Unicode(_))));
        assert_eq!(top, ["😂", "❤️", "👍"]);
        assert_eq!(names(top_three(&[], &|_| true)), ["👍", "❤️", "😂"]);
    }

    fn gif(frames: u8) -> Arc<[u8]> {
        use image::codecs::gif::GifEncoder;
        let mut out = Vec::new();
        {
            let mut e = GifEncoder::new(&mut out);
            for i in 0..frames {
                let px = image::RgbaImage::from_pixel(8, 4, image::Rgba([i * 80, 0, 0, 255]));
                e.encode_frame(image::Frame::new(px)).unwrap();
            }
        }
        out.into()
    }

    #[test]
    fn gifs_step_and_start_over() {
        let mut m = Moving::new(0, gif(3)).unwrap();
        for _ in 0..7 {
            assert!(m.step(Instant::now()));
        }
        assert_eq!(m.image.size().width, 8);
        assert!(m.due > Instant::now());
        assert!(Moving::new(0, Arc::from(&b"GIF89a\x00"[..])).is_none());
        assert!(Moving::new(0, Arc::from(&b"nada"[..])).is_none());
    }

    #[test]
    fn a_still_webp_is_shown_once() {
        let mut out = Vec::new();
        let px = image::RgbaImage::from_pixel(8, 4, image::Rgba([9, 80, 0, 255]));
        image::codecs::webp::WebPEncoder::new_lossless(&mut out)
            .encode(&px, 8, 4, image::ExtendedColorType::Rgba8)
            .unwrap();
        let m = Moving::new(0, out.into()).unwrap();
        assert!(m.still && m.frames.is_none() && m.data.is_empty());
        assert_eq!(m.image.size().width, 8);
    }
}
