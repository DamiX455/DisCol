// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! DisCol: software rendering on Windows without a permanent frame buffer.
//!
//! The window keeps what was painted (DWM redirection surface), so a frame
//! is drawn line by line into a small band that is copied to the window each
//! time it fills: a full repaint at 2560×1440 needs 256 KB instead of 14 MB.
//! The band gives its memory back once it rests. With something live behind
//! the scene (`live.rs`), the band is shared with the strips that show it.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use i_slint_core::platform::PlatformError;
use i_slint_core::renderer::DrawOutcome;
use i_slint_core::timers::{Timer, TimerMode};
pub use i_slint_renderer_software::SoftwareRenderer;
use i_slint_renderer_software::{
    LineBufferProvider, PremultipliedRgbaColor, RepaintBufferType, TargetPixel,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{
    BI_BITFIELDS, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, GetDC, HDC, ReleaseDC,
    SetDIBitsToDevice,
};
use winit::event_loop::ActiveEventLoop;

use super::WinitCompatibleRenderer;
use crate::live;
use crate::winitwindowadapter::WinitWindowAdapter;

#[path = "strips.rs"]
mod strips;
use strips::{Section, Strips};

/// `(x, y, width, height)` in window pixels.
type Rect = (usize, usize, usize, usize);

#[link(name = "kernel32")]
unsafe extern "system" {
    fn VirtualAlloc(address: *mut c_void, size: usize, kind: u32, protect: u32) -> *mut c_void;
    fn VirtualFree(address: *mut c_void, size: usize, kind: u32) -> i32;
    fn GetProcessHeap() -> *mut c_void;
    fn HeapCompact(heap: *mut c_void, flags: u32) -> usize;
}
#[link(name = "dwmapi")]
unsafe extern "system" {
    fn DwmFlush() -> i32;
}
const MEM_COMMIT: u32 = 0x1000;
const MEM_RESERVE: u32 = 0x2000;
const MEM_DECOMMIT: u32 = 0x4000;
const MEM_RELEASE: u32 = 0x8000;
const PAGE_READWRITE: u32 = 0x04;

/// Commit granularity.
const CHUNK: usize = 64 * 1024;
/// Size of the band, in whole lines (at least `MIN_LINES`).
const BAND: usize = 256 * 1024;
const MIN_LINES: usize = 16;
/// Lines not repainted for this long give their memory back. Longer than
/// half a caret blink (500 ms), so a focused text field reuses its lines.
const REST: Duration = Duration::from_millis(600);
/// How often a window that paints gives back the shaped text it no longer
/// draws (about 4 KB per text). Without a single new frame for this long it
/// drops all of it, the glyphs too, and stops counting: a blinking caret or
/// the clock of a call keep painting for hours, so waiting only for rest
/// would never free anything.
const CACHE_REST: Duration = Duration::from_secs(15);

#[repr(transparent)]
#[derive(Copy, Clone)]
struct Pixel(u32);

impl From<Pixel> for PremultipliedRgbaColor {
    #[inline]
    fn from(pixel: Pixel) -> Self {
        let v = pixel.0;
        PremultipliedRgbaColor {
            red: (v >> 16) as u8,
            green: (v >> 8) as u8,
            blue: v as u8,
            alpha: (v >> 24) as u8,
        }
    }
}

impl From<PremultipliedRgbaColor> for Pixel {
    #[inline]
    fn from(pixel: PremultipliedRgbaColor) -> Self {
        Self(
            (pixel.alpha as u32) << 24
                | ((pixel.red as u32) << 16)
                | ((pixel.green as u32) << 8)
                | (pixel.blue as u32),
        )
    }
}

impl TargetPixel for Pixel {
    fn blend(&mut self, color: PremultipliedRgbaColor) {
        let mut x = PremultipliedRgbaColor::from(*self);
        x.blend(color);
        *self = x.into();
    }

    fn from_rgb(r: u8, g: u8, b: u8) -> Self {
        Self(0xff000000 | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32))
    }

    fn background() -> Self {
        Self(0)
    }
}

/// `width` × `height` pixels of address space, committed by lines.
struct LazyBuffer {
    base: *mut u8,
    width: usize,
    height: usize,
    /// Per chunk: when it was last used, `None` while it has no memory.
    chunks: Vec<Option<Instant>>,
    /// Time of the current frame.
    now: Instant,
    /// The band of the strips: its memory belongs to GDI, all or nothing.
    section: Option<Section>,
}

impl LazyBuffer {
    fn new(width: usize, height: usize) -> Option<Self> {
        let bytes = width.checked_mul(height)?.checked_mul(size_of::<Pixel>())?;
        if bytes == 0 {
            return None;
        }
        let chunks = bytes.div_ceil(CHUNK);
        // SAFETY: reserves fresh address space; null on failure.
        let base = unsafe {
            VirtualAlloc(std::ptr::null_mut(), chunks * CHUNK, MEM_RESERVE, PAGE_READWRITE)
        };
        (!base.is_null()).then(|| Self {
            base: base.cast(),
            width,
            height,
            chunks: vec![None; chunks],
            now: Instant::now(),
            section: None,
        })
    }

    /// The band of a window this wide.
    fn band(width: usize) -> Option<Self> {
        let lines = (BAND / (width.max(1) * size_of::<Pixel>())) & !(MIN_LINES - 1);
        Self::new(width, lines.max(MIN_LINES))
    }

    /// The band of a window whose scene goes to strips.
    fn strips(width: usize) -> Option<Self> {
        let section = Section::new(width)?;
        Some(Self {
            base: section.bits,
            width,
            height: strips::LINES,
            chunks: Vec::new(),
            now: Instant::now(),
            section: Some(section),
        })
    }

    /// Byte range of the lines `first..first + count`.
    fn bytes(&self, first: usize, count: usize) -> std::ops::Range<usize> {
        assert!(first.checked_add(count).is_some_and(|end| end <= self.height));
        let stride = self.width * size_of::<Pixel>();
        first * stride..(first + count) * stride
    }

    /// Gives memory (zeroed when new) to the lines `first..first + count`
    /// and returns the address of the first one.
    fn touch(&mut self, first: usize, count: usize) -> *mut u8 {
        let range = self.bytes(first, count);
        if self.section.is_some() {
            // SAFETY: `range` was checked against the size of the section.
            return unsafe { self.base.add(range.start) };
        }
        for chunk in range.start / CHUNK..range.end.div_ceil(CHUNK) {
            if self.chunks[chunk].is_none() {
                // SAFETY: the chunk lies inside the range reserved by `new`.
                let p = unsafe {
                    VirtualAlloc(
                        self.base.add(chunk * CHUNK).cast(),
                        CHUNK,
                        MEM_COMMIT,
                        PAGE_READWRITE,
                    )
                };
                assert!(!p.is_null(), "out of memory for the frame buffer");
            }
            self.chunks[chunk] = Some(self.now);
        }
        // SAFETY: `range` was checked against the reserved size.
        unsafe { self.base.add(range.start) }
    }

    /// Takes the memory of the chunks unused since `REST` before `now`.
    fn release_rested(&mut self, now: Instant) {
        for (i, used) in self.chunks.iter_mut().enumerate() {
            if used.is_some_and(|t| now.saturating_duration_since(t) >= REST) {
                // SAFETY: a chunk of our own reservation; `touch` commits it
                // again before anything reads or writes it.
                unsafe { VirtualFree(self.base.add(i * CHUNK).cast(), CHUNK, MEM_DECOMMIT) };
                *used = None;
            }
        }
    }

    /// The lines `first..first + count` as ARGB.
    fn lines(&mut self, first: usize, count: usize) -> &mut [u32] {
        let len = self.width * count;
        let p = self.touch(first, count);
        // SAFETY: like `line_slice`, and `Pixel` is a transparent `u32`.
        unsafe { std::slice::from_raw_parts_mut(p.cast(), len) }
    }

    fn line_slice(&mut self, line: usize) -> &mut [Pixel] {
        let p = self.touch(line, 1);
        // SAFETY: `touch` committed the whole line; the slice borrows
        // `self` mutably, so nothing decommits it meanwhile. Any bit
        // pattern is a valid `Pixel` and the base is page aligned.
        unsafe { std::slice::from_raw_parts_mut(p.cast(), self.width) }
    }

    #[cfg(test)]
    fn committed(&self) -> usize {
        self.chunks.iter().flatten().count() * CHUNK
    }
}

impl Drop for LazyBuffer {
    fn drop(&mut self) {
        if self.section.is_none() {
            // SAFETY: `base` came from VirtualAlloc(MEM_RESERVE); size 0 with
            // MEM_RELEASE frees the whole reservation.
            unsafe { VirtualFree(self.base.cast(), 0, MEM_RELEASE) };
        }
    }
}

/// Collects the lines of a frame in `buffer` and hands them to `present`
/// every time it is full, as `(buffer, window line of its first line, rects)`.
struct Band<'a, F: FnMut(&mut LazyBuffer, usize, &[Rect])> {
    buffer: &'a mut LazyBuffer,
    first: usize,
    rects: Vec<Rect>,
    /// Bands start at multiples of this.
    step: usize,
    present: F,
}

impl<F: FnMut(&mut LazyBuffer, usize, &[Rect])> Band<'_, F> {
    fn flush(&mut self) {
        if !self.rects.is_empty() {
            (self.present)(self.buffer, self.first, &self.rects);
            self.rects.clear();
        }
    }
}

impl<F: FnMut(&mut LazyBuffer, usize, &[Rect])> LineBufferProvider for &mut Band<'_, F> {
    type TargetPixel = Pixel;

    fn process_line(
        &mut self,
        line: usize,
        range: std::ops::Range<usize>,
        render: impl FnOnce(&mut [Pixel]),
    ) {
        if range.is_empty() || range.end > self.buffer.width {
            return;
        }
        // Lines come in increasing order.
        if self.rects.is_empty() || line >= self.first + self.buffer.height {
            self.flush();
            self.first = line - line % self.step;
        }
        render(&mut self.buffer.line_slice(line - self.first)[range.clone()]);
        let (x, w) = (range.start, range.len());
        match self.rects.iter_mut().find(|r| (r.0, r.2) == (x, w) && r.1 + r.3 == line) {
            Some(rect) => rect.3 += 1,
            None => self.rects.push((x, line, w, 1)),
        }
    }
}

/// Draws a frame, band by band. Strips take only their own lines, and the
/// scene without the background of the window.
fn render_bands(
    renderer: &SoftwareRenderer,
    buffer: &mut LazyBuffer,
    present: impl FnMut(&mut LazyBuffer, usize, &[Rect]),
) {
    let step = if buffer.section.is_some() { strips::LINES } else { 1 };
    renderer.set_transparent_background(step > 1);
    let mut band = Band { buffer, first: 0, rects: Vec::new(), step, present };
    renderer.render_by_line(&mut band);
    band.flush();
}

pub struct WinitSoftwareRenderer {
    renderer: Rc<SoftwareRenderer>,
    window: RefCell<Option<Arc<winit::window::Window>>>,
    buffer: Rc<RefCell<Option<LazyBuffer>>>,
    /// Window size of the last frame.
    size: Cell<(usize, usize)>,
    /// The window may not hold the last frame: repaint all of it.
    stale: Cell<bool>,
    /// Which backdrop the last frame had (0, none): another one repaints all.
    backdrop: Cell<usize>,
    /// Where the scene is while there is a backdrop.
    strips: RefCell<Option<Strips>>,
    rest: Timer,
    cache_rest: Rc<Timer>,
    /// Frames painted since the last look of `cache_rest`.
    painted: Rc<Cell<bool>>,
}

/// Every [`CACHE_REST`] while the window paints, and once more when it rests.
fn trim_later(
    timer: &Rc<Timer>,
    painted: &Rc<Cell<bool>>,
    renderer: std::rc::Weak<SoftwareRenderer>,
) {
    let (again, painted) = (Rc::downgrade(timer), painted.clone());
    timer.start(TimerMode::SingleShot, CACHE_REST, move || {
        let Some(r) = renderer.upgrade() else { return };
        let busy = painted.replace(false);
        r.trim_caches(!busy);
        // SAFETY: the process heap is always valid; this only gives its
        // free blocks back to Windows.
        unsafe { HeapCompact(GetProcessHeap(), 0) };
        if busy && let Some(timer) = again.upgrade() {
            trim_later(&timer, &painted, renderer.clone());
        }
    });
}

impl WinitSoftwareRenderer {
    pub fn new_suspended(
        shared_backend_data: &Rc<crate::SharedBackendData>,
    ) -> Result<Box<dyn WinitCompatibleRenderer>, PlatformError> {
        if shared_backend_data.requested_graphics_api.is_some() {
            return Err("The software renderer doesn't support a graphics API selection".into());
        }
        Ok(Box::new(Self {
            renderer: Rc::new(SoftwareRenderer::new()),
            window: RefCell::new(None),
            buffer: Default::default(),
            size: Cell::default(),
            stale: Cell::new(true),
            backdrop: Cell::new(0),
            strips: Default::default(),
            rest: Timer::default(),
            cache_rest: Default::default(),
            painted: Default::default(),
        }))
    }
}

/// `BITMAPINFO` with the three BI_BITFIELDS masks.
#[repr(C)]
struct BitmapInfo {
    header: BITMAPINFOHEADER,
    masks: [u32; 3],
}

impl super::WinitCompatibleRenderer for WinitSoftwareRenderer {
    fn render(&self, window: &i_slint_core::api::Window) -> Result<DrawOutcome, PlatformError> {
        let size = window.size();
        let winit_window = self.window.borrow().clone();
        let Some(winit_window) = winit_window else {
            // Nothing to render
            return Ok(DrawOutcome::Success);
        };
        let (width, height) = (size.width as usize, size.height as usize);
        if width == 0 || height == 0 {
            return Ok(DrawOutcome::Success);
        }

        if self.size.replace((width, height)) != (width, height) {
            self.stale.set(true);
        }
        let hwnd = window_handle(&winit_window)?;
        let mut strips = self.strips.borrow_mut();
        // Without strips the scene goes to the window, opaque.
        let backdrop = live::backdrop(&winit_window).filter(|_| {
            let fits = strips.get_or_insert_with(|| Strips::new(hwnd)).fit(width, height);
            if !fits {
                live::refuse(&winit_window);
            }
            fits
        });
        let turn = backdrop.as_ref().map_or(0, |(_, turn)| *turn);
        if self.backdrop.replace(turn) != turn {
            self.stale.set(true);
        }

        let mut slot = self.buffer.borrow_mut();
        if slot.as_ref().is_none_or(|b| b.width != width || b.section.is_some() != backdrop.is_some()) {
            *slot = None;
            *slot = if backdrop.is_some() { LazyBuffer::strips(width) } else { LazyBuffer::band(width) };
        }
        let Some(buffer) = slot.as_mut() else {
            return Err("Error reserving the software frame buffer".into());
        };
        buffer.now = Instant::now();

        let whole = self.stale.replace(false);
        self.renderer.set_repaint_buffer_type(if whole {
            RepaintBufferType::NewBuffer
        } else {
            RepaintBufferType::ReusedBuffer
        });
        let target = WindowDc::new(hwnd, strips.is_some())?;
        let mut copied = true;
        let mut bands = 0;
        let lines = buffer.height;
        render_bands(&self.renderer, buffer, |buffer, first, rects| {
            // The first band of a big repaint waits for DWM to take the
            // previous frame, so that all of them land in the next one.
            // Small repaints (text, carets, buttons) never wait.
            let full = rects.iter().any(|r| r.1 + r.3 == first + lines);
            if bands == 0 && full {
                // SAFETY: no arguments; it only waits for a composition.
                unsafe { DwmFlush() };
            }
            bands += 1;
            copied &= match (&buffer.section, &*strips) {
                (Some(section), Some(strips)) => rects
                    .iter()
                    .all(|rect| strips.present(section, first, (width, height), *rect)),
                _ => target.present(buffer, first, rects),
            };
        });
        if !copied {
            self.stale.set(true);
            return Err("Error presenting: Windows did not take the frame".into());
        }
        match (&backdrop, &*strips) {
            (Some((backdrop, _)), Some(strips)) => {
                backdrop.resize(width, height);
                if whole {
                    strips.fill_base(&**backdrop, (width, height));
                }
            }
            // The window has the scene again.
            _ => *strips = None,
        }

        buffer.release_rested(buffer.now);
        let weak = Rc::downgrade(&self.buffer);
        self.rest.start(TimerMode::SingleShot, REST, move || {
            if let Some(slot) = weak.upgrade()
                && let Some(buffer) = slot.borrow_mut().as_mut()
            {
                // The timer may fire a little early: rest everything, no
                // frame was drawn since it was armed.
                buffer.release_rested(Instant::now() + REST);
            }
            if let Some(slot) = weak.upgrade() {
                _ = slot.borrow_mut().take_if(|b| b.section.is_some());
            }
        });
        self.painted.set(true);
        if !self.cache_rest.running() {
            trim_later(&self.cache_rest, &self.painted, Rc::downgrade(&self.renderer));
        }
        Ok(DrawOutcome::Success)
    }

    fn as_core_renderer(&self) -> &dyn i_slint_core::renderer::Renderer {
        &*self.renderer
    }

    fn occluded(&self, _: bool) {
        // Minimized or shown again: paint everything once.
        self.stale.set(true);
    }

    fn resume(
        &self,
        active_event_loop: &ActiveEventLoop,
        window_attributes: winit::window::WindowAttributes,
        _window_adapter: std::rc::Weak<WinitWindowAdapter>,
    ) -> Result<Arc<winit::window::Window>, PlatformError> {
        let winit_window =
            active_event_loop.create_window(window_attributes).map_err(|winit_os_error| {
                PlatformError::from(format!(
                    "Error creating native window for software rendering: {winit_os_error}"
                ))
            })?;
        let winit_window = Arc::new(winit_window);
        *self.window.borrow_mut() = Some(winit_window.clone());
        self.stale.set(true);
        Ok(winit_window)
    }

    fn suspend(&self) -> Result<(), PlatformError> {
        self.rest.stop();
        self.cache_rest.stop();
        self.renderer.window_gone();
        drop(self.strips.borrow_mut().take());
        drop(self.window.borrow_mut().take());
        drop(self.buffer.borrow_mut().take());
        Ok(())
    }
}

/// The window to paint on.
struct WindowDc(HWND, HDC);

fn window_handle(window: &winit::window::Window) -> Result<HWND, PlatformError> {
    use raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
    match window.window_handle().map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(h)) => Ok(HWND(h.hwnd.get() as *mut _)),
        _ => Err("Error presenting: no Win32 window handle".into()),
    }
}

impl WindowDc {
    /// `covered`: there are strips over the window, and it is painted too.
    fn new(hwnd: HWND, covered: bool) -> Result<Self, PlatformError> {
        // SAFETY: a live window of this thread; released in `drop`.
        let dc = if covered { strips::under(hwnd) } else { unsafe { GetDC(Some(hwnd)) } };
        if dc.is_invalid() {
            return Err("Error presenting: GetDC failed".into());
        }
        Ok(Self(hwnd, dc))
    }

    /// Copies `rects` to the window; `buffer` starts at its line `first`.
    fn present(&self, buffer: &mut LazyBuffer, first: usize, rects: &[Rect]) -> bool {
        let mut copied = true;
        for &(x, y, w, h) in rects {
            let width = buffer.width;
            copied &= self.copy(buffer.lines(y - first, h), width, (x, y, w, h));
        }
        copied
    }

    /// Copies a rectangle to the window. `pixels` are its whole lines, of
    /// `stride` pixels.
    fn copy(&self, pixels: &[u32], stride: usize, (x, y, w, h): Rect) -> bool {
        assert!(pixels.len() >= stride * h && x + w <= stride);
        // Only the lines of this rectangle, top-down: the first one is `y`.
        let info = BitmapInfo {
            header: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: stride as i32,
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_BITFIELDS.0,
                ..Default::default()
            },
            masks: [0x00ff0000, 0x0000ff00, 0x000000ff],
        };
        // SAFETY: `pixels` has at least `h` lines of `stride` pixels, as
        // `info` describes; `info` has the layout of a BITMAPINFO with its
        // three masks.
        let lines = unsafe {
            SetDIBitsToDevice(
                self.1,
                x as i32,
                y as i32,
                w as u32,
                h as u32,
                x as i32,
                0,
                0,
                h as u32,
                pixels.as_ptr().cast(),
                (&raw const info).cast::<BITMAPINFO>(),
                DIB_RGB_COLORS,
            )
        };
        lines != 0
    }
}

impl Drop for WindowDc {
    fn drop(&mut self) {
        // SAFETY: pairs with GetDC in `new`.
        unsafe { ReleaseDC(Some(self.0), self.1) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_touched_lines_have_memory() {
        let mut b = LazyBuffer::new(1920, 1080).unwrap();
        assert_eq!(b.committed(), 0);
        // One line of text: two chunks at most.
        for y in 500..516 {
            b.line_slice(y).fill(Pixel(7));
        }
        assert!(b.committed() <= 3 * CHUNK, "{}", b.committed());
        assert!(b.line_slice(515).iter().all(|p| p.0 == 7));
        // The whole window, last line included.
        for y in 0..1080 {
            b.line_slice(y).fill(Pixel(9));
        }
        assert_eq!(b.committed(), (1920usize * 1080 * 4).next_multiple_of(CHUNK));
        let t = b.now;
        b.release_rested(t + REST / 2);
        assert_ne!(b.committed(), 0);
        b.release_rested(t + REST);
        assert_eq!(b.committed(), 0);
        // Usable again, zeroed.
        assert!(b.line_slice(1079).iter().all(|p| p.0 == 0));
    }

    #[test]
    fn a_frame_goes_out_in_bands() {
        let mut buffer = LazyBuffer::new(100, 8).unwrap();
        let mut window = vec![0u32; 100 * 40];
        let mut calls = 0;
        let mut band = Band {
            buffer: &mut buffer,
            first: 0,
            rects: Vec::new(),
            step: 1,
            present: |b: &mut LazyBuffer, first, rects: &[Rect]| {
                calls += 1;
                for &(x, y, w, h) in rects {
                    for line in y..y + h {
                        let pixels = &b.line_slice(line - first)[x..x + w];
                        for (i, p) in pixels.iter().enumerate() {
                            window[line * 100 + x + i] = p.0;
                        }
                    }
                }
            },
        };
        // Two rectangles side by side, and one alone further down.
        let inside = |x: usize, y: usize| {
            (3..23).contains(&y) && ((5..20).contains(&x) || (50..60).contains(&x))
                || y == 39 && x < 100
        };
        for y in 0..40 {
            for range in [5..20, 50..60, 0..100] {
                if inside(range.start, y) && (range.len() == 100) == (y == 39) {
                    let mut provider = &mut band;
                    provider.process_line(y, range.clone(), |pixels| {
                        for (i, p) in pixels.iter_mut().enumerate() {
                            *p = Pixel((y * 100 + range.start + i) as u32 + 1);
                        }
                    });
                }
            }
        }
        band.flush();
        for (i, p) in window.iter().enumerate() {
            let want = if inside(i % 100, i / 100) { i as u32 + 1 } else { 0 };
            assert_eq!(*p, want, "{} {}", i % 100, i / 100);
        }
        assert_eq!(calls, 4); // 20 lines in three bands, then line 39
    }

    #[test]
    fn a_window_without_pixels_has_no_buffer() {
        assert!(LazyBuffer::new(0, 10).is_none());
        assert!(LazyBuffer::new(usize::MAX, 2).is_none());
    }
}
