//! GIF del chat que se mueven solos, en bucle, sin sonido ni controles. Se
//! decodifican aquí cuadro a cuadro desde un archivo pequeño (la variante
//! reducida del proxy de Discord o la del propio proveedor): nunca hay más
//! de un cuadro por GIF en memoria, como mucho se mueven dos a la vez y al
//! salir de la vista se suelta todo. Los que solo existen en MP4 siguen con
//! el reproductor (`chat_video`).

use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::Cursor;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dl_core::cdn;
use dl_core::media::Gif;
use dl_core::model::{Attachment, Embed};
use image::codecs::gif::GifDecoder;
use image::codecs::webp::WebPDecoder;
use image::{AnimationDecoder, Frames, ImageDecoder, RgbaImage};
use slint::{ComponentHandle, Image, Rgb8Pixel, SharedPixelBuffer, SharedString, Timer, TimerMode};

use super::voice_notes::next_tag;
use super::{Controller, attachment_box, current, panes};
use crate::ChatGif as Ui;
use crate::bridge::{UiCommand, UiUpdate};
use crate::images;
use crate::net::{MediaOp, MediaReply};

/// GIF moviéndose a la vez.
const SLOTS: usize = 2;
/// Archivo de un GIF como mucho.
const MAX_FILE: usize = 1536 * 1024;
/// Lo que suman archivos, lienzos y cuadros de todos, con el pico del cuadro
/// que se está decodificando.
const BUDGET: usize = 3_000_000;
/// Caja que se pide: de ahí a la de 400×300 del chat se estira.
const BOX: (u32, u32) = (320, 240);
/// Lo mismo en una celda del selector (184×106).
const CELL: (u32, u32) = (220, 220);
/// 15 cuadros por segundo como mucho.
const FRAME: Duration = Duration::from_millis(66);
/// Cuadros que se saltan de una vez para no ir a cámara lenta.
const MAX_SKIP: usize = 4;
/// Sin noticias de su tarjeta (avisa cada 300 ms): ya no está a la vista.
const GONE: Duration = Duration::from_millis(1200);
/// GIF que no se pudieron leer y no se vuelven a pedir en este canal.
const MAX_FAILED: usize = 64;
/// `Attachment.flags`: la imagen se mueve.
const IS_ANIMATED: u32 = 1 << 5;

// ---------------------------------------------------------------- de dónde

fn extension(url: &str) -> Option<&str> {
    let path = url.split(['?', '#']).next()?;
    path.rsplit('/').next()?.rsplit_once('.').map(|(_, e)| e)
}

fn moves(ext: Option<&str>) -> bool {
    ext.is_some_and(|e| e.eq_ignore_ascii_case("gif") || e.eq_ignore_ascii_case("webp"))
}

/// `url` del proxy de Discord reducida a [`BOX`], con `extra` al final.
fn proxied(url: &str, w: u32, h: u32, extra: &str) -> Option<String> {
    boxed(url, (w, h), BOX, extra)
}

fn boxed(url: &str, (w, h): (u32, u32), max: (u32, u32), extra: &str) -> Option<String> {
    let url = url.split('#').next()?;
    let (bw, bh) = attachment_box(Some(w), Some(h), max);
    if let Some(mut u) = cdn::resized(url, bw, bh, w, h) {
        u.push_str(extra);
        return Some(u);
    }
    // El proxy de enlaces externos; `resized` solo conoce el de adjuntos.
    (cdn::allowed_embed_image(url) && !cdn::allowed(url)).then(|| {
        let sep = if url.contains('?') { '&' } else { '?' };
        format!("{url}{sep}width={bw}&height={bh}{extra}")
    })
}

/// La dirección original dentro de una del proxy
/// (`…/external/<firma>/https/sitio/ruta`).
fn original(proxy: &str) -> Option<String> {
    let path = proxy.split(['?', '#']).next()?;
    let (_, rest) = path.split_once("/external/")?;
    let (_, rest) = rest.split_once("/https/")?;
    Some(format!("https://{rest}"))
}

/// La variante GIF o WebP pequeña de `url` en Tenor o Giphy, que la nombran
/// con el mismo id que el MP4. Klipy da a cada formato un nombre al azar:
/// solo sirve su dirección si ya es un GIF o un WebP.
fn provider(url: &str) -> Option<String> {
    let (host, path) = url.strip_prefix("https://")?.split_once('/')?;
    let host_is = |d: &str| {
        host.strip_suffix(d)
            .is_some_and(|s| s.is_empty() || s.ends_with('.'))
    };
    let plain = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    };
    let parts: Vec<&str> = path.split(['?', '#']).next()?.split('/').collect();
    if host_is("tenor.com") || host_is("tenor.co") {
        // 11 caracteres de id y 5 de formato: AAAAM es el GIF de 220 px.
        let id = parts
            .iter()
            .find(|s| s.len() == 16 && plain(s) && s[11..].starts_with("AAA"))?;
        return Some(format!("https://media.tenor.com/{}AAAAM/a.gif", &id[..11]));
    }
    if host_is("giphy.com") {
        let at = parts.iter().position(|s| *s == "media")?;
        let id = parts.get(parts.len().checked_sub(2)?)?;
        return (at + 1 < parts.len() - 1 && plain(id))
            .then(|| format!("https://media.giphy.com/media/{id}/200w.webp"));
    }
    (host_is("klipy.com") && moves(extension(url))).then(|| url.to_owned())
}

fn push(out: &mut Vec<String>, url: Option<String>) {
    if let Some(u) = url.filter(|u| cdn::allowed_gif(u) && u.len() <= 2048 && !out.contains(u)) {
        out.push(u);
    }
}

/// De dónde sacar el GIF de un embed, por orden. Vacío: no es un GIF o solo
/// hay MP4.
pub fn embed_sources(e: &Embed) -> Vec<String> {
    let mut out = Vec::new();
    if !matches!(e.kind.as_deref(), Some("gifv" | "image")) {
        return out;
    }
    let pictures = [&e.thumbnail, &e.image];
    for img in pictures.into_iter().flatten() {
        let Some(proxy) = img.proxy_url.as_deref() else {
            continue;
        };
        let (w, h) = (img.width.unwrap_or(0), img.height.unwrap_or(0));
        if original(proxy).is_some_and(|u| {
            let ext = extension(&u);
            // Un WebP suelto suele ser una foto; el de un «gifv», el GIF.
            moves(ext) && (e.kind.as_deref() == Some("gifv") || ext != Some("webp"))
        }) {
            push(&mut out, proxied(proxy, w, h, "&format=webp&animated=true"));
        }
    }
    if e.kind.as_deref() == Some("gifv") {
        let video = e.video.as_deref();
        let known = pictures
            .into_iter()
            .flatten()
            .filter_map(|i| original(i.proxy_url.as_deref()?))
            .chain(video.and_then(|v| v.url.as_deref()).map(str::to_owned))
            .chain(video.and_then(|v| original(v.proxy_url.as_deref()?)));
        for url in known {
            push(&mut out, provider(&url));
        }
    }
    out
}

/// Imagen fija de un embed animado: el proxy la reduce, en vez de bajar el
/// GIF entero para enseñar su primer cuadro.
pub fn still(proxy: &str, w: u32, h: u32) -> Option<String> {
    moves(extension(&original(proxy)?))
        .then(|| proxied(proxy, w, h, "&format=webp"))
        .flatten()
}

/// Lo mismo para un adjunto: `.gif`, o `.webp` que Discord marca animado.
pub fn attachment_sources(a: &Attachment) -> Vec<String> {
    let is = |kind: &str| {
        extension(&a.filename).is_some_and(|e| e.eq_ignore_ascii_case(kind))
            || a.content_type.as_deref().is_some_and(|t| {
                t.strip_prefix("image/")
                    .is_some_and(|t| t.eq_ignore_ascii_case(kind))
            })
    };
    let mut out = Vec::new();
    if !(is("gif") || is("webp") && a.flags & IS_ANIMATED != 0) {
        return out;
    }
    let proxy = if a.proxy_url.is_empty() {
        &a.url
    } else {
        &a.proxy_url
    };
    let proxy = proxy.replacen(
        "https://cdn.discordapp.com/",
        "https://media.discordapp.net/",
        1,
    );
    let (w, h) = (a.width.unwrap_or(0), a.height.unwrap_or(0));
    push(
        &mut out,
        proxied(&proxy, w, h, "&format=webp&animated=true"),
    );
    if a.size > 0 && a.size as usize <= MAX_FILE {
        push(&mut out, Some(a.url.to_string()));
    }
    out
}

/// De dónde sacar la miniatura de un GIF del selector, por orden: la variante
/// pequeña del proveedor, la que reduce Discord, el archivo tal cual y, si
/// nada se mueve, una imagen fija.
pub fn picker_sources(g: &Gif) -> Vec<String> {
    let mut out = Vec::new();
    let known = [&g.src, &g.url];
    for url in known {
        push(&mut out, provider(url));
        push(&mut out, original(url).and_then(|u| provider(&u)));
    }
    // Sin medidas se pide un cuadrado: el proxy conserva la proporción.
    let size = if g.width == 0 || g.height == 0 {
        CELL
    } else {
        (g.width, g.height)
    };
    let proxies = known.map(|u| {
        u.replacen(
            "https://cdn.discordapp.com/",
            "https://media.discordapp.net/",
            1,
        )
    });
    for url in &proxies {
        push(
            &mut out,
            boxed(url, size, CELL, "&format=webp&animated=true"),
        );
    }
    for url in known.into_iter().filter(|u| moves(extension(u))) {
        push(&mut out, Some(url.clone()));
    }
    for url in &proxies {
        push(&mut out, boxed(url, size, CELL, "&format=webp"));
    }
    out
}

// -------------------------------------------------------------- un GIF

fn open(data: &Arc<[u8]>) -> Option<(Frames<'static>, usize)> {
    let reader = Cursor::new(Arc::clone(data));
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(8 * 1024 * 1024);
    let size = |(w, h): (u32, u32)| {
        let px = (w as usize).checked_mul(h as usize)?;
        (px > 0 && px <= BUDGET / 7).then_some(px)
    };
    if data.starts_with(b"GIF8") {
        let mut d = GifDecoder::new(reader).ok()?;
        let px = size(d.dimensions())?;
        d.set_limits(limits).ok()?;
        return Some((d.into_frames(), px));
    }
    let mut d = WebPDecoder::new(reader).ok()?;
    let px = size(d.dimensions())?;
    d.set_limits(limits).ok()?;
    d.has_animation().then(|| (d.into_frames(), px))
}

/// Archivo, lienzo RGBA y cuadro RGB a la vista.
fn held(file: usize, px: usize) -> usize {
    file + px * 7
}

/// Caben a la vez estos GIF (bytes del archivo y píxeles), contando la copia
/// de paso del cuadro que se decodifica.
fn fits(gifs: &[(usize, usize)]) -> bool {
    let rest: usize = gifs.iter().map(|g| held(g.0, g.1)).sum();
    let passing = gifs.iter().map(|g| g.1 * 11).max().unwrap_or(0);
    rest + passing <= BUDGET
}

struct Movie {
    data: Arc<[u8]>,
    px: usize,
    frames: Option<Frames<'static>>,
    /// Cuadros dados en esta vuelta.
    count: usize,
    due: Instant,
}

enum Step {
    Wait,
    Show(Image),
    /// Roto, o un solo cuadro: no hay nada que mover.
    Over,
}

impl Movie {
    fn new(data: Arc<[u8]>, now: Instant) -> Option<Self> {
        let bytes = Arc::clone(&data);
        let (frames, px) = images::catch_decode(move || open(&bytes)).ok()??;
        Some(Movie {
            data,
            px,
            frames: Some(frames),
            count: 0,
            due: now,
        })
    }

    /// Los bytes son ajenos: un fallo del decodificador no tumba la app.
    fn next(&mut self) -> Option<(RgbaImage, Duration)> {
        let data = Arc::clone(&self.data);
        let mut frames = self.frames.take();
        let (frame, frames, again) = images::catch_decode(move || {
            if let Some(Ok(f)) = frames.as_mut().and_then(Iterator::next) {
                return Some((f, frames, false));
            }
            // Fin (o un cuadro roto): otra vuelta. El decodificador viejo se
            // suelta antes de abrir el nuevo.
            drop(frames.take());
            frames = Some(open(&data)?.0);
            let f = frames.as_mut()?.next()?.ok()?;
            Some((f, frames, true))
        })
        .ok()??;
        if again {
            if self.count <= 1 {
                return None;
            }
            self.count = 0;
        }
        self.count += 1;
        self.frames = frames;
        let (num, den) = frame.delay().numer_denom_ms();
        // Como los navegadores: un retardo de 0 o 10 ms son 100.
        let ms = match num / den.max(1) {
            0..=10 => 100,
            ms => u64::from(ms).min(10_000),
        };
        Some((frame.into_buffer(), Duration::from_millis(ms)))
    }

    fn step(&mut self, now: Instant, back: slint::Color) -> Step {
        if now < self.due {
            return Step::Wait;
        }
        let mut shown = None;
        for _ in 0..MAX_SKIP {
            let Some((px, delay)) = self.next() else {
                return Step::Over;
            };
            shown = Some(px);
            self.due += delay;
            if self.due > now {
                break;
            }
        }
        // El atraso que quede no se arrastra.
        self.due = self.due.max(now);
        shown.map_or(Step::Over, |px| Step::Show(flat(&px, back)))
    }
}

/// El cuadro sobre el fondo de la tarjeta (debajo está la imagen fija, que
/// no debe asomar por las partes transparentes).
fn flat(rgba: &RgbaImage, back: slint::Color) -> Image {
    let back = [back.red(), back.green(), back.blue()];
    let mut out = SharedPixelBuffer::<Rgb8Pixel>::new(rgba.width(), rgba.height());
    for (to, from) in out.make_mut_slice().iter_mut().zip(rgba.pixels()) {
        let [r, g, b, a] = from.0;
        let over = |v: u8, under: u8| {
            let (v, under, a) = (u32::from(v), u32::from(under), u32::from(a));
            ((v * a + under * (255 - a)) / 255) as u8
        };
        *to = if a == 255 {
            Rgb8Pixel::new(r, g, b)
        } else {
            Rgb8Pixel::new(over(r, back[0]), over(g, back[1]), over(b, back[2]))
        };
    }
    Image::from_rgb8(out)
}

// --------------------------------------------------------- los que se mueven

struct Play {
    key: String,
    /// Direcciones por probar.
    left: std::vec::IntoIter<String>,
    /// Descarga en curso.
    tag: u32,
    movie: Option<Movie>,
    seen: Instant,
    hovered: bool,
}

impl Play {
    fn size(&self) -> Option<(usize, usize)> {
        self.movie.as_ref().map(|m| (m.data.len(), m.px))
    }
}

#[derive(Default)]
struct State {
    slots: [Option<Play>; SLOTS],
    failed: VecDeque<String>,
    /// Caben solos, pero no junto al otro: esperan su turno.
    crowded: Vec<String>,
}

impl State {
    /// El hueco para `key`, que está a la vista; `None` si le toca seguir
    /// quieto. El que tiene el ratón encima pasa delante.
    fn choose(&mut self, key: &str, hovered: bool) -> Option<usize> {
        if self.failed.iter().any(|f| f == key) {
            return None;
        }
        if self.crowded.iter().any(|k| k == key) {
            if self.slots.iter().all(Option::is_none) {
                return Some(0);
            }
            // Nadie más cabe con él: echa a los demás.
            return hovered.then(|| {
                self.slots = Default::default();
                0
            });
        }
        self.slots.iter().position(Option::is_none).or_else(|| {
            hovered
                .then(|| self.slots.iter().flatten().position(|p| !p.hovered))
                .flatten()
        })
    }

    fn fail(&mut self, slot: usize) {
        if let Some(p) = self.slots[slot].take() {
            if self.failed.len() >= MAX_FAILED {
                self.failed.pop_front();
            }
            self.failed.push_back(p.key);
        }
    }

    fn prune(&mut self, now: Instant) {
        for s in &mut self.slots {
            if s.as_ref()
                .is_some_and(|p| now.saturating_duration_since(p.seen) > GONE)
            {
                *s = None;
            }
        }
    }
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
    static CLOCK: Timer = Timer::default();
}

fn state<T>(f: impl FnOnce(&mut State) -> T) -> T {
    STATE.with(|s| f(&mut s.borrow_mut()))
}

pub(super) fn connect(c: &Rc<Controller>) {
    let weak = Rc::downgrade(c);
    c.window.global::<Ui>().on_here(move |key, hovered| {
        if let Some(c) = weak.upgrade() {
            here(&c, &key, hovered);
        }
    });
}

/// Una tarjeta con GIF está a la vista.
fn here(c: &Controller, key: &str, hovered: bool) {
    if !hovered {
        state(|s| {
            for slot in &mut s.slots {
                if slot.as_ref().is_some_and(|p| p.key == key) {
                    *slot = None;
                }
            }
        });
        sync(c);
        return;
    }
    if !showing(c) {
        rest(c);
        return;
    }
    let now = Instant::now();
    let slot = state(|s| {
        s.prune(now);
        if let Some(p) = s.slots.iter_mut().flatten().find(|p| p.key == key) {
            p.seen = now;
            p.hovered = hovered;
            return None;
        }
        s.choose(key, hovered)
    });
    if let Some(slot) = slot
        && let Some(sources) = sources_of(c, key)
    {
        state(|s| {
            s.slots[slot] = Some(Play {
                key: key.to_owned(),
                left: sources.into_iter(),
                tag: 0,
                movie: None,
                seen: now,
                hovered,
            });
        });
        ask(c, slot);
    }
    sync(c);
}

/// `key` es «id del mensaje/índice del adjunto» ([`super::RowData::to_item`]).
fn sources_of(c: &Controller, key: &str) -> Option<Vec<String>> {
    let (id, index) = key.rsplit_once('/')?;
    let index: usize = index.parse().ok()?;
    panes::any_row(c, &|r| {
        let gif = &(r.id == id).then(|| r.attachments.get(index))??.gif;
        (!gif.is_empty()).then(|| gif.clone())
    })
}

/// Pide la dirección siguiente del hueco; sin ninguna, el GIF se queda
/// quieto.
fn ask(c: &Controller, slot: usize) {
    let Some(url) = state(|s| s.slots[slot].as_mut().and_then(|p| p.left.next())) else {
        state(|s| s.fail(slot));
        return;
    };
    let tag = next_tag();
    let sent = c.commands.try_send(UiCommand::Media(MediaOp::File {
        tag,
        url,
        max: MAX_FILE,
        sticky: true,
    }));
    state(|s| {
        if sent.is_err() {
            // Cola llena: la tarjeta lo vuelve a pedir enseguida.
            s.slots[slot] = None;
        } else if let Some(p) = &mut s.slots[slot] {
            p.tag = tag;
        }
    });
}

pub(super) fn on_update(c: &Controller, u: &UiUpdate) -> bool {
    let UiUpdate::Media(MediaReply::File { tag, body }) = u else {
        return false;
    };
    let Some(slot) = state(|s| {
        s.slots
            .iter()
            .position(|p| p.as_ref().is_some_and(|p| p.tag == *tag))
    }) else {
        return false;
    };
    let now = Instant::now();
    let movie = body
        .as_ref()
        .and_then(|b| Movie::new(Arc::clone(b), now))
        .filter(|m| fits(&[(m.data.len(), m.px)]));
    match movie {
        None => ask(c, slot),
        Some(m) => state(|s| {
            let mut all: Vec<(usize, usize)> =
                s.slots.iter().flatten().filter_map(Play::size).collect();
            all.push((m.data.len(), m.px));
            if fits(&all) {
                if let Some(p) = &mut s.slots[slot] {
                    p.tag = 0;
                    p.movie = Some(m);
                }
            } else if let Some(p) = s.slots[slot].take()
                && !s.crowded.contains(&p.key)
            {
                s.crowded.push(p.key);
            }
        }),
    }
    sync(c);
    true
}

/// El reloj corre solo con algún GIF decodificándose, y lo que ya no se
/// mueve suelta su cuadro.
fn sync(c: &Controller) {
    let (keys, wanted) = state(|s| {
        let keys = s
            .slots
            .each_ref()
            .map(|p| p.as_ref().map(|p| p.key.clone()));
        (keys, s.slots.iter().flatten().any(|p| p.movie.is_some()))
    });
    let g = c.window.global::<Ui>();
    if g.get_key0() != keys[0].as_deref().unwrap_or_default() {
        put(&g, 0, "", Image::default());
    }
    if g.get_key1() != keys[1].as_deref().unwrap_or_default() {
        put(&g, 1, "", Image::default());
    }
    CLOCK.with(|t| {
        if wanted && !t.running() {
            t.start(TimerMode::Repeated, FRAME, tick);
        } else if !wanted && t.running() {
            t.stop();
        }
    });
}

fn put(g: &Ui, slot: usize, key: &str, frame: Image) {
    let key: SharedString = key.into();
    if slot == 0 {
        g.set_frame0(frame);
        if g.get_key0() != key {
            g.set_key0(key);
        }
    } else {
        g.set_frame1(frame);
        if g.get_key1() != key {
            g.set_key1(key);
        }
    }
}

fn tick() {
    let Some(c) = current() else {
        CLOCK.with(Timer::stop);
        STATE.take();
        return;
    };
    if !showing(&c) {
        rest(&c);
        return;
    }
    let now = Instant::now();
    let g = c.window.global::<Ui>();
    let back = g.get_back();
    state(|s| s.prune(now));
    for slot in 0..SLOTS {
        let step = state(|s| {
            let p = s.slots[slot].as_mut()?;
            let step = p.movie.as_mut()?.step(now, back);
            Some((p.key.clone(), step))
        });
        match step {
            Some((key, Step::Show(image))) => put(&g, slot, &key, image),
            Some((_, Step::Over)) => {
                // Un solo cuadro: quizá otra dirección sí se mueva.
                state(|s| {
                    if let Some(p) = &mut s.slots[slot] {
                        p.movie = None;
                    }
                });
                ask(&c, slot);
            }
            _ => {}
        }
    }
    sync(&c);
}

/// Suelta todos los GIF y olvida los fallos: otro canal, la bandeja o la
/// salida.
pub(super) fn stop(c: &Controller) {
    STATE.take();
    sync(c);
}

/// Ventana minimizada o tapada: se suelta todo y las tarjetas dejan de
/// avisar hasta que vuelva el foco.
fn rest(c: &Controller) {
    stop(c);
    c.window.global::<Ui>().set_active(false);
}

/// La ventana tiene el foco otra vez.
pub(super) fn focus(c: &Controller, focused: bool) {
    if focused {
        c.window.global::<Ui>().set_active(true);
    } else {
        rest(c);
    }
}

fn showing(c: &Controller) -> bool {
    c.visible.get()
        && !c.window.window().is_minimized()
        && !crate::system::native_hwnd(c.window.window()).is_some_and(covered)
}

/// (izquierda, arriba, derecha, abajo)
type Edges = (i32, i32, i32, i32);

/// `top` tapa `ours` entera (una ventana maximizada se sale 8 px).
fn covers(top: Edges, ours: Edges) -> bool {
    const SLACK: i32 = 10;
    top.0 <= ours.0 + SLACK
        && top.1 <= ours.1 + SLACK
        && top.2 >= ours.2 - SLACK
        && top.3 >= ours.3 - SLACK
}

/// La ventana activa es de otro programa y tapa la nuestra (un juego o un
/// navegador maximizado). El escritorio no cuenta: está debajo.
#[cfg(windows)]
fn covered(hwnd: isize) -> bool {
    use windows_sys::Win32::Foundation::{HWND, RECT};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetClassNameW, GetForegroundWindow, GetShellWindow, GetWindowRect, GetWindowThreadProcessId,
    };
    let edges = |h: HWND| {
        let mut r = RECT::default();
        // SAFETY: `r` es un RECT propio; con un asa que ya no existe la
        // función solo devuelve 0.
        (unsafe { GetWindowRect(h, &mut r) } != 0).then_some((r.left, r.top, r.right, r.bottom))
    };
    // SAFETY: sin argumentos.
    let (top, shell) = unsafe { (GetForegroundWindow(), GetShellWindow()) };
    if top.is_null() || top == shell || top as isize == hwnd {
        return false;
    }
    let mut pid = 0;
    let mut name = [0u16; 16];
    // SAFETY: `pid` y `name` son propios y el largo es el del búfer.
    let len = unsafe {
        GetWindowThreadProcessId(top, &mut pid);
        GetClassNameW(top, name.as_mut_ptr(), name.len() as i32)
    };
    let desktop = String::from_utf16_lossy(&name[..len.max(0) as usize]) == "WorkerW";
    if desktop || pid == std::process::id() {
        return false;
    }
    matches!((edges(top), edges(hwnd as HWND)), (Some(t), Some(o)) if covers(t, o))
}

#[cfg(not(windows))]
fn covered(_: isize) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const EXT: &str = "https://images-ext-1.discordapp.net/external/firma/https";

    fn sources(v: serde_json::Value) -> Vec<String> {
        embed_sources(&serde_json::from_str(&v.to_string()).unwrap())
    }

    #[test]
    fn tenor_and_giphy_give_their_small_file() {
        let got = sources(json!({"type": "gifv",
            "thumbnail": {"proxy_url": format!("{EXT}/media.tenor.com/AbCdEfGhIjKAAAAe/x.png"),
                          "width": 498, "height": 280},
            "video": {"url": "https://media.tenor.com/AbCdEfGhIjKAAAPo/x.mp4"}}));
        assert_eq!(got, ["https://media.tenor.com/AbCdEfGhIjKAAAAM/a.gif"]);
        let got = sources(json!({"type": "gifv",
            "video": {"url": "https://media4.giphy.com/media/v1.Y2lk/AbC123/giphy.mp4"}}));
        assert_eq!(got, ["https://media.giphy.com/media/AbC123/200w.webp"]);
        assert!(provider("https://eviltenor.com/AbCdEfGhIjKAAAPo/x.mp4").is_none());
        assert!(provider("https://media.giphy.com/giphy.mp4").is_none());
    }

    #[test]
    fn picker_finds_a_small_picture_for_every_favorite() {
        let first = |src: &str, url: &str| {
            let g = Gif {
                src: src.into(),
                url: url.into(),
                width: 800,
                height: 400,
                ..Gif::default()
            };
            picker_sources(&g).first().cloned().unwrap_or_default()
        };
        let page = "https://tenor.com/view/gato-gif-123";
        let small = "https://media.tenor.com/AbCdEfGhIjKAAAAM/a.gif";
        for src in [
            "https://media.tenor.com/AbCdEfGhIjKAAAPo/x.mp4",
            "https://media.tenor.com/AbCdEfGhIjKAAAP1/x.mp4",
            "https://media1.tenor.com/m/AbCdEfGhIjKAAAAC/x.gif",
            &format!("{EXT}/media.tenor.com/AbCdEfGhIjKAAAPo/x.mp4"),
        ] {
            assert_eq!(first(src, page), small, "{src}");
        }
        // Un adjunto enorme se pide reducido y con su firma.
        let file = "https://cdn.discordapp.com/attachments/1/2/image0.gif?ex=a&is=b&hm=c";
        assert_eq!(
            first(file, file),
            "https://media.discordapp.net/attachments/1/2/image0.gif?ex=a&is=b&hm=c&width=220&height=110&format=webp&animated=true"
        );
        // Al final, el archivo entero y una imagen fija.
        let g = Gif {
            src: file.into(),
            url: file.into(),
            ..Gif::default()
        };
        let all = picker_sources(&g);
        assert_eq!(all[1], file);
        assert!(all[2].ends_with("&format=webp"));
        assert!(picker_sources(&Gif::default()).is_empty());
    }

    #[test]
    fn klipy_only_moves_with_a_gif_or_webp_thumbnail() {
        let mp4 = json!({"url": "https://static.klipy.com/ii/h/14/af/azar.mp4"});
        let with = |name: &str| {
            sources(json!({"type": "gifv", "video": mp4,
                "thumbnail": {"proxy_url": format!("{EXT}/static.klipy.com/ii/h/14/af/{name}"),
                              "width": 498, "height": 498}}))
        };
        assert!(with("otro.jpg").is_empty());
        let got = with("otro.webp");
        assert_eq!(got.len(), 2);
        assert!(got[0].starts_with(EXT));
        assert!(got[0].ends_with("?width=240&height=240&format=webp&animated=true"));
        assert_eq!(got[1], "https://static.klipy.com/ii/h/14/af/otro.webp");
        // Un proveedor cualquiera nunca se contacta directamente.
        assert!(
            sources(json!({"type": "gifv", "video": {"url": "https://example.org/a.mp4"}}))
                .is_empty()
        );
        // Una foto enlazada no es un GIF; un .gif enlazado sí.
        let image = |file: &str| {
            sources(json!({"type": "image",
                "thumbnail": {"proxy_url": format!("{EXT}/example.org/{file}"),
                              "width": 100, "height": 50}}))
        };
        assert!(image("a.png").is_empty() && image("a.webp").is_empty());
        assert_eq!(image("a.gif").len(), 1);
    }

    #[test]
    fn animated_attachments() {
        let att = |name: &str, flags: u32, size: u32| {
            attachment_sources(
                &serde_json::from_str(&json!({"id": "1", "filename": name, "flags": flags,
                    "size": size, "width": 640, "height": 480,
                    "url": format!("https://cdn.discordapp.com/attachments/1/1/{name}?ex=1"),
                    "proxy_url": format!("https://media.discordapp.net/attachments/1/1/{name}?ex=1")}).to_string())
                .unwrap(),
            )
        };
        let got = att("a.GIF", 0, 500_000);
        assert_eq!(got.len(), 2);
        assert!(got[0].contains("ex=1") && got[0].contains("width=320"));
        assert!(got[0].ends_with("&format=webp&animated=true"));
        // El original solo si es pequeño.
        assert_eq!(att("a.gif", 0, 9_000_000).len(), 1);
        assert!(att("a.webp", 0, 1000).is_empty());
        assert_eq!(att("a.webp", IS_ANIMATED, 1000).len(), 2);
        assert!(att("a.png", IS_ANIMATED, 1000).is_empty());
    }

    fn gif(frames: u8, delay: u32) -> Arc<[u8]> {
        use image::codecs::gif::GifEncoder;
        let mut out = Vec::new();
        {
            let mut e = GifEncoder::new(&mut out);
            for i in 0..frames {
                let px = RgbaImage::from_pixel(8, 4, image::Rgba([i * 80, 0, 0, 255]));
                let delay = image::Delay::from_numer_denom_ms(delay, 1);
                e.encode_frame(image::Frame::from_parts(px, 0, 0, delay))
                    .unwrap();
            }
        }
        out.into()
    }

    #[test]
    fn frames_loop_and_keep_the_pace() {
        let start = Instant::now();
        let back = slint::Color::from_rgb_u8(9, 9, 9);
        let mut m = Movie::new(gif(3, 100), start).unwrap();
        let mut shown = 0;
        for i in 0..20 {
            match m.step(start + FRAME * i, back) {
                Step::Show(i) => {
                    assert_eq!(i.size().width, 8);
                    shown += 1;
                }
                Step::Wait => {}
                Step::Over => panic!("un GIF de tres cuadros no termina"),
            }
        }
        // 1,25 s a un cuadro cada 100 ms: no más rápido.
        assert!((11..=13).contains(&shown), "{shown}");
        // Con cuadros de 20 ms se saltan algunos en vez de ir lento.
        let mut m = Movie::new(gif(3, 20), start).unwrap();
        assert!(matches!(m.step(start, back), Step::Show(_)));
        assert!(matches!(m.step(start + FRAME, back), Step::Show(_)));
        assert!(m.due > start + FRAME);
        // Un atraso largo no se recupera a toda velocidad.
        let late = start + Duration::from_secs(60);
        m.step(late, back);
        assert!(m.due >= late);
    }

    #[test]
    fn still_or_broken_files_are_over() {
        let now = Instant::now();
        let back = slint::Color::default();
        let mut m = Movie::new(gif(1, 50), now).unwrap();
        assert!(matches!(m.step(now, back), Step::Show(_)));
        let later = now + Duration::from_secs(1);
        assert!(matches!(m.step(later, back), Step::Over));
        assert!(Movie::new(Arc::from(&b"GIF89a\x00"[..]), now).is_none());
        assert!(Movie::new(Arc::from(&b"nada"[..]), now).is_none());
    }

    #[test]
    fn transparent_pixels_take_the_card_color() {
        let px = RgbaImage::from_pixel(1, 1, image::Rgba([200, 100, 0, 0]));
        let image = flat(&px, slint::Color::from_rgb_u8(18, 19, 22));
        let out = image.to_rgb8().unwrap();
        assert_eq!(out.as_slice()[0], Rgb8Pixel::new(18, 19, 22));
    }

    #[test]
    fn budget_is_under_three_megabytes() {
        let px = (BOX.0 * BOX.1) as usize;
        assert!(fits(&[(400_000, px), (400_000, px)]));
        assert!(!fits(&[(MAX_FILE, px), (MAX_FILE, px)]));
        assert!(!fits(&[(100_000, 640 * 480)]));
    }

    fn play(key: &str, hovered: bool) -> Option<Play> {
        Some(Play {
            key: key.into(),
            left: Vec::new().into_iter(),
            tag: 0,
            movie: None,
            seen: Instant::now(),
            hovered,
        })
    }

    #[test]
    fn two_at_a_time_and_the_hovered_one_first() {
        let mut s = State::default();
        assert_eq!(s.choose("a", false), Some(0));
        s.slots[0] = play("a", true);
        assert_eq!(s.choose("b", false), Some(1));
        s.slots[1] = play("b", false);
        assert_eq!(s.choose("c", false), None);
        assert_eq!(s.choose("c", true), Some(1));
        s.crowded.push("d".into());
        assert_eq!(s.choose("d", false), None);
        assert_eq!(s.choose("d", true), Some(0));
        assert!(s.slots.iter().all(Option::is_none));
        s.slots[0] = play("a", false);
        s.fail(0);
        assert_eq!(s.choose("a", true), None);
        // Sin avisos de su tarjeta, se suelta.
        s.slots[0] = play("b", false);
        s.prune(Instant::now() + GONE + FRAME);
        assert!(s.slots[0].is_none());
    }

    #[test]
    fn only_a_window_over_all_of_ours_covers_it() {
        let ours = (100, 100, 900, 700);
        assert!(covers((0, 0, 1920, 1080), ours));
        assert!(covers((0, 0, 1920, 1080), (-8, -8, 1928, 1088)));
        assert!(!covers((300, 0, 1920, 1080), ours));
    }
}
