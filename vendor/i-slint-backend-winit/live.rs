//! DisCol: a live backdrop behind the whole scene of a window.
//!
//! With one, the scene goes to layers of its own that keep its alpha
//! (`renderer/strips.rs`), and whatever the backdrop composes over the window
//! shows through them: a video moves there without drawing the scene again.
//! See DISCOL.md.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use winit::window::Window;
pub use winit::window::WindowId;

/// What is behind the scene of a window.
pub trait Backdrop {
    /// After each frame, with the size of the window it was drawn for.
    fn resize(&self, width: usize, height: usize);
    /// The color of the window itself, below the backdrop, as 0xRRGGBB.
    fn base(&self) -> u32;
    /// Windows refused the layers of the scene: the window goes on without its
    /// backdrop. Called while drawing.
    fn refused(&self) {}
}

struct Entry {
    window: WindowId,
    backdrop: Rc<dyn Backdrop>,
    turn: usize,
}

thread_local! {
    static ENTRIES: RefCell<Vec<Entry>> = const { RefCell::new(Vec::new()) };
    static TURN: Cell<usize> = const { Cell::new(0) };
}

/// Sets or removes the backdrop of `window`. Its next frame is a whole one;
/// the caller asks for it.
pub fn set_backdrop(window: &Window, backdrop: Option<Rc<dyn Backdrop>>) {
    let id = window.id();
    ENTRIES.with_borrow_mut(|entries| {
        entries.retain(|e| e.window != id);
        if let Some(backdrop) = backdrop {
            let turn = TURN.get() + 1;
            TURN.set(turn);
            entries.push(Entry { window: id, backdrop, turn });
        }
    });
}

/// The backdrop and which one it is, counting from 1.
pub(crate) fn backdrop(window: &Window) -> Option<(Rc<dyn Backdrop>, usize)> {
    let id = window.id();
    ENTRIES.with_borrow(|entries| {
        entries.iter().find(|e| e.window == id).map(|e| (e.backdrop.clone(), e.turn))
    })
}

/// Gives up on the backdrop of `window`: trying again on every frame would
/// only cost time.
pub(crate) fn refuse(window: &Window) {
    if let Some((backdrop, _)) = backdrop(window) {
        set_backdrop(window, None);
        backdrop.refused();
    }
}

/// Forgets every backdrop, also those of windows that no longer exist.
pub fn clear_backdrops() {
    ENTRIES.with_borrow_mut(Vec::clear);
}
