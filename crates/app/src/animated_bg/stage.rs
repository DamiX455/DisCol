//! El fondo en la pantalla. El vídeo se pinta en una ventana aparte, que no
//! se ve, y Windows la compone por debajo de la interfaz: la estira, la
//! encuadra, la desenfoca y la atenúa él. Mover el fondo no repinta la interfaz, no abre la
//! gráfica en este proceso y cuesta lo mismo con la ventana a pantalla
//! completa. La interfaz va encima con su transparencia (`live.rs`, en
//! `vendor/i-slint-backend-winit`).

use super::player::{self, Event, Player};
use super::reel::Source;
use i_slint_backend_winit::live::Backdrop;
use std::cell::Cell;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D1_BORDER_MODE_HARD;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, Interface, w};

/// Qué parte del fondo se ve: `zoom` en %, y el lado al que se pega en cada
/// eje (0, 1 centro o 2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Framing {
    pub zoom: u8,
    pub x: u8,
    pub y: u8,
}

/// Escala y posición con las que una imagen cubre la ventana.
pub fn cover(image: (usize, usize), window: (usize, usize), framing: Framing) -> (f32, f32, f32) {
    let (w, h) = (image.0.max(1) as f32, image.1.max(1) as f32);
    let (ww, wh) = (window.0 as f32, window.1 as f32);
    let scale = (ww / w).max(wh / h) * f32::from(framing.zoom.max(100)) / 100.;
    let at = |room: f32, side: u8| (room * f32::from(side.min(2)) / 2.).round();
    (
        scale,
        at(ww - w * scale, framing.x),
        at(wh - h * scale, framing.y),
    )
}

/// Qué parte de la imagen se ve a lo ancho, de 0 a 1.
fn shown(image: (usize, usize), window: (usize, usize), framing: Framing) -> (f32, f32) {
    let (scale, x, _) = cover(image, window, framing);
    let at = |px: f32| (px / (image.0.max(1) as f32 * scale).max(1.)).clamp(0., 1.);
    (at(-x), at(window.0 as f32 - x))
}

/// El trozo de la imagen que llena la ventana: x, y, ancho y alto.
fn part(image: (usize, usize), window: (usize, usize), framing: Framing) -> [i32; 4] {
    let (scale, x, y) = cover(image, window, framing);
    [-x, -y, window.0 as f32, window.1 as f32].map(|px| (px / scale).round() as i32)
}

/// La ventana del vídeo, donde pinta el reproductor. La segunda parte: aún hay
/// quien pinta en ella y se queda hasta que se cierre su dueña.
struct Canvas(HWND, Cell<bool>);

// SAFETY: la que llama Windows; no hace nada propio.
unsafe extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(h, m, w, l) }
}

impl Canvas {
    fn new(owner: HWND, size: (usize, usize)) -> windows::core::Result<Canvas> {
        let class = w!("DisColFondo");
        // SAFETY: registrar la clase otra vez solo falla. La ventana es de
        // este hilo y se cierra en `drop`; tapada (`CLOAK`) desde antes de
        // enseñarse, no aparece en ningún sitio más que en la composición.
        unsafe {
            let module = HINSTANCE(GetWindowLongPtrW(owner, GWLP_HINSTANCE) as _);
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: module,
                lpszClassName: class,
                ..Default::default()
            });
            let canvas = Canvas(
                CreateWindowExW(
                    WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT,
                    class,
                    None,
                    WS_POPUP | WS_DISABLED,
                    0,
                    0,
                    size.0 as i32,
                    size.1 as i32,
                    Some(owner),
                    None,
                    Some(module),
                    None,
                )?,
                Cell::new(false),
            );
            SetLayeredWindowAttributes(canvas.0, COLORREF(0), 255, LWA_ALPHA)?;
            let yes = BOOL(1);
            DwmSetWindowAttribute(canvas.0, DWMWA_CLOAK, (&raw const yes).cast(), 4)?;
            let _ = ShowWindow(canvas.0, SW_SHOWNOACTIVATE);
            Ok(canvas)
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        if !self.1.get() {
            // SAFETY: una ventana nuestra; falla si ya se fue con su dueña.
            unsafe { _ = DestroyWindow(self.0) };
        }
    }
}

pub struct Stage {
    // Se sueltan en este orden: primero el que pinta.
    player: Player,
    target: IDCompositionTarget,
    /// La imagen va dentro de otra para atenuarla ya desenfocada.
    root: IDCompositionVisual2,
    picture: IDCompositionVisual2,
    scale: IDCompositionScaleTransform,
    light: IDCompositionEffectGroup,
    blur: IDCompositionGaussianBlurEffect,
    device: IDCompositionDesktopDevice,
    canvas: Canvas,
    image: (usize, usize),
    moves: bool,
    window: Cell<(usize, usize)>,
    look: Cell<Look>,
}

impl Drop for Stage {
    fn drop(&mut self) {
        self.canvas.1.set(!self.player.stop());
    }
}

/// Cómo se ve el fondo.
#[derive(Clone, Copy, PartialEq)]
pub struct Look {
    /// Cuánto se ve, de 0 a 1, sobre `base` (0xRRGGBB).
    pub light: f32,
    pub base: u32,
    pub framing: Framing,
    /// Desenfoque, en píxeles de la imagen.
    pub blur: u8,
}

impl Stage {
    /// Abre `source` y empieza a prepararlo en otro hilo; cuando hay algo que
    /// enseñar, `tell` recibe `Event::Ready` desde ese hilo.
    pub fn open(
        owner: HWND,
        source: Source,
        watch: bool,
        tell: impl Fn(Event) + Send + 'static,
    ) -> std::io::Result<Stage> {
        let reel = source.open()?;
        let (image, moves) = (reel.size(), reel.every() > 0);
        let canvas = Canvas::new(owner, image)?;
        // SAFETY: objetos COM de este hilo; sin dispositivo gráfico, quien
        // compone es DWM.
        unsafe {
            let device: IDCompositionDesktopDevice = DCompositionCreateDevice3(None)?;
            let target = device.CreateTargetForHwnd(owner, false)?;
            let (root, picture) = (device.CreateVisual()?, device.CreateVisual()?);
            root.AddVisual(&picture, true, None)?;
            picture.SetContent(&device.CreateSurfaceFromHwnd(canvas.0)?)?;
            picture.SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR)?;
            let scale = device.CreateScaleTransform()?;
            picture.SetTransform(&scale)?;
            let light = device.CreateEffectGroup()?;
            root.SetEffect(&light)?;
            let blur = device
                .cast::<IDCompositionDevice3>()?
                .CreateGaussianBlurEffect()?;
            // Los bordes se repiten: no se aclaran ni se oscurecen.
            blur.SetBorderMode(D2D1_BORDER_MODE_HARD)?;
            let player = Player::start(source, reel, canvas.0, owner, watch, tell)?;
            Ok(Stage {
                player,
                target,
                root,
                picture,
                scale,
                light,
                blur,
                device,
                canvas,
                image,
                moves,
                window: Cell::default(),
                look: Cell::new(Look {
                    light: 1.,
                    base: 0,
                    framing: Framing {
                        zoom: 100,
                        x: 1,
                        y: 1,
                    },
                    blur: 0,
                }),
            })
        }
    }

    /// Es un vídeo y no una imagen.
    pub fn moves(&self) -> bool {
        self.moves
    }

    pub fn player(&self) -> &Player {
        &self.player
    }

    pub fn adjust(&self, look: Look) -> windows::core::Result<()> {
        let old = self.look.replace(look);
        if old == look {
            return Ok(());
        }
        // SAFETY: como en `open`.
        unsafe {
            self.light.SetOpacity2(look.light)?;
            if old.blur != look.blur {
                self.blur.SetStandardDeviation2(look.blur.into())?;
                let effect: IDCompositionEffect = self.blur.cast()?;
                self.picture.SetEffect((look.blur > 0).then_some(&effect))?;
            }
        }
        self.place()
    }

    /// Qué parte de la imagen se ve a lo ancho, de 0 a 1.
    pub fn shown(&self, window: (usize, usize), framing: Framing) -> (f32, f32) {
        shown(self.image, window, framing)
    }

    /// Una copia pequeña de lo que se ve en la ventana, ya atenuado, en RGB.
    pub fn copy(&self, size: (usize, usize)) -> std::io::Result<Vec<u8>> {
        let (window, look) = (self.window.get(), self.look.get());
        if window.0 == 0 || window.1 == 0 {
            return Err(std::io::ErrorKind::NotFound.into());
        }
        let part = part(self.image, window, look.framing);
        let px = player::copy(self.canvas.0, part, size)?;
        Ok(px.into_iter().flat_map(|p| dimmed(p, look)).collect())
    }

    fn place(&self) -> windows::core::Result<()> {
        let (k, x, y) = cover(self.image, self.window.get(), self.look.get().framing);
        // SAFETY: como en `open`.
        unsafe {
            self.scale.SetScaleX2(k)?;
            self.scale.SetScaleY2(k)?;
            self.picture.SetOffsetX2(x)?;
            self.picture.SetOffsetY2(y)?;
            self.device.Commit()
        }
    }
}

/// Un píxel del fondo como lo deja `Look::light`: [r, g, b].
fn dimmed(px: u32, look: Look) -> [u8; 3] {
    let (px, base) = (px.to_be_bytes(), look.base.to_be_bytes());
    [1, 2, 3].map(|i| {
        let (v, base) = (f32::from(px[i]), f32::from(base[i]));
        (base + (v - base) * look.light).round() as u8
    })
}

impl Backdrop for Stage {
    fn resize(&self, width: usize, height: usize) {
        let old = self.window.replace((width, height));
        if old == (width, height) {
            return;
        }
        // La primera vez, el fondo aparece con la interfaz ya encima.
        // SAFETY: como en `open`.
        let shown = old != (0, 0) || unsafe { self.target.SetRoot(&self.root).is_ok() };
        if shown {
            _ = self.place();
        }
    }

    fn base(&self) -> u32 {
        self.look.get().base
    }

    fn refused(&self) {
        super::refused();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_are_as_dim_as_the_window() {
        let look = |light, base| Look {
            light,
            base,
            framing: Framing {
                zoom: 100,
                x: 1,
                y: 1,
            },
            blur: 0,
        };
        assert_eq!(dimmed(0xff_64_32_00, look(1., 0)), [100, 50, 0]);
        assert_eq!(dimmed(0x00_64_32_00, look(0.5, 0)), [50, 25, 0]);
        assert_eq!(dimmed(0x00_64_32_00, look(0.5, 0xffffff)), [178, 153, 128]);
    }

    #[test]
    fn covers_any_window_and_keeps_the_chosen_side() {
        let f = |x, y, zoom| Framing { zoom, x, y };
        // Misma forma: sin recortar nada.
        assert_eq!(cover((1920, 1080), (1280, 720), f(2, 1, 100)).1, 0.);
        // Ventana estrecha: sobra a lo ancho y se conserva la derecha.
        let (k, x, y) = cover((1920, 1080), (800, 900), f(2, 1, 100));
        assert!((k - 900. / 1080.).abs() < 1e-6 && x == -800. && y == 0.);
        assert_eq!(cover((1920, 1080), (800, 900), f(0, 1, 100)).1, 0.);
        assert_eq!(cover((1920, 1080), (800, 900), f(1, 1, 100)).1, -400.);
        // Ancha: sobra por arriba y por abajo; con zoom, también a los lados.
        assert_eq!(
            cover((1920, 1080), (1920, 540), f(1, 1, 100)),
            (1., 0., -270.)
        );
        assert_eq!(
            cover((1920, 1080), (1920, 1080), f(1, 2, 200)),
            (2., -960., -1080.)
        );
        // Y lo que copian los cristales, en píxeles de la imagen.
        assert_eq!(
            part((1920, 1080), (800, 900), f(2, 1, 100)),
            [960, 0, 960, 1080]
        );
        assert_eq!(
            part((1920, 1080), (1920, 1080), f(1, 2, 200)),
            [480, 540, 960, 540]
        );
        // El velo solo mira lo que se ve.
        for (window, side, from, to) in [
            ((1280, 720), 2, 0., 1.),
            ((800, 900), 2, 0.5, 1.),
            ((800, 900), 0, 0., 0.5),
        ] {
            let (a, b) = shown((1920, 1080), window, f(side, 1, 100));
            assert!(
                (a - from).abs() < 1e-4 && (b - to).abs() < 1e-4,
                "{window:?}: {a} {b}"
            );
        }
    }
}
