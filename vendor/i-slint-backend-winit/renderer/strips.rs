//! DisCol: the scene of a window with its alpha, over whatever Windows
//! composes on that window (`live.rs`).
//!
//! `UpdateLayeredWindow` wants a bitmap as big as its window: 14 MB for one
//! of 2560×1440. So the scene goes to a pile of child windows of `LINES`
//! lines each, all fed from one bitmap of that height, which is also the band
//! where the scene is drawn. Mouse and keyboard go through them.

use std::ffi::c_void;

use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

use crate::live::Backdrop;

/// Lines of each strip.
pub const LINES: usize = 48;

/// Memory shared with GDI: 32 bits per pixel, top-down.
pub struct Section {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    pub bits: *mut u8,
}

impl Section {
    pub fn new(width: usize) -> Option<Section> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: i32::try_from(width).ok().filter(|w| *w > 0)?,
                biHeight: -(LINES as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        // SAFETY: `info` describes the section; everything is released in
        // `drop`, the bitmap once it is out of the DC.
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            match CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(bitmap) if !bits.is_null() => {
                    let old = SelectObject(dc, bitmap.into());
                    Some(Section { dc, bitmap, old, bits: bits.cast() })
                }
                _ => {
                    let _ = DeleteDC(dc);
                    None
                }
            }
        }
    }
}

impl Drop for Section {
    fn drop(&mut self) {
        // SAFETY: the objects of `new`, each released once.
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

/// The strips of a window, from top to bottom.
pub struct Strips {
    parent: HWND,
    children: Vec<HWND>,
}

unsafe extern "system" fn through(h: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match message {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_ERASEBKGND => LRESULT(1),
        // SAFETY: the arguments Windows gave us.
        _ => unsafe { DefWindowProcW(h, message, w, l) },
    }
}

impl Strips {
    pub fn new(parent: HWND) -> Strips {
        Strips { parent, children: Vec::new() }
    }

    /// As many strips as `height` needs. `false`: Windows refuses (without a
    /// manifest for Windows 8 or later there are no layered child windows).
    pub fn fit(&mut self, width: usize, height: usize) -> bool {
        let count = height.div_ceil(LINES);
        for extra in self.children.drain(count.min(self.children.len())..) {
            // SAFETY: a window of ours, on its own thread.
            unsafe { _ = DestroyWindow(extra) };
        }
        while self.children.len() < count {
            let class = w!("DisColStrip");
            // SAFETY: registering the class again only fails; the children go
            // away with their parent, or before in `drop`.
            let child = unsafe {
                let module = HINSTANCE(GetWindowLongPtrW(self.parent, GWLP_HINSTANCE) as _);
                RegisterClassW(&WNDCLASSW {
                    lpfnWndProc: Some(through),
                    hInstance: module,
                    lpszClassName: class,
                    ..Default::default()
                });
                CreateWindowExW(
                    WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_NOPARENTNOTIFY,
                    class,
                    None,
                    WS_CHILD | WS_VISIBLE | WS_DISABLED,
                    0,
                    (self.children.len() * LINES) as i32,
                    width as i32,
                    LINES as i32,
                    Some(self.parent),
                    None,
                    Some(module),
                    None,
                )
            };
            match child {
                Ok(child) => self.children.push(child),
                Err(_) => return false,
            }
        }
        true
    }

    /// Shows `rect` (x, y, width, height) of `section`, which holds the lines
    /// of the strip that starts at `first` in a window of `size`.
    pub fn present(
        &self,
        section: &Section,
        first: usize,
        size: (usize, usize),
        (x, y, w, h): super::Rect,
    ) -> bool {
        let Some(&child) = self.children.get(first / LINES) else { return false };
        let lines = LINES.min(size.1.saturating_sub(first));
        let size = SIZE { cx: size.0 as i32, cy: lines as i32 };
        let from = POINT::default();
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let dirty = RECT {
            left: x as i32,
            top: (y - first) as i32,
            right: (x + w) as i32,
            bottom: (y - first + h) as i32,
        };
        let update = UPDATELAYEREDWINDOWINFO {
            cbSize: size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
            psize: &size,
            hdcSrc: section.dc,
            pptSrc: &from,
            pblend: &blend,
            dwFlags: ULW_ALPHA,
            prcDirty: &dirty,
            ..Default::default()
        };
        // SAFETY: everything `update` points to outlives the call.
        unsafe {
            _ = GdiFlush();
            UpdateLayeredWindowIndirect(child, &update).as_bool()
        }
    }

    /// Fills the window itself, which no longer shows the scene.
    pub fn fill_base(&self, backdrop: &dyn Backdrop, size: (usize, usize)) {
        let [_, r, g, b] = backdrop.base().to_be_bytes();
        let all = RECT { left: 0, top: 0, right: size.0 as i32, bottom: size.1 as i32 };
        let dc = under(self.parent);
        // SAFETY: the DC goes back in this function and the brush is ours.
        unsafe {
            let brush = CreateSolidBrush(COLORREF(u32::from_le_bytes([r, g, b, 0])));
            FillRect(dc, &all, brush);
            let _ = DeleteObject(brush.into());
            ReleaseDC(Some(self.parent), dc);
        }
    }
}

/// A DC of `window` that also paints where its children are.
pub fn under(window: HWND) -> HDC {
    // SAFETY: a live window of this thread; the caller releases the DC.
    unsafe { GetDCEx(Some(window), None, DCX_CACHE) }
}

impl Drop for Strips {
    fn drop(&mut self) {
        for child in self.children.drain(..) {
            // SAFETY: a window of ours; it fails if it went with its parent.
            unsafe { _ = DestroyWindow(child) };
        }
    }
}
