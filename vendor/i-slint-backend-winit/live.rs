//! DisCol: a live backdrop behind the whole scene of a window.
//!
//! Slint draws the scene over nothing and hands it over in whole tiles; the
//! backdrop puts itself below, and can later repaint its own moving tiles
//! without drawing the scene again. See DISCOL.md.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use winit::window::Window;
pub use winit::window::WindowId;

/// Repaints come in multiples of this, except at the window's far edges.
pub const TILE: (u16, u16) = (64, 16);

/// `(x, y, width, height)` in window pixels.
pub type Rect = (usize, usize, usize, usize);

/// What is behind the scene of a window.
pub trait Backdrop {
    /// Before each frame. A new size repaints the whole window.
    fn resize(&self, width: usize, height: usize);
    /// `pixels` holds the scene in `rect`, premultiplied ARGB in rows of
    /// `stride`, over transparent, and starts at the corner of `rect`, not at
    /// the window's column 0. Leaves there what the window must show.
    fn compose(&self, pixels: &mut [u32], stride: usize, rect: Rect);
    /// The next step of the animation: calls `present` with pixels, their
    /// stride in a buffer whose column 0 is the window's, and where they go.
    fn step(&self, present: &mut dyn FnMut(&[u32], usize, Rect));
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

/// Paints one step of the backdrop of `window`, if it has one.
pub fn step(window: &Window) {
    if let Some((backdrop, _)) = backdrop(window) {
        crate::renderer::sw::present_step(window, &*backdrop);
    }
}

/// Forgets every backdrop, also those of windows that no longer exist.
pub fn clear_backdrops() {
    ENTRIES.with_borrow_mut(Vec::clear);
}

/// Draws the next frame of `renderer` like a window with `backdrop` does, for
/// the tests of the app: `out` is called like the one of [`Backdrop::step`].
#[doc(hidden)]
pub fn render_offscreen(
    renderer: &crate::renderer::sw::SoftwareRenderer,
    width: usize,
    backdrop: &dyn Backdrop,
    out: &mut dyn FnMut(&[u32], usize, Rect),
) {
    crate::renderer::sw::render_offscreen(renderer, width, backdrop, out);
}
