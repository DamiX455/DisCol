//! Lo que se ve de cada fuente en el diálogo de compartir: miniaturas
//! vivas de las ventanas, una foto pequeña de cada pantalla e iconos.
//!
//! Las miniaturas las dibuja el propio Windows (DWM) encima de la nuestra:
//! no hay ninguna copia en la memoria de DisCol, ni se abre el otro proceso
//! ni se le mandan mensajes. Se crean al abrir el diálogo y se sueltan al
//! cerrarlo ([`Previews`] al destruirse).
#![cfg(windows)]

use windows_sys::Win32::Foundation::{HWND, RECT, SIZE};
use windows_sys::Win32::Graphics::Dwm::{
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE,
    DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE, DwmQueryThumbnailSourceSize,
    DwmRegisterThumbnail, DwmUnregisterThumbnail, DwmUpdateThumbnailProperties,
};
use windows_sys::Win32::Graphics::Gdi::{
    BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, GdiFlush, GetDC, HALFTONE, HBITMAP, HDC, HGDIOBJ, ReleaseDC, SRCCOPY,
    SelectObject, SetStretchBltMode, StretchBlt,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DI_NORMAL, DrawIconEx, GCLP_HICON, GCLP_HICONSM, GetClassLongPtrW, HICON,
};

/// Hueco de cada miniatura en píxeles físicos de nuestra ventana, y el
/// trozo visible de la lista que las recorta al desplazarse.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Grid {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub step_x: i32,
    pub step_y: i32,
    pub columns: i32,
    pub top: i32,
    pub bottom: i32,
}

/// Dónde va la miniatura `n` de una fuente de `size` píxeles: centrada en
/// su hueco sin deformarla, y recortada por arriba y por abajo. Destino y
/// trozo de la fuente como (izquierda, arriba, derecha, abajo).
type Edges = (i32, i32, i32, i32);
fn place(g: Grid, n: i32, size: (i32, i32)) -> Option<(Edges, Edges)> {
    if size.0 <= 0 || size.1 <= 0 || g.width <= 0 || g.height <= 0 || g.columns <= 0 {
        return None;
    }
    let scale = (f64::from(g.width) / f64::from(size.0))
        .min(f64::from(g.height) / f64::from(size.1))
        .min(1.);
    let w = (f64::from(size.0) * scale).round().max(1.) as i32;
    let h = (f64::from(size.1) * scale).round().max(1.) as i32;
    let x = g.x + (n % g.columns) * g.step_x + (g.width - w) / 2;
    let y = g.y + (n / g.columns) * g.step_y + (g.height - h) / 2;
    let (top, bottom) = (y.max(g.top), (y + h).min(g.bottom));
    if bottom <= top {
        return None;
    }
    let source = |at: i32| (f64::from(at - y) / scale).round() as i32;
    Some((
        (x, top, x + w, bottom),
        (0, source(top), size.0, source(bottom).min(size.1)),
    ))
}

/// Las miniaturas registradas, en el orden de la lista.
#[derive(Default)]
pub struct Previews {
    thumbs: Vec<Option<isize>>,
    shown: Option<Grid>,
}

impl Previews {
    pub fn new(owner: isize, windows: impl Iterator<Item = isize>) -> Self {
        let thumbs = windows
            .map(|source| {
                let mut id = 0;
                // SAFETY: dos HWND (uno puede haber caducado: devuelve error)
                // y una salida viva.
                let hr = unsafe { DwmRegisterThumbnail(owner as HWND, source as HWND, &mut id) };
                (hr == 0).then_some(id)
            })
            .collect();
        Self {
            thumbs,
            shown: None,
        }
    }

    /// Coloca todas; `None` las esconde. No hace nada si no cambió.
    pub fn show(&mut self, grid: Option<Grid>) {
        if self.shown == grid {
            return;
        }
        self.shown = grid;
        for (n, id) in self.thumbs.iter().enumerate() {
            let Some(id) = *id else { continue };
            let mut size = SIZE::default();
            // SAFETY: miniatura registrada por nosotros y salida viva.
            let known = unsafe { DwmQueryThumbnailSourceSize(id, &mut size) } == 0;
            let at = grid
                .filter(|_| known)
                .and_then(|g| place(g, n as i32, (size.cx, size.cy)));
            let mut p = DWM_THUMBNAIL_PROPERTIES {
                dwFlags: DWM_TNP_VISIBLE,
                ..Default::default()
            };
            if let Some((to, from)) = at {
                let rect = |(left, top, right, bottom): Edges| RECT {
                    left,
                    top,
                    right,
                    bottom,
                };
                p.dwFlags |=
                    DWM_TNP_RECTDESTINATION | DWM_TNP_RECTSOURCE | DWM_TNP_SOURCECLIENTAREAONLY;
                p.rcDestination = rect(to);
                p.rcSource = rect(from);
                p.fVisible = 1;
            }
            // SAFETY: miniatura propia y estructura viva.
            unsafe { DwmUpdateThumbnailProperties(id, &p) };
        }
    }
}

impl Drop for Previews {
    fn drop(&mut self) {
        for id in self.thumbs.iter().flatten() {
            // SAFETY: cada miniatura se suelta una sola vez.
            unsafe { DwmUnregisterThumbnail(*id) };
        }
    }
}

/// Un mapa de bits de 32 bits propio, de arriba abajo, con su DC.
struct Canvas {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    len: usize,
}

impl Canvas {
    fn new(width: i32, height: i32) -> Option<Self> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        // SAFETY: DC de memoria propio y DIB con cabecera completa; lo que
        // falla se suelta aquí mismo.
        unsafe {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            if dc.is_null() {
                return None;
            }
            let bitmap = CreateDIBSection(
                dc,
                &info,
                DIB_RGB_COLORS,
                &mut bits,
                std::ptr::null_mut(),
                0,
            );
            if bitmap.is_null() || bits.is_null() {
                DeleteDC(dc);
                return None;
            }
            let old = SelectObject(dc, bitmap);
            Some(Self {
                dc,
                bitmap,
                old,
                bits: bits.cast(),
                len: (width * height * 4) as usize,
            })
        }
    }

    fn pixels(&mut self) -> &mut [u8] {
        // SAFETY: el DIB vive tanto como `self`; GdiFlush termina lo que GDI
        // tuviera pendiente antes de mirarlo.
        unsafe {
            GdiFlush();
            std::slice::from_raw_parts_mut(self.bits, self.len)
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: objetos propios, soltados una vez y con el bitmap fuera
        // del DC.
        unsafe {
            SelectObject(self.dc, self.old);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

/// Foto reducida de un trozo del escritorio, RGB de 24 bits.
pub fn screen(rect: (i32, i32, i32, i32), width: i32, height: i32) -> Option<Vec<u8>> {
    let (x, y, w, h) = rect;
    let mut canvas = Canvas::new(width, height)?;
    // SAFETY: DC de la pantalla, devuelto abajo, y un DC propio del tamaño
    // pedido.
    let ok = unsafe {
        let desktop = GetDC(std::ptr::null_mut());
        SetStretchBltMode(canvas.dc, HALFTONE);
        let ok = StretchBlt(canvas.dc, 0, 0, width, height, desktop, x, y, w, h, SRCCOPY);
        ReleaseDC(std::ptr::null_mut(), desktop);
        ok
    };
    (ok != 0).then(|| {
        let bgra = canvas.pixels().as_chunks::<4>().0;
        bgra.iter().flat_map(|p| [p[2], p[1], p[0]]).collect()
    })
}

/// Lado de los iconos, en píxeles.
pub const ICON: i32 = 32;

/// El icono de la clase de la ventana en RGBA sin premultiplicar. Se lee de
/// Windows, sin preguntar a la ventana (WM_GETICON) ni abrir su proceso.
pub fn icon(hwnd: isize) -> Option<Vec<u8>> {
    let hwnd = hwnd as HWND;
    // SAFETY: consultas de solo lectura; con un HWND caducado valen 0.
    let handle = unsafe {
        match GetClassLongPtrW(hwnd, GCLP_HICON) {
            0 => GetClassLongPtrW(hwnd, GCLP_HICONSM),
            big => big,
        }
    } as HICON;
    if handle.is_null() {
        return None;
    }
    // Sobre negro y sobre blanco: la diferencia es la transparencia, y vale
    // también para los iconos antiguos, que solo llevan máscara.
    let draw = |back: u8| {
        let mut canvas = Canvas::new(ICON, ICON)?;
        canvas.pixels().fill(back);
        // SAFETY: icono ajeno de solo lectura y DC propio.
        let ok = unsafe {
            DrawIconEx(
                canvas.dc,
                0,
                0,
                handle,
                ICON,
                ICON,
                0,
                std::ptr::null_mut(),
                DI_NORMAL,
            )
        };
        (ok != 0).then(|| canvas.pixels().to_vec())
    };
    let (black, white) = (draw(0)?, draw(255)?);
    let out = unblend(&black, &white);
    out.as_chunks::<4>()
        .0
        .iter()
        .any(|p| p[3] != 0)
        .then_some(out)
}

/// BGRA dibujado sobre negro y sobre blanco → RGBA con su transparencia.
fn unblend(black: &[u8], white: &[u8]) -> Vec<u8> {
    let pairs = black
        .as_chunks::<4>()
        .0
        .iter()
        .zip(white.as_chunks::<4>().0);
    pairs
        .flat_map(|(b, w)| {
            let alpha = 255 - w[1].saturating_sub(b[1]);
            let color = |c: u8| {
                (u32::from(c) * 255)
                    .checked_div(u32::from(alpha))
                    .unwrap_or(0)
                    .min(255) as u8
            };
            [color(b[2]), color(b[1]), color(b[0]), alpha]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRID: Grid = Grid {
        x: 100,
        y: 50,
        width: 160,
        height: 90,
        step_x: 170,
        step_y: 130,
        columns: 3,
        top: 50,
        bottom: 250,
    };

    #[test]
    fn previews_fit_their_card_and_clip_to_the_list() {
        // 16:9 llena el hueco; la quinta va en la segunda fila.
        let (to, from) = place(GRID, 0, (1600, 900)).unwrap();
        assert_eq!((to, from), ((100, 50, 260, 140), (0, 0, 1600, 900)));
        let (to, from) = place(GRID, 4, (1600, 900)).unwrap();
        assert_eq!(to, (270, 180, 430, 250));
        assert_eq!(from, (0, 0, 1600, 700));
        // Vertical: centrada, sin deformar. Pequeña: no se amplía.
        assert_eq!(place(GRID, 0, (900, 1800)).unwrap().0, (157, 50, 202, 140));
        assert_eq!(place(GRID, 0, (80, 40)).unwrap().0, (140, 75, 220, 115));
        // Desplazada: se recorta por arriba, y fuera no se dibuja.
        let up = Grid { y: 20, ..GRID };
        let (to, from) = place(up, 0, (1600, 900)).unwrap();
        assert_eq!((to.1, from.1), (50, 300));
        assert!(place(Grid { y: -60, ..GRID }, 0, (1600, 900)).is_none());
        assert!(place(GRID, 0, (0, 900)).is_none());
    }

    #[test]
    fn icon_transparency_from_two_backgrounds() {
        // Opaco rojo (BGR 0,0,255), transparente y blanco al 50 %.
        let black = [0, 0, 255, 0, 0, 0, 0, 0, 128, 128, 128, 0];
        let white = [0, 0, 255, 0, 255, 255, 255, 0, 255, 255, 255, 0];
        let out = unblend(&black, &white);
        assert_eq!(out[..4], [255, 0, 0, 255]);
        assert_eq!(out[7], 0);
        assert_eq!(out[8..], [255, 255, 255, 128]);
    }

    #[test]
    fn a_dead_window_has_no_preview_nor_icon() {
        assert!(icon(0).is_none());
        let mut p = Previews::new(0, [0isize].into_iter());
        assert_eq!(p.thumbs, [None]);
        p.show(Some(GRID));
    }
}
