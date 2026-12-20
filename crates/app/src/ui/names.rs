//! Estilos de nombre (el propio y los de quien se elija) y letra de toda la
//! app. Todo vive en `%LOCALAPPDATA%\DiscordLigero\letras.ini` (líneas
//! `clave=valor`): nada de esto sale hacia Discord.
//!
//! Las imágenes las pinta `dl-names` en la CPU. Las quietas van a una caché
//! con tope; las de un nombre en movimiento no se guardan, solo sus
//! distancias, y se sueltan al parar. En la bandeja no queda nada.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use dl_names::{AppFont, Picture, Prepared, Style};
use slint::{ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};

use super::{Controller, card, current, lock, members, panes};
use crate::{NameArt, NamePicture, Theme};

/// Personas con estilo que se guardan.
const MAX_PEOPLE: usize = 500;
/// Tope de las imágenes quietas. A tamaño de chat cada una ocupa 10–20 KB.
const CACHE_BYTES: usize = 256 * 1024;
/// Nombres moviéndose a la vez: el de la ficha y el de debajo del ratón.
const MAX_MOVING: usize = 2;
/// Segundos entre pasos; el mismo intervalo que el temporizador de la vista.
const STEP: f32 = 0.066;
const SYSTEM_FONT: &str = "Segoe UI";
const SAMPLE: &str = "El pingüino Íñigo añadió 25 canciones. ¿Te gusta?";

// ------------------------------------------------------------- lo guardado

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Book {
    /// Posición en `AppFont::ALL` más uno; 0 es la de Windows.
    font: usize,
    /// Ordenado por id.
    people: Vec<(u64, Style)>,
}

impl Book {
    /// Lo desconocido o roto se salta.
    fn parse(text: &str) -> Book {
        let mut book = Book::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let (key, value) = (key.trim(), value.trim());
            if key == "letra" {
                let at = AppFont::ALL.iter().position(|f| f.key == value);
                book.font = at.map_or(0, |i| i + 1);
            } else if let (Ok(id), Some(style)) = (key.parse(), Style::from_key(value)) {
                book.set(id, Some(style));
            }
        }
        book
    }

    fn to_text(&self) -> String {
        let font = self.font.checked_sub(1).and_then(|i| AppFont::ALL.get(i));
        let mut out = format!("letra={}\n", font.map_or("sistema", |f| f.key));
        for (id, style) in &self.people {
            out += &format!("{id}={}\n", style.label().to_lowercase());
        }
        out
    }

    fn get(&self, id: u64) -> Option<Style> {
        let at = self.people.binary_search_by_key(&id, |p| p.0).ok()?;
        Some(self.people[at].1)
    }

    /// `false` si ya no caben más personas.
    fn set(&mut self, id: u64, style: Option<Style>) -> bool {
        match (self.people.binary_search_by_key(&id, |p| p.0), style) {
            (Ok(at), Some(style)) => self.people[at].1 = style,
            (Ok(at), None) => {
                self.people.remove(at);
            }
            (Err(_), Some(_)) if self.people.len() >= MAX_PEOPLE => return false,
            (Err(at), Some(style)) => self.people.insert(at, (id, style)),
            (Err(_), None) => {}
        }
        true
    }
}

fn path() -> Option<PathBuf> {
    // Las pruebas y la app falsa nunca tocan los ajustes reales.
    if crate::prefs::is_volatile() {
        return None;
    }
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(base).join("DiscordLigero").join("letras.ini"))
}

fn load() -> Book {
    // Para las capturas de la app falsa: `letra=inter;42=eclipse`.
    #[cfg(feature = "mock")]
    if let Ok(text) = std::env::var("DL_MOCK_LETRAS") {
        return Book::parse(&text.replace(';', "\n"));
    }
    path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|s| Book::parse(&s))
        .unwrap_or_default()
}

fn save(book: &Book) {
    let Some(path) = path() else {
        return;
    };
    let saved = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|_| std::fs::write(&path, book.to_text()));
    if let Err(e) = saved {
        eprintln!("letras: no se pudieron guardar: {e}");
    }
}

// ---------------------------------------------------------------- imágenes

#[derive(Debug, Clone, PartialEq, Eq)]
struct Key {
    style: Style,
    text: Box<str>,
    /// Alto de las mayúsculas y ancho máximo, en décimas de píxel físico.
    cap: u32,
    max: u32,
}

/// Una imagen ya pintada y su margen, en píxeles físicos.
#[derive(Clone)]
struct Drawn {
    image: Image,
    margin: (f32, f32),
    size: (usize, usize),
}

impl Drawn {
    fn bytes(&self) -> usize {
        self.size.0 * self.size.1 * 4
    }
}

#[derive(Default)]
struct Art {
    /// Quietas; la última usada, al final.
    still: Vec<(Key, Drawn)>,
    bytes: usize,
    moving: Vec<(Key, Prepared)>,
}

impl Art {
    /// La imagen del paso `frame` (0, quieta).
    fn draw(&mut self, key: Key, frame: i32) -> Option<Drawn> {
        if frame <= 0 {
            self.moving.retain(|m| m.0 != key);
            if let Some(at) = self.still.iter().position(|s| s.0 == key) {
                let hit = self.still.remove(at);
                let drawn = hit.1.clone();
                self.still.push(hit);
                return Some(drawn);
            }
            let drawn = paint(&prepare(&key)?, 0.0);
            self.keep(key, drawn.clone());
            return Some(drawn);
        }
        let at = match self.moving.iter().position(|m| m.0 == key) {
            Some(at) => at,
            None => {
                let ready = prepare(&key)?;
                if self.moving.len() >= MAX_MOVING {
                    self.moving.remove(0);
                }
                self.moving.push((key, ready));
                self.moving.len() - 1
            }
        };
        Some(paint(&self.moving[at].1, frame as f32 * STEP))
    }

    fn keep(&mut self, key: Key, drawn: Drawn) {
        let bytes = drawn.bytes();
        // Una sola no vacía la caché entera: la ficha grande se repinta.
        if bytes > CACHE_BYTES / 2 {
            return;
        }
        while self.bytes + bytes > CACHE_BYTES && !self.still.is_empty() {
            self.bytes -= self.still.remove(0).1.bytes();
        }
        self.bytes += bytes;
        self.still.push((key, drawn));
    }
}

fn prepare(key: &Key) -> Option<Prepared> {
    let px = |tenths: u32| tenths as f32 / 10.0;
    dl_names::prepare(key.style, &key.text, px(key.cap), px(key.max))
}

fn paint(p: &Prepared, time: f32) -> Drawn {
    Drawn {
        image: image(&p.paint(time)),
        margin: p.margin(),
        size: p.size(),
    }
}

fn image(p: &Picture) -> Image {
    let pixels = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        &p.pixels,
        p.width as u32,
        p.height as u32,
    );
    Image::from_rgba8_premultiplied(pixels)
}

// ------------------------------------------------------------------ estado

thread_local! {
    static BOOK: RefCell<Option<Book>> = const { RefCell::new(None) };
    static ART: RefCell<Art> = RefCell::default();
}

fn book<T>(f: impl FnOnce(&mut Book) -> T) -> T {
    BOOK.with_borrow_mut(|b| f(b.get_or_insert_with(load)))
}

/// Número del estilo de `user` para la interfaz; 0, sin estilo.
pub(super) fn look(user: u64) -> i32 {
    book(|b| b.get(user)).map_or(0, |s| s as i32)
}

/// Un nombre pintado para la vista; si el estilo no puede con él, entero en
/// la letra normal.
fn picture(name: &str, look: i32, size: f32, limit: f32, frame: i32, scale: f32) -> NamePicture {
    let plain = || NamePicture {
        before: name.into(),
        ..Default::default()
    };
    let Some(style) = Style::from_id(look) else {
        return plain();
    };
    let Some((before, core, after)) = dl_names::split(style, name) else {
        return plain();
    };
    // Las mayúsculas, algo más altas que las del texto: con los adornos se
    // leen igual de bien.
    let key = Key {
        style,
        text: core.into(),
        cap: (size * 0.82 * scale * 10.0).round() as u32,
        max: (limit * scale * 10.0).max(0.0) as u32,
    };
    let Some(drawn) = ART.with_borrow_mut(|a| a.draw(key, frame)) else {
        return plain();
    };
    let px = |v: f32| v / scale;
    let (width, height) = (drawn.size.0 as f32, drawn.size.1 as f32);
    NamePicture {
        before: before.into(),
        after: after.into(),
        width: px(width - drawn.margin.0 * 2.0),
        cap: px(height - drawn.margin.1 * 2.0),
        margin_x: px(drawn.margin.0),
        margin_y: px(drawn.margin.1),
        image_width: px(width),
        image_height: px(height),
        image: drawn.image,
    }
}

// --------------------------------------------------------- letra de la app

/// Familia de la letra elegida, ya registrada en el motor de texto. Solo se
/// registra esa: sus datos son páginas del exe, sin copia.
fn family(font: usize) -> &'static str {
    use slint::fontique_012::{fontique, shared_collection};
    let Some(f) = font.checked_sub(1).and_then(|i| AppFont::ALL.get(i)) else {
        return SYSTEM_FONT;
    };
    let mut fonts = shared_collection();
    if fonts.family_id(f.family).is_none() {
        fonts.register_fonts(fontique::Blob::new(Arc::new(f.data)), None);
    }
    f.family
}

/// La letra elegida, para una ventana que se abre.
pub(super) fn apply_font(theme: &Theme<'_>) {
    theme.set_font_family(family(book(|b| b.font)).into());
}

// ----------------------------------------------------------------- enlaces

pub(super) fn fill_fonts(w: &crate::AppWindow) {
    let labels = AppFont::ALL.iter().map(|f| f.label);
    let fonts: Vec<slint::SharedString> = std::iter::once(t!("Segoe UI (la de Windows)"))
        .chain(labels)
        .map(Into::into)
        .collect();
    w.global::<NameArt>()
        .set_fonts(ModelRc::new(VecModel::from(fonts)));
}

pub(super) fn connect(c: &Rc<Controller>) {
    apply_font(&c.window.global::<Theme>());
    let g = c.window.global::<NameArt>();
    fill_fonts(&c.window);
    g.set_font(book(|b| b.font) as i32);
    let weak = Rc::downgrade(c);
    let scale = move || weak.upgrade().map_or(1.0, |c| c.scale());
    let at = scale.clone();
    g.on_picture(move |name, look, size, limit, frame| {
        picture(&name, look, size, limit, frame, at())
    });
    g.on_sample(move |i, size, color| {
        let font = usize::try_from(i).ok().and_then(|i| i.checked_sub(1));
        let rgb = [color.red(), color.green(), color.blue()];
        font.and_then(|i| AppFont::ALL.get(i))
            .and_then(|f| dl_names::sample(f.data, t!(SAMPLE), size * scale(), rgb))
            .map(|p| image(&p))
            .unwrap_or_default()
    });
    let weak = Rc::downgrade(c);
    g.on_look_of(move |id, _| weak.upgrade().map_or(0, |c| look(person(&c, &id))));
    g.on_choose(|id, look| {
        if let Some(c) = current() {
            choose(&c, person(&c, &id), Style::from_id(look));
        }
    });
    g.on_pick_font(|i| {
        if let Some(c) = current() {
            pick_font(&c, usize::try_from(i).unwrap_or(0));
        }
    });
}

/// Un id de la vista; vacío soy yo.
fn person(c: &Controller, id: &str) -> u64 {
    id.parse().unwrap_or_else(|_| lock(&c.store).me().id)
}

fn choose(c: &Controller, user: u64, style: Option<Style>) {
    if user == 0 || !book(|b| b.set(user, style)) {
        return;
    }
    book(|b| save(b));
    let g = c.window.global::<NameArt>();
    g.set_version(g.get_version().wrapping_add(1));
    let look = look(user);
    // Los mensajes a la vista, sin rehacer la lista.
    let restyle = || {
        let rows: Vec<usize> = {
            let st = c.state.borrow();
            let mine = st.data.iter().enumerate();
            mine.filter(|(_, r)| r.author_id == user)
                .map(|(i, _)| i)
                .collect()
        };
        let messages = Rc::clone(&c.messages.borrow());
        for i in rows {
            if let Some(mut row) = messages.row_data(i) {
                row.name_style = look;
                messages.set_row_data(i, row);
            }
        }
    };
    restyle();
    panes::in_idle(c, restyle);
    members::refresh(c);
    card::restyle(c, user, look);
}

fn pick_font(c: &Controller, font: usize) {
    let font = if font > AppFont::ALL.len() { 0 } else { font };
    book(|b| {
        b.font = font;
        save(b);
    });
    c.window.global::<NameArt>().set_font(font as i32);
    apply_font(&c.window.global::<Theme>());
    super::refresh_call_colors();
}

/// Al ir a la bandeja: ni imágenes ni animaciones.
pub(super) fn hidden(c: &Controller) {
    c.window.global::<NameArt>().set_awake(false);
    ART.with_borrow_mut(|a| *a = Art::default());
}

pub(super) fn shown(c: &Controller) {
    c.window.global::<NameArt>().set_awake(true);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(text: &str, cap: u32) -> Key {
        Key {
            style: Style::Void,
            text: text.into(),
            cap,
            max: 10_000,
        }
    }

    #[test]
    fn book_round_trips_and_skips_rubbish() {
        let mut b = Book::parse("basura\nletra=lexend\n42=eclipse\r\n7 = PHANTOM\n9=nada\nx=void");
        assert_eq!(AppFont::ALL[b.font - 1].key, "lexend");
        assert_eq!(b.people, [(7, Style::Phantom), (42, Style::Eclipse)]);
        assert_eq!(Book::parse(&b.to_text()), b);
        assert!(b.set(42, None));
        assert_eq!(b.get(42), None);
        assert_eq!(Book::parse("letra=otra").font, 0);
        assert_eq!(Book::parse("").to_text(), "letra=sistema\n");
    }

    #[test]
    fn book_has_a_limit() {
        let mut b = Book::default();
        for id in 0..MAX_PEOPLE as u64 {
            assert!(b.set(id, Some(Style::Blade)));
        }
        assert!(!b.set(9_999, Some(Style::Blade)));
        assert!(b.set(3, Some(Style::Storm)), "cambiar uno sí se puede");
    }

    #[test]
    fn still_cache_never_passes_its_limit() {
        let mut a = Art::default();
        for i in 0..80 {
            assert!(a.draw(key(&format!("Nombre {i}"), 160), 0).is_some());
            let real: usize = a.still.iter().map(|s| s.1.bytes()).sum();
            assert_eq!(real, a.bytes);
            assert!(a.bytes <= CACHE_BYTES);
        }
        assert!(a.still.len() < 80, "ya soltó las más antiguas");
        // Una enorme se pinta, pero no se guarda.
        let before = a.still.len();
        assert!(a.draw(key("Un nombre grande", 900), 0).is_some());
        assert_eq!(a.still.len(), before);
    }

    #[test]
    fn moving_names_are_few_and_go_when_they_stop() {
        let mut a = Art::default();
        for name in ["uno", "dos", "tres"] {
            assert!(a.draw(key(name, 120), 5).is_some());
        }
        assert_eq!(a.moving.len(), MAX_MOVING);
        assert!(a.still.is_empty(), "los pasos no se guardan");
        a.draw(key("tres", 120), 0);
        a.draw(key("dos", 120), 0);
        assert!(a.moving.is_empty());
    }

    #[test]
    fn names_fall_back_to_plain_text() {
        let p = picture("日本語", 1, 14.0, 320.0, 0, 1.0);
        assert_eq!((p.before.as_str(), p.width), ("日本語", 0.0));
        let p = picture("Íñigo 🔥", 2, 14.0, 320.0, 0, 1.0);
        assert_eq!((p.before.as_str(), p.after.as_str()), ("", " 🔥"));
        assert!(p.width > 0.0 && p.width < 320.0);
        assert_eq!(picture("Ana", 0, 14.0, 320.0, 0, 1.0).before, "Ana");
        assert_eq!(picture("Ana", 99, 14.0, 320.0, 0, 1.0).width, 0.0);
    }

    /// El temporizador solo corre con la ficha abierta (o el ratón encima) y
    /// con el movimiento permitido; en reposo no se pide ni una imagen.
    #[test]
    fn names_rest_until_they_are_shown_moving() {
        use crate::{AppPrefs, AppWindow, MessageItem, Person};
        use i_slint_backend_testing::mock_elapsed_time;
        use std::cell::Cell;

        i_slint_backend_testing::init_no_event_loop();
        let w = AppWindow::new().unwrap();
        w.window().set_size(slint::LogicalSize::new(1100.0, 700.0));
        // (peticiones, último paso pedido)
        let asked = Rc::new(Cell::new((0, 0)));
        let seen = Rc::clone(&asked);
        w.global::<NameArt>().on_picture(move |_, _, _, _, frame| {
            seen.set((seen.get().0 + 1, frame));
            NamePicture {
                width: 50.0,
                ..Default::default()
            }
        });
        w.set_messages(ModelRc::new(VecModel::from(vec![MessageItem {
            id: "1".into(),
            author: "Ana".into(),
            name_style: 1,
            group_start: true,
            ..Default::default()
        }])));
        w.show().unwrap();
        let run = || {
            for _ in 0..40 {
                mock_elapsed_time(std::time::Duration::from_millis(20));
                let _ = w.window().take_snapshot();
            }
            asked.get()
        };
        run();
        let still = run();
        assert!(still.0 > 0, "el nombre del mensaje se pintó");
        assert_eq!(run(), still, "quieto: ni una petición más");

        let card = w.global::<Person>();
        card.set_name("Ana".into());
        card.set_name_style(1);
        card.set_open(true);
        assert!(run().1 > 3, "la ficha abierta se mueve");
        card.set_open(false);
        run();
        let rest = run();
        assert_eq!(run(), rest, "cerrada, se para");

        w.global::<AppPrefs>().set_reduce_motion(true);
        card.set_open(true);
        run();
        let calm = run();
        assert_eq!(run(), calm, "con movimiento reducido no se anima");
        card.set_open(false);

        // En la bandeja, ni con la ficha abierta.
        w.global::<AppPrefs>().set_reduce_motion(false);
        w.global::<NameArt>().set_awake(false);
        card.set_open(true);
        let hidden = run();
        assert_eq!(run(), hidden);
    }

    #[test]
    fn app_fonts_register_once_and_carry_their_family() {
        use slint::fontique_012::shared_collection;
        for (i, f) in AppFont::ALL.iter().enumerate() {
            assert_eq!(family(i + 1), f.family);
            assert_eq!(family(i + 1), f.family, "otra vez no duplica");
            let found = shared_collection().family_by_name(f.family);
            assert_eq!(found.map(|f| f.fonts().len()), Some(1));
        }
        assert_eq!(family(0), SYSTEM_FONT);
        assert_eq!(family(99), SYSTEM_FONT);
    }
}
