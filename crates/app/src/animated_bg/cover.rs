//! ¿Se ve la ventana? Windows no avisa cuando otra la tapa: se mira de vez en
//! cuando, y solo mientras el fondo se mueve.

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

fn shown(w: HWND) -> bool {
    let mut cloaked = 0u32;
    // SAFETY: consultas sobre un asa cualquiera; si ya no existe, fallan.
    unsafe {
        _ = DwmGetWindowAttribute(w, DWMWA_CLOAKED, (&raw mut cloaked).cast(), 4);
        IsWindowVisible(w).as_bool() && !IsIconic(w).as_bool() && cloaked == 0
    }
}

fn frame(w: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    let size = size_of::<RECT>() as u32;
    // SAFETY: como en `shown`; `r` mide lo que se dice.
    unsafe {
        DwmGetWindowAttribute(w, DWMWA_EXTENDED_FRAME_BOUNDS, (&raw mut r).cast(), size)
            .or_else(|_| GetWindowRect(w, &mut r))
            .ok()?;
    }
    (r.right > r.left && r.bottom > r.top).then_some(r)
}

/// Lo que tapa `mine` sin dejar ver nada.
fn covered(mine: RECT, above: impl Iterator<Item = RECT>) -> bool {
    // SAFETY: regiones propias, borradas al salir.
    unsafe {
        let left = CreateRectRgnIndirect(&mine);
        let mut gone = false;
        for r in above {
            let other = CreateRectRgnIndirect(&r);
            gone = CombineRgn(Some(left), Some(left), Some(other), RGN_DIFF) == NULLREGION;
            _ = DeleteObject(other.into());
            if gone {
                break;
            }
        }
        _ = DeleteObject(left.into());
        gone
    }
}

/// Las ventanas opacas que hay por encima.
fn above(window: HWND) -> impl Iterator<Item = RECT> {
    let mut at = window;
    let mut left = 400;
    std::iter::from_fn(move || {
        while left > 0 {
            left -= 1;
            // SAFETY: como en `shown`.
            let (next, style) = unsafe {
                let next = GetWindow(at, GW_HWNDPREV).ok()?;
                (next, GetWindowLongPtrW(next, GWL_EXSTYLE) as u32)
            };
            at = next;
            let clear = WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0 | WS_EX_NOREDIRECTIONBITMAP.0;
            if style & clear == 0
                && shown(at)
                && let Some(r) = frame(at)
            {
                return Some(r);
            }
        }
        None
    })
}

/// Otra aplicación ocupa una pantalla entera (un juego, una película).
fn full_screen_elsewhere(window: HWND) -> bool {
    // SAFETY: como en `shown`; el nombre de la clase cabe o se corta.
    unsafe {
        let front = GetForegroundWindow();
        if front.is_invalid() || GetAncestor(front, GA_ROOTOWNER) == window {
            return false;
        }
        let mut name = [0; 16];
        let n = GetClassNameW(front, &mut name).max(0) as usize;
        let desktop = ["Progman", "WorkerW"]
            .iter()
            .any(|d| d.encode_utf16().eq(name[..n].iter().copied()));
        let mut screen = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let mut r = RECT::default();
        !desktop
            && GetWindowRect(front, &mut r).is_ok()
            && GetMonitorInfoW(
                MonitorFromWindow(front, MONITOR_DEFAULTTONEAREST),
                &mut screen,
            )
            .as_bool()
            && r == screen.rcMonitor
    }
}

pub fn in_view(window: HWND) -> bool {
    shown(window)
        && !full_screen_elsewhere(window)
        && frame(window).is_some_and(|mine| !covered(mine, above(window)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covered_only_when_nothing_is_left() {
        let r = |left, top, right, bottom| RECT {
            left,
            top,
            right,
            bottom,
        };
        let mine = r(100, 100, 500, 400);
        assert!(!covered(mine, [].into_iter()));
        assert!(covered(mine, [r(0, 0, 900, 900)].into_iter()));
        // Dos a medias la tapan entre las dos; con una rendija, no.
        assert!(covered(
            mine,
            [r(0, 0, 300, 900), r(300, 0, 900, 900)].into_iter()
        ));
        assert!(!covered(
            mine,
            [r(0, 0, 300, 900), r(301, 0, 900, 900)].into_iter()
        ));
    }
}
