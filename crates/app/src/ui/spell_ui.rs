//! El corrector en el editor: qué palabras se subrayan y dónde, y el menú
//! del clic derecho. Las busca `crate::spell` en su hilo, un momento después
//! de la última tecla.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use i_slint_core::item_tree::{ItemRc, ItemWeak};
use i_slint_core::items::{TextCursorAffinity, TextInput};
use i_slint_core::lengths::LogicalPoint;
use i_slint_core::renderer::RendererSealed;
use i_slint_core::window::WindowInner;
use slint::{ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel};

use super::{Controller, current};
use crate::spell::{self, Prefs};
use crate::{Spell, SpellMark};

/// Desde la última tecla hasta comprobar.
const WAIT: Duration = Duration::from_millis(350);

#[derive(Default)]
struct State {
    text: String,
    cursor: usize,
    /// Palabras mal escritas (bytes de `text`).
    marks: Vec<Range<usize>>,
    /// El editor, en cuanto se escribe en él.
    item: Option<ItemWeak>,
    /// Descarta el resultado de un texto que ya cambió.
    turn: u64,
    /// La palabra del menú abierto.
    menu: Option<Range<usize>>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
    static TIMER: Timer = Timer::default();
}

pub(super) fn connect(ctrl: &Rc<Controller>) {
    STATE.take();
    let g = ctrl.window.global::<Spell>();
    g.set_on(spell::get().on);
    let weak = Rc::downgrade(ctrl);
    let with = move |f: &dyn Fn(&Controller)| {
        if let Some(c) = weak.upgrade() {
            f(&c);
        }
    };
    let on = with.clone();
    g.on_changed(move |text, cursor| on(&|c| changed(c, &text, cursor)));
    let on = with.clone();
    g.on_moved(move |cursor| on(&|c| moved(c, cursor)));
    let on = with.clone();
    g.on_layout(move || on(&layout));
    let on = with.clone();
    g.on_menu(move |x, y| on(&|c| menu(c, x, y)));
    let on = with.clone();
    g.on_close(move || on(&close));
    let weak = Rc::downgrade(ctrl);
    g.on_choose(move |i| weak.upgrade().map_or(0, |c| choose(&c, i)));
    let on = with.clone();
    g.on_set_on(move |v| {
        on(&|c| {
            spell::set(Prefs {
                on: v,
                ..spell::get()
            });
            c.window.global::<Spell>().set_on(v);
            recheck(c);
        });
    });
    let on = with.clone();
    g.on_set_lang(move |i| on(&|c| set_lang(c, i)));
    g.on_look(move || with(&look));
}

// ---------------------------------------------------------------- subrayado

/// Las marcas de `old` que siguen valiendo en `new`: las de antes de lo
/// cambiado, tal cual; las de después, desplazadas.
fn carry(old: &str, new: &str, marks: &[Range<usize>]) -> Vec<Range<usize>> {
    let same = |a: &mut dyn Iterator<Item = (char, char)>| -> usize {
        a.take_while(|(a, b)| a == b)
            .map(|(a, _)| a.len_utf8())
            .sum()
    };
    let head = same(&mut old.chars().zip(new.chars()));
    let tail = same(&mut old[head..].chars().rev().zip(new[head..].chars().rev()));
    marks
        .iter()
        .filter_map(|r| {
            if r.end < head || (r.end == head && old.len() == head + tail) {
                Some(r.clone())
            } else if r.start > old.len() - tail {
                let move_by = |n: usize| new.len() - (old.len() - n);
                Some(move_by(r.start)..move_by(r.end))
            } else {
                None
            }
        })
        .collect()
}

fn changed(c: &Controller, text: &str, cursor: i32) {
    if !c.window.global::<Spell>().get_on() {
        return;
    }
    let empty = text.is_empty();
    STATE.with_borrow_mut(|s| {
        s.marks = carry(&s.text, text, &s.marks);
        s.text = text.to_owned();
        s.cursor = usize::try_from(cursor).unwrap_or(0);
        s.turn += 1;
    });
    close(c);
    layout(c);
    if empty {
        TIMER.with(Timer::stop);
        return;
    }
    let generation = c.generation;
    TIMER.with(|t| {
        t.start(TimerMode::SingleShot, WAIT, move || {
            if let Some(c) = current().filter(|c| c.generation == generation) {
                check(&c);
            }
        });
    });
}

fn check(c: &Controller) {
    let (text, turn) = STATE.with_borrow(|s| (s.text.clone(), s.turn));
    if text.trim().is_empty() {
        return;
    }
    let forms = c.state.borrow().mentions.forms();
    let generation = c.generation;
    spell::check(text, forms, move |marks| {
        let _ = slint::invoke_from_event_loop(move || {
            let Some(c) = current().filter(|c| c.generation == generation) else {
                return;
            };
            let fresh = STATE.with_borrow_mut(|s| {
                if s.turn == turn {
                    s.marks = marks;
                }
                s.turn == turn
            });
            if fresh {
                layout(&c);
            }
        });
    });
}

/// Cambió el idioma o el interruptor.
fn recheck(c: &Controller) {
    STATE.with_borrow_mut(|s| {
        s.turn += 1;
        s.marks.clear();
    });
    layout(c);
    if c.window.global::<Spell>().get_on() {
        let text = c.draft();
        changed(c, &text, 0);
    } else {
        STATE.with_borrow_mut(|s| s.text = String::new());
    }
}

/// La palabra que se está escribiendo no se marca hasta salir de ella.
fn hidden(s: &State) -> Option<&Range<usize>> {
    s.marks.iter().find(|r| r.end == s.cursor)
}

fn moved(c: &Controller, cursor: i32) {
    let again = STATE.with_borrow_mut(|s| {
        if s.marks.is_empty() {
            return false;
        }
        let before = hidden(s).cloned();
        s.cursor = usize::try_from(cursor).unwrap_or(0);
        before != hidden(s).cloned()
    });
    if again {
        layout(c);
    }
}

/// El `TextInput` del editor: el que tenía el foco con este mismo texto.
fn editor(c: &Controller) -> Option<ItemRc> {
    let text = STATE.with_borrow(|s| s.text.clone());
    let is_it = |i: &ItemRc| {
        i.downcast::<TextInput>()
            .is_some_and(|t| t.as_pin_ref().text() == text.as_str())
    };
    let known = STATE.with_borrow(|s| s.item.as_ref().and_then(ItemWeak::upgrade));
    if let Some(i) = known.filter(is_it) {
        return Some(i);
    }
    let window = WindowInner::from_pub(c.window.window());
    let focused = window.focus_item.borrow().upgrade().filter(is_it)?;
    STATE.with_borrow_mut(|s| s.item = Some(focused.downgrade()));
    Some(focused)
}

fn layout(c: &Controller) {
    let g = c.window.global::<Spell>();
    let shown: Vec<Range<usize>> = STATE.with_borrow(|s| {
        let skip = hidden(s);
        s.marks
            .iter()
            .filter(|r| Some(*r) != skip)
            .cloned()
            .collect()
    });
    if shown.is_empty() {
        if slint::Model::row_count(&g.get_marks()) > 0 {
            g.set_marks(ModelRc::default());
        }
        return;
    }
    let Some(item) = editor(c) else { return };
    let Some(input) = item.downcast::<TextInput>() else {
        return;
    };
    let adapter = WindowInner::from_pub(c.window.window()).window_adapter();
    let at = |offset: usize, side: TextCursorAffinity| {
        RendererSealed::text_input_cursor_rect_for_byte_offset(
            adapter.renderer(),
            input.as_pin_ref(),
            &item,
            offset,
            side,
        )
    };
    let width = input.as_pin_ref().width().get();
    let mut marks = Vec::with_capacity(shown.len());
    for r in shown {
        let a = at(r.start, TextCursorAffinity::NextCharacter);
        let b = at(r.end, TextCursorAffinity::PreviousCharacter);
        let mut push = |x: f32, y: f32, to: f32| {
            if to > x {
                marks.push(SpellMark {
                    x,
                    y,
                    width: to - x,
                });
            }
        };
        if (a.origin.y - b.origin.y).abs() < 1. {
            push(a.origin.x, a.max_y(), b.origin.x);
        } else {
            // Una palabra más ancha que el editor, partida en dos líneas.
            push(a.origin.x, a.max_y(), width);
            push(0., b.max_y(), b.origin.x);
        }
    }
    g.set_marks(ModelRc::new(VecModel::from(marks)));
}

// --------------------------------------------------------------------- menú

fn menu(c: &Controller, x: f32, y: f32) {
    let Some(item) = editor(c) else { return };
    let Some(input) = item.downcast::<TextInput>() else {
        return;
    };
    let adapter = WindowInner::from_pub(c.window.window()).window_adapter();
    let (offset, _) =
        input
            .as_pin_ref()
            .byte_offset_for_position(LogicalPoint::new(x, y), &adapter, &item);
    open(c, offset);
}

fn open(c: &Controller, offset: usize) {
    let found = STATE.with_borrow_mut(|s| {
        let r = s
            .marks
            .iter()
            .find(|r| r.start <= offset && offset <= r.end);
        s.menu = r.cloned();
        s.menu.clone().map(|r| s.text[r].to_owned())
    });
    let g = c.window.global::<Spell>();
    g.set_options(ModelRc::default());
    let Some(word) = found else {
        g.set_word("".into());
        return;
    };
    g.set_looking(true);
    g.set_word(word.as_str().into());
    let generation = c.generation;
    let turn = STATE.with_borrow(|s| s.turn);
    let same = word.clone();
    spell::suggest(word, move |list| {
        let _ = slint::invoke_from_event_loop(move || {
            let Some(c) = current().filter(|c| c.generation == generation) else {
                return;
            };
            let g = c.window.global::<Spell>();
            if STATE.with_borrow(|s| s.turn) == turn && g.get_word() == same.as_str() {
                let list: Vec<SharedString> = list.into_iter().map(Into::into).collect();
                g.set_options(ModelRc::new(VecModel::from(list)));
                g.set_looking(false);
            }
        });
    });
}

fn close(c: &Controller) {
    STATE.with_borrow_mut(|s| s.menu = None);
    let g = c.window.global::<Spell>();
    if !g.get_word().is_empty() {
        g.set_word("".into());
        g.set_options(ModelRc::default());
    }
}

/// Una sugerencia (0…), −1 añadir al diccionario, −2 ignorar. Devuelve
/// dónde queda el cursor.
fn choose(c: &Controller, i: i32) -> i32 {
    let (text, range, cursor) =
        STATE.with_borrow(|s| (s.text.clone(), s.menu.clone(), s.cursor as i32));
    let Some(r) = range else { return cursor };
    let word = text[r.clone()].to_owned();
    let g = c.window.global::<Spell>();
    let option = usize::try_from(i)
        .ok()
        .and_then(|i| slint::Model::row_data(&g.get_options(), i));
    close(c);
    match (i, option) {
        (_, Some(new)) => {
            let end = r.start + new.len();
            let text = format!("{}{new}{}", &text[..r.start], &text[r.end..]);
            c.set_draft(text.as_str());
            i32::try_from(end).unwrap_or(cursor)
        }
        (-1 | -2, _) => {
            if i == -1 {
                spell::add(word.clone());
            } else {
                spell::ignore(&word);
            }
            STATE.with_borrow_mut(|s| {
                let State { text, marks, .. } = s;
                marks.retain(|r| text[r.clone()] != word);
            });
            layout(c);
            cursor
        }
        _ => cursor,
    }
}

// ------------------------------------------------------------------ ajustes

/// «Español (es-MX)».
fn label(tag: &str) -> String {
    let name = match tag.get(..2) {
        Some("es") => t!("Español"),
        Some("en") => t!("Inglés"),
        _ => t!("Portugués"),
    };
    format!("{name} ({tag})")
}

fn fill_langs(c: &Controller, tags: Vec<String>) {
    let p = spell::get();
    let i = match p.lang.as_str() {
        "" => 0,
        spell::ALL => 1,
        tag => tags
            .iter()
            .position(|t| t == tag)
            .map_or(0, |i| i as i32 + 2),
    };
    let mut names: Vec<SharedString> = vec![
        t!("El idioma de Windows").into(),
        t!("Todos: español, inglés y portugués").into(),
    ];
    names.extend(tags.iter().map(|t| SharedString::from(label(t))));
    let g = c.window.global::<Spell>();
    g.set_none(tags.is_empty());
    g.set_langs(ModelRc::new(VecModel::from(names)));
    g.set_tags(ModelRc::new(VecModel::from(
        tags.into_iter().map(Into::into).collect::<Vec<_>>(),
    )));
    g.set_lang(i);
}

pub(super) fn look(c: &Controller) {
    let generation = c.generation;
    spell::languages(move |tags| {
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(c) = current().filter(|c| c.generation == generation) {
                fill_langs(&c, tags);
            }
        });
    });
}

fn set_lang(c: &Controller, i: i32) {
    let g = c.window.global::<Spell>();
    let lang = match i {
        0 => String::new(),
        1 => spell::ALL.to_owned(),
        _ => usize::try_from(i - 2)
            .ok()
            .and_then(|i| slint::Model::row_data(&g.get_tags(), i))
            .unwrap_or_default()
            .into(),
    };
    spell::set(Prefs {
        lang,
        ..spell::get()
    });
    g.set_lang(i);
    recheck(c);
}

/// Para la app falsa: escribe `text` y abre el menú en la marca `i`.
#[cfg(feature = "mock")]
#[allow(dead_code)]
pub fn spell_script(text: Option<&str>, i: usize) {
    let Some(c) = current() else { return };
    if text == Some("apagado") {
        c.window.global::<Spell>().invoke_set_on(false);
        return;
    }
    if let Some(text) = text {
        c.set_draft(text);
        c.window
            .invoke_focus_composer_at(i32::try_from(text.len()).unwrap_or(0));
        return;
    }
    let at = STATE.with_borrow(|s| s.marks.get(i).map(|r| r.start));
    if let Some(at) = at {
        open(&c, at);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_follow_the_text_around_an_edit() {
        let old = "ola que tla bien";
        let marks = [0..3, 8..11];
        let words = |new: &str| -> Vec<String> {
            carry(old, new, &marks)
                .into_iter()
                .map(|r| new[r].to_owned())
                .collect()
        };
        assert_eq!(words("ola que tal bien"), ["ola"]);
        assert_eq!(words("ola y que tla bien"), ["ola", "tla"]);
        assert_eq!(words("ñola que tla bien"), ["tla"]);
        assert_eq!(words("ola que tla"), ["ola"]);
        assert_eq!(words(old), ["ola", "tla"]);
        assert!(words("").is_empty());
    }

    #[test]
    fn languages_have_a_name() {
        assert_eq!(label("es-MX"), "Español (es-MX)");
        assert_eq!(label("pt-BR"), "Portugués (pt-BR)");
    }
}
