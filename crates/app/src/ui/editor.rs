//! Opciones del editor de mensajes: pegar imágenes o archivos con Ctrl+V,
//! arrastrar archivos sobre la ventana, ↑ para editar el último mensaje
//! propio, el límite de caracteres de la cuenta (2000 o 4000 con Nitro) y
//! la búsqueda en el canal con Ctrl+F (solo en los mensajes cargados, sin
//! red).
//!
//! Memoria en reposo: unas decenas de bytes. Las coincidencias de Ctrl+F
//! (ids de las filas ya cargadas, acotadas por ellas) se sueltan al cerrar
//! la barra o al cambiar de conversación; las rutas soltadas, al pasarlas
//! a los chips.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use slint::SharedString;

use super::{Controller, current, lock};
use crate::files;

/// Límite por mensaje sin Nitro.
pub const DEFAULT_LIMIT: usize = 2000;

#[derive(Default)]
struct Editor {
    /// Un pegado se está leyendo: otro Ctrl+V no lanza otro hilo.
    pasting: bool,
    /// Archivos soltados en este arrastre, a la espera de pasarlos juntos.
    dropped: Vec<PathBuf>,
    /// Ids de las filas que coinciden con la búsqueda (de antigua a nueva)
    /// y la actual.
    hits: Vec<String>,
    at: usize,
}

thread_local! {
    static EDITOR: RefCell<Editor> = RefCell::default();
    static LIMIT: Cell<usize> = const { Cell::new(DEFAULT_LIMIT) };
}

/// Caracteres que acepta Discord en un mensaje de esta cuenta.
pub(super) fn limit() -> usize {
    LIMIT.with(Cell::get)
}

pub(super) fn connect(ctrl: &Rc<Controller>) {
    EDITOR.with(|e| *e.borrow_mut() = Editor::default());
    LIMIT.with(|l| l.set(DEFAULT_LIMIT));
    let w = &ctrl.window;
    let weak = Rc::downgrade(ctrl);
    w.on_paste_files(move || weak.upgrade().is_some_and(|c| paste(&c)));
    let weak = Rc::downgrade(ctrl);
    w.on_last_own_message(move || {
        weak.upgrade()
            .and_then(|c| {
                let st = c.state.borrow();
                last_own(
                    st.data
                        .iter()
                        .map(|r| (r.id.as_str(), r.mine && !r.pending && !r.failed)),
                )
                .map(SharedString::from)
            })
            .unwrap_or_default()
    });
    let weak = Rc::downgrade(ctrl);
    w.on_find_search(move |q| {
        if let Some(c) = weak.upgrade() {
            search(&c, &q);
        }
    });
    let weak = Rc::downgrade(ctrl);
    w.on_find_step(move |d| {
        if let Some(c) = weak.upgrade() {
            step(&c, d);
        }
    });
    let weak = Rc::downgrade(ctrl);
    w.on_close_find(move || {
        if let Some(c) = weak.upgrade() {
            close_find(&c);
        }
    });
}

/// READY: el límite de caracteres de la cuenta.
pub(super) fn ready(c: &Controller) {
    let max = lock(&c.store).message_limit();
    LIMIT.with(|l| l.set(max));
    c.window
        .set_max_message_chars(i32::try_from(max).unwrap_or(i32::MAX));
}

/// Otra conversación: la búsqueda no sigue.
pub(super) fn switched(c: &Controller) {
    if c.window.get_find_open() {
        close_find(c);
    }
}

// ------------------------------------------------------------ pegar

/// Ctrl+V en el editor. `false`: no hay nada que adjuntar y el editor pega
/// el texto. Lo demás ocurre en un hilo: abrir el portapapeles, codificar
/// la imagen a PNG y su miniatura; el resultado vuelve como si se hubiera
/// elegido en el selector.
fn paste(c: &Controller) -> bool {
    // Hilo archivado o bloqueado: no hay dónde adjuntar.
    if !c.window.get_composer_locked().is_empty() || crate::clipboard::peek().is_none() {
        return false;
    }
    if EDITOR.with(|e| std::mem::replace(&mut e.borrow_mut().pasting, true)) {
        return true;
    }
    let generation = c.generation;
    let origin = c.state.borrow().open;
    let spawned = std::thread::Builder::new()
        .name("pegar".into())
        .spawn(move || {
            let got = crate::clipboard::take();
            // La imagen y el codificador ya se soltaron: el montón devuelve
            // a Windows esos megas en vez de guardarlos.
            crate::system::trim_working_set();
            let _ = slint::invoke_from_event_loop(move || {
                EDITOR.with(|e| e.borrow_mut().pasting = false);
                match current().filter(|c| c.generation == generation) {
                    Some(c) => c.files_chosen_for(origin, got),
                    None => forget_all(got),
                }
            });
        });
    if spawned.is_err() {
        EDITOR.with(|e| e.borrow_mut().pasting = false);
        c.show_error(t!(crate::clipboard::UNREADABLE));
    }
    true
}

fn forget_all(got: Result<Vec<files::Picked>, &'static str>) {
    for f in got.unwrap_or_default() {
        crate::clipboard::forget(&f.path);
    }
}

// ------------------------------------------------------------ arrastrar

/// Archivos sobre la ventana: el velo «Suelta para adjuntar».
pub(super) fn hovering(c: &Controller, on: bool) {
    if c.window.get_drop_hover() != on {
        c.window.set_drop_hover(on);
    }
}

/// Un archivo soltado. Llegan de uno en uno en el mismo arrastre: se
/// juntan y se pasan a los chips en la siguiente vuelta del bucle.
pub(super) fn dropped(c: &Controller, path: PathBuf) {
    hovering(c, false);
    let first = EDITOR.with(|e| {
        let mut e = e.borrow_mut();
        e.dropped.push(path);
        e.dropped.len() == 1
    });
    if !first {
        return;
    }
    let generation = c.generation;
    slint::Timer::single_shot(Duration::ZERO, move || {
        let paths = EDITOR.with(|e| std::mem::take(&mut e.borrow_mut().dropped));
        let Some(c) = current().filter(|c| c.generation == generation) else {
            return;
        };
        attach_paths(&c, paths);
    });
}

/// Tamaños y miniaturas en un hilo aparte; luego, a los chips.
fn attach_paths(c: &Controller, paths: Vec<PathBuf>) {
    let generation = c.generation;
    let origin = c.state.borrow().open;
    let spawned = std::thread::Builder::new()
        .name("soltar".into())
        .spawn(move || {
            let described = files::describe(paths).map(files::with_thumbs);
            // Las imágenes decodificadas para las miniaturas ya se soltaron.
            crate::system::trim_working_set();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(c) = current().filter(|c| c.generation == generation) {
                    c.files_chosen_for(origin, described);
                }
            });
        });
    if spawned.is_err() {
        c.show_error(t!(files::UNREADABLE));
    }
}

// ------------------------------------------------------------ ↑ editar

/// El último mensaje propio que se puede editar: `(id, editable)` de cada
/// fila, de la más antigua a la más reciente.
pub fn last_own<'a>(rows: impl DoubleEndedIterator<Item = (&'a str, bool)>) -> Option<&'a str> {
    rows.rev()
        .find(|(id, editable)| *editable && !id.is_empty())
        .map(|(id, _)| id)
}

// ------------------------------------------------------------ Ctrl+F

/// Filas cuyo texto contiene `query` (sin mayúsculas ni tildes). `rows`:
/// `(id, texto)` de la más antigua a la más reciente.
pub fn find_hits<'a>(rows: impl Iterator<Item = (&'a str, String)>, query: &str) -> Vec<String> {
    let q = crate::compose::fold(query.trim());
    if q.is_empty() {
        return Vec::new();
    }
    rows.filter(|(_, text)| crate::compose::fold(text).contains(&q))
        .map(|(id, _)| id.to_owned())
        .collect()
}

/// Siguiente posición: `+1` hacia la más antigua, `-1` hacia la más
/// reciente; da la vuelta en los extremos.
pub fn next_hit(at: usize, len: usize, d: i32) -> usize {
    if len == 0 {
        return 0;
    }
    let at = at.min(len - 1);
    if d >= 0 {
        (at + len - 1) % len
    } else {
        (at + 1) % len
    }
}

fn replace_hits(e: &mut Editor, hits: Vec<String>, keep: bool) {
    // Conserva la coincidencia al desplazarse la ventana del Store.
    // Si salió, selecciona su vecina, sin saltar al último mensaje.
    e.at = match e.hits.get(e.at).filter(|_| keep) {
        Some(id) => hits
            .iter()
            .position(|h| h == id)
            .unwrap_or_else(|| e.at.min(hits.len().saturating_sub(1))),
        None => hits.len().saturating_sub(1),
    };
    e.hits = hits;
}

#[test]
fn regression_find_window() {
    let mut e = Editor::default();
    let rows = |ids: &[&str]| ids.iter().map(|s| s.to_string()).collect();
    replace_hits(&mut e, rows(&["1", "2"]), false);
    replace_hits(&mut e, rows(&["2", "3"]), true);
    assert_eq!(e.hits[e.at], "2");
    replace_hits(&mut e, rows(&["3", "4"]), true);
    assert_eq!(e.hits[e.at], "3");
    replace_hits(&mut e, vec![], true);
    assert!(e.hits.get(e.at).is_none());
}

pub(super) fn rows_changed(c: &Controller) {
    let query = c.window.get_find_query();
    if !query.is_empty() {
        search(c, &query);
    }
}

fn search(c: &Controller, query: &str) {
    let hits = {
        let st = c.state.borrow();
        find_hits(
            st.data.iter().filter(|r| !r.pending).map(|r| {
                // Sin el enlace o el id que llevan detrás algunos trozos.
                let seen = |t: &str| t.split(super::messages::LINK_SEP).next().map(str::to_owned);
                let text: String = r.spans.iter().filter_map(|(_, t)| seen(t)).collect();
                (r.id.as_str(), text)
            }),
            query,
        )
    };
    let keep = c.window.get_find_query().as_str() == query.trim();
    EDITOR.with_borrow_mut(|e| replace_hits(e, hits, keep));
    c.window.set_find_query(query.trim().into());
    show_hit(c, !query.trim().is_empty());
}

fn step(c: &Controller, d: i32) {
    EDITOR.with(|e| {
        let mut e = e.borrow_mut();
        e.at = next_hit(e.at, e.hits.len(), d);
    });
    show_hit(c, true);
}

/// «2 de 7» y la fila actual; `asked`: hay texto buscado.
fn show_hit(c: &Controller, asked: bool) {
    let (status, id) = EDITOR.with(|e| {
        let e = e.borrow();
        match e.hits.get(e.at) {
            // Contadas desde la más reciente: la primera es la de abajo.
            Some(id) => (
                tf!("{} de {}", e.hits.len() - e.at, e.hits.len()),
                id.clone(),
            ),
            None if asked => (t!("Sin resultados").to_owned(), String::new()),
            None => (String::new(), String::new()),
        }
    });
    c.window.set_find_status(status.into());
    c.window.set_find_current_id(id.into());
}

fn close_find(c: &Controller) {
    EDITOR.with(|e| {
        let mut e = e.borrow_mut();
        e.hits = Vec::new();
        e.at = 0;
    });
    c.window.set_find_open(false);
    c.window.set_find_status(SharedString::new());
    c.window.set_find_current_id(SharedString::new());
    c.window.set_find_query(SharedString::new());
}

// ------------------------------------------------------------ app_mock

/// Acciones del editor para las capturas sin clics.
#[cfg(feature = "mock")]
#[allow(dead_code)]
#[derive(Debug, Clone, Copy)]
pub enum EditorScript {
    /// Ctrl+V en el editor (el mismo camino que la tecla).
    Paste,
    /// Ctrl+F con este texto escrito.
    Find(&'static str),
    /// Intro (+1) o Mayús+Intro (-1) en la barra de búsqueda.
    FindStep(i32),
    /// ↑ con el editor vacío.
    EditLast,
    /// Arrastra estos archivos sobre la ventana y los suelta.
    Drop,
}

#[cfg(feature = "mock")]
#[allow(dead_code)]
pub fn editor_script(action: EditorScript, drop_paths: fn() -> Vec<PathBuf>) {
    let Some(c) = current() else {
        return;
    };
    match action {
        EditorScript::Paste => {
            if !paste(&c) {
                c.show_error(t!("El portapapeles no tiene una imagen ni archivos."));
            }
        }
        EditorScript::Find(text) => {
            c.window.set_find_open(true);
            search(&c, text);
        }
        EditorScript::FindStep(d) => step(&c, d),
        EditorScript::EditLast => {
            c.set_draft(SharedString::new());
            c.window.invoke_edit_last();
        }
        EditorScript::Drop => {
            hovering(&c, true);
            let generation = c.generation;
            slint::Timer::single_shot(Duration::from_millis(1500), move || {
                if let Some(c) = current().filter(|c| c.generation == generation) {
                    for p in drop_paths() {
                        dropped(&c, p);
                    }
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn up_edits_the_newest_own_message() {
        let rows = [("1", true), ("2", false), ("3", true), ("p4", false)];
        assert_eq!(last_own(rows.iter().copied()), Some("3"));
        assert_eq!(last_own([("1", false)].into_iter()), None);
        assert_eq!(last_own([("", true)].into_iter()), None);
    }

    #[test]
    fn find_ignores_case_and_accents() {
        let rows = || {
            [
                ("1", "Hola a TODOS".to_owned()),
                ("2", "nada".to_owned()),
                ("3", "¿Qué tal la canción?".to_owned()),
                ("4", "todos a la cancion".to_owned()),
            ]
            .into_iter()
        };
        assert_eq!(find_hits(rows(), "todos"), ["1", "4"]);
        assert_eq!(find_hits(rows(), " CANCIÓN "), ["3", "4"]);
        assert!(find_hits(rows(), "   ").is_empty());
        assert!(find_hits(rows(), "xyz").is_empty());
    }

    #[test]
    fn steps_wrap_around() {
        // Empieza en la más reciente (2 de 0..=2); +1 sube.
        assert_eq!(next_hit(2, 3, 1), 1);
        assert_eq!(next_hit(0, 3, 1), 2);
        assert_eq!(next_hit(2, 3, -1), 0);
        assert_eq!(next_hit(1, 3, -1), 2);
        assert_eq!(next_hit(9, 3, 1), 1);
        assert_eq!(next_hit(0, 0, 1), 0);
    }
}
