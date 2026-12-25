//! Quién mueve el fondo: un hilo que descodifica, pinta en la ventana del
//! vídeo y duerme hasta la composición que toca. Con la ventana tapada, un
//! juego a pantalla completa o una pausa no hace nada; si la pausa se alarga,
//! suelta también el vídeo, y Windows conserva la imagen.

use super::cover;
use super::reel::{Reel, Sink, Source};
use super::rhythm::{Clock, Rhythm};
use dl_pixels::film::{Area, BAND, pitch};
use std::io;
use std::os::windows::io::AsRawHandle;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HANDLE, HWND, WAIT_OBJECT_0};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Threading::WaitForSingleObject;

/// Cada cuánto se mira si la ventana sigue a la vista.
const LOOK: Duration = Duration::from_millis(700);
/// Una pausa más larga suelta el vídeo.
const REST: Duration = Duration::from_secs(4);

#[derive(Debug, PartialEq)]
pub enum Event {
    /// Hay imagen que enseñar.
    Ready,
    /// Lo más claro y lo más oscuro de cada columna hasta ahora, si ha cambiado
    /// (solo de los fondos del usuario).
    Light(super::veil::Light),
    /// El archivo no servía.
    Failed,
}

/// Fotogramas por segundo; 0, quieto; `first`, quieto en el primero.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Order {
    pub fps: u32,
    pub first: bool,
}

pub struct Player {
    orders: Option<Sender<Order>>,
    /// Hay que acabar ya, también a mitad de un salto largo.
    quit: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// Un asa de ventana que cruza al hilo del reproductor. Las funciones que la
/// usan (`GetDC` y las de `cover`) valen desde cualquier hilo.
struct Handle(HWND);
// SAFETY: ver arriba; la ventana vive más que el hilo (`Player::drop`).
unsafe impl Send for Handle {}

impl Player {
    pub fn start(
        source: Source,
        reel: Reel,
        canvas: HWND,
        owner: HWND,
        watch: bool,
        tell: impl Fn(Event) + Send + 'static,
    ) -> io::Result<Player> {
        let (send, orders) = channel();
        let handles = (Handle(canvas), Handle(owner));
        let quit = Arc::new(AtomicBool::new(false));
        let stop = quit.clone();
        let thread = std::thread::Builder::new()
            .name("fondo".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                let (canvas, owner) = (&handles.0, &handles.1);
                let work = Work {
                    sheet: None,
                    light: watch.then(super::veil::Light::default),
                    told: None,
                    reel: Some(reel),
                    source,
                    canvas: canvas.0,
                    owner: owner.0,
                    seen: 0,
                    quit: &stop,
                    tell: &tell,
                };
                if work.run(&orders).is_err() {
                    tell(Event::Failed);
                }
            })?;
        Ok(Player {
            orders: Some(send),
            quit,
            thread: Some(thread),
        })
    }

    pub fn order(&self, order: Order) {
        if let Some(orders) = &self.orders {
            _ = orders.send(order);
        }
    }

    /// Termina el hilo; espera como mucho una composición y un fotograma.
    /// `false`: sigue vivo, y puede que pintando.
    pub fn stop(&mut self) -> bool {
        self.quit.store(true, Ordering::Release);
        self.orders.take();
        let Some(thread) = self.thread.take() else {
            return true;
        };
        // No `join`: al cerrar la app Windows puede haberlo parado ya, y
        // entonces entraría en pánico.
        // SAFETY: el asa es de `thread`, que sigue vivo aquí.
        unsafe { WaitForSingleObject(HANDLE(thread.as_raw_handle()), 2000) == WAIT_OBJECT_0 }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Lleva `reel` al fotograma `to` sin pintar nada. `false`: lo cortaron.
fn forward(reel: &mut Reel, to: usize, quit: &AtomicBool) -> io::Result<bool> {
    for i in 1..=to {
        if quit.load(Ordering::Acquire) {
            return Ok(false);
        }
        reel.advance(1, i == to, None)?;
    }
    Ok(true)
}

struct Work<'a> {
    source: Source,
    reel: Option<Reel>,
    /// Donde se convierte cada franja; se va con el vídeo en las pausas.
    sheet: Option<Sheet>,
    light: Option<super::veil::Light>,
    /// La última luz contada.
    told: Option<super::veil::Light>,
    canvas: HWND,
    owner: HWND,
    /// Fotograma que se ve, para seguir por él tras soltar el vídeo.
    seen: usize,
    quit: &'a AtomicBool,
    tell: &'a dyn Fn(Event),
}

impl Work<'_> {
    fn run(mut self, orders: &Receiver<Order>) -> io::Result<()> {
        let every = self.reel.as_ref().map_or(0, Reel::every);
        self.show(1, true)?;
        (self.tell)(Event::Ready);
        self.tell_light();
        if every == 0 {
            // Una imagen ya está puesta: Windows la conserva.
            return Ok(());
        }
        let mut order = Order {
            fps: 0,
            first: false,
        };
        let clock = Clock::new();
        let mut rhythm = Rhythm::new();
        let mut looked = Instant::now() - LOOK;
        let mut hidden = false;
        loop {
            if order.fps == 0 && order.first && self.seen != 1 {
                self.rewind()?;
            }
            if order.fps == 0 || hidden {
                // Quieto: hasta otra orden, o hasta que vuelva a verse.
                let wait = if hidden && order.fps > 0 { LOOK } else { REST };
                let next = if self.reel.is_none() && !(hidden && order.fps > 0) {
                    orders.recv().map_err(|_| RecvTimeoutError::Disconnected)
                } else {
                    orders.recv_timeout(wait)
                };
                match next {
                    Ok(next) => order = next,
                    Err(RecvTimeoutError::Disconnected) => return Ok(()),
                    Err(RecvTimeoutError::Timeout) if hidden && order.fps > 0 => {
                        if rhythm.since() > REST {
                            self.rest();
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => self.rest(),
                }
                hidden = order.fps > 0 && !cover::in_view(self.owner);
                looked = Instant::now();
                if order.fps > 0 && !hidden {
                    self.wake()?;
                    rhythm.restart();
                }
                continue;
            }
            loop {
                match orders.try_recv() {
                    Ok(next) => order = next,
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return Ok(()),
                }
            }
            if order.fps == 0 {
                continue;
            }
            if looked.elapsed() > LOOK {
                looked = Instant::now();
                self.tell_light();
                hidden = !cover::in_view(self.owner);
                if hidden {
                    continue;
                }
            }
            let step = (1_000_000 / u64::from(order.fps)).max(every);
            clock.wait(&mut rhythm, Duration::from_micros(step));
            let frames = rhythm.frames(Duration::from_micros(every));
            if frames > 0 {
                self.show(frames, false)?;
            }
        }
    }

    fn rest(&mut self) {
        self.reel = None;
        self.sheet = None;
    }

    /// El vídeo otra vez, por el fotograma que se ve.
    fn wake(&mut self) -> io::Result<()> {
        if self.reel.is_none() {
            let mut reel = self.source.open()?;
            if self.seen > 1 && !forward(&mut reel, self.seen, self.quit)? {
                return Ok(());
            }
            self.reel = Some(reel);
        }
        Ok(())
    }

    fn rewind(&mut self) -> io::Result<()> {
        self.reel = Some(self.source.open()?);
        self.show(1, true)
    }

    /// Avanza `n` fotogramas y pinta el último.
    fn show(&mut self, n: usize, whole: bool) -> io::Result<()> {
        let Some(reel) = &mut self.reel else {
            return Ok(());
        };
        let width = reel.size().0;
        let sheet = match &mut self.sheet {
            Some(sheet) => sheet,
            none => none.insert(Sheet::new(pitch(width), BAND)?),
        };
        let to = Canvas::new(self.canvas)?;
        let (light, from) = (&mut self.light, sheet.dc);
        let mut out = |area: Area, band: &[u32]| {
            if let Some(light) = light {
                light.look(area, band, width);
            }
            to.copy(from, area);
        };
        reel.advance(
            n,
            whole,
            Some(Sink {
                band: sheet.px(),
                out: &mut out,
            }),
        )?;
        self.seen = reel.frame();
        Ok(())
    }

    fn tell_light(&mut self) {
        if let Some(light) = self.light
            && self.told != Some(light)
        {
            self.told = Some(light);
            (self.tell)(Event::Light(light));
        }
    }
}

/// Una franja de píxeles que GDI copia sin intermediarios.
struct Sheet {
    dc: HDC,
    bitmap: HBITMAP,
    px: *mut u32,
    len: usize,
}

impl Sheet {
    fn new(width: usize, rows: usize) -> io::Result<Sheet> {
        let mut px = std::ptr::null_mut();
        // SAFETY: `info` describe el mapa de bits, que vive tanto como `px`
        // (`drop`); un DC en memoria vale para el hilo que lo crea.
        unsafe {
            let bitmap =
                CreateDIBSection(None, &info(width, rows), DIB_RGB_COLORS, &mut px, None, 0)?;
            let dc = CreateCompatibleDC(None);
            let sheet = Sheet {
                dc,
                bitmap,
                px: px.cast(),
                len: width * rows,
            };
            if dc.is_invalid() || SelectObject(dc, bitmap.into()).is_invalid() {
                return Err(io::ErrorKind::Other.into());
            }
            Ok(sheet)
        }
    }

    fn px(&mut self) -> &mut [u32] {
        // SAFETY: mide eso y vive tanto como `self`. GDI solo lo lee en
        // `Canvas::copy`, que espera a que acabe.
        unsafe { std::slice::from_raw_parts_mut(self.px, self.len) }
    }
}

impl Drop for Sheet {
    fn drop(&mut self) {
        // SAFETY: pareja de `new`; el DC suelta el mapa de bits al irse.
        unsafe {
            _ = DeleteDC(self.dc);
            _ = DeleteObject(self.bitmap.into());
        }
    }
}

fn info(w: usize, h: usize) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// Lo que hay pintado en el trozo `part` (x, y, ancho y alto) de la ventana del
/// vídeo, reducido a `size`: 0xRRGGBB por píxel. Mira cuatro puntos por píxel:
/// leer todo el vídeo cuesta 5 ms y quien lo pide lo desenfoca igual.
pub fn copy(canvas: HWND, part: [i32; 4], size: (usize, usize)) -> io::Result<Vec<u32>> {
    let (w, h) = (size.0 * 2, size.1 * 2);
    let mut sheet = Sheet::new(w, h)?;
    let from = Canvas::new(canvas)?;
    // SAFETY: los dos DC son de este hilo y viven hasta el final; `px` se lee
    // cuando GDI ya ha acabado.
    unsafe {
        SetStretchBltMode(sheet.dc, COLORONCOLOR);
        let (w, h) = (w as i32, h as i32);
        let [x, y, pw, ph] = part;
        StretchBlt(sheet.dc, 0, 0, w, h, Some(from.dc), x, y, pw, ph, SRCCOPY).ok()?;
        _ = GdiFlush();
    }
    Ok(halved(sheet.px(), w))
}

/// La media de cada cuatro píxeles de una imagen de `width` de ancho.
fn halved(px: &[u32], width: usize) -> Vec<u32> {
    let mut out = Vec::with_capacity(px.len() / 4);
    for rows in px.chunks_exact(width * 2) {
        let (top, low) = rows.split_at(width);
        for (a, b) in top.as_chunks::<2>().0.iter().zip(low.as_chunks::<2>().0) {
            let sum = |mask| a.iter().chain(b).map(|p| p & mask).sum::<u32>();
            out.push((sum(0xff00ff) >> 2 & 0xff00ff) | (sum(0xff00) >> 2 & 0xff00));
        }
    }
    out
}

/// Donde se pinta: la ventana del vídeo, mientras dura un fotograma.
struct Canvas {
    window: HWND,
    dc: HDC,
}

impl Canvas {
    fn new(window: HWND) -> io::Result<Canvas> {
        // SAFETY: la ventana vive mientras viva este hilo; el DC se suelta en
        // `drop`.
        let dc = unsafe { GetDC(Some(window)) };
        if dc.is_invalid() {
            Err(io::ErrorKind::Other.into())
        } else {
            Ok(Canvas { window, dc })
        }
    }

    /// Un trozo, desde la franja donde está.
    fn copy(&self, band: HDC, a: Area) {
        // SAFETY: los dos DC son de este hilo; lo que se sale no se pinta. La
        // franja se reutiliza: hay que esperar a que GDI la haya leído.
        unsafe {
            let (x, y) = (a.x as i32, a.y as i32);
            _ = BitBlt(
                self.dc,
                x,
                y,
                a.w as i32,
                a.h as i32,
                Some(band),
                x,
                0,
                SRCCOPY,
            );
            _ = GdiFlush();
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: pareja del GetDC de `new`.
        unsafe { ReleaseDC(Some(self.window), self.dc) };
    }
}

#[cfg(test)]
mod tests {
    use super::super::catalog;
    use super::*;

    #[test]
    fn copies_take_the_mean_of_four_dots() {
        let px = [
            [0xffffff, 0xffffff, 0x000004, 0x000008],
            [0xffffff, 0xffffff, 0x00fc00, 0xfc0000],
        ];
        assert_eq!(halved(px.as_flattened(), 4), [0xffffff, 0x3f3f03]);
    }

    #[test]
    fn long_jumps_can_be_cut() {
        let quit = AtomicBool::new(false);
        let mut reel = Source::File(catalog::all()[0].video.clone())
            .open()
            .unwrap();
        assert!(forward(&mut reel, 3, &quit).unwrap());
        assert_eq!(reel.frame(), 3);
        quit.store(true, Ordering::Release);
        assert!(!forward(&mut reel, 500, &quit).unwrap());
        assert_eq!(reel.frame(), 3);
    }
}
