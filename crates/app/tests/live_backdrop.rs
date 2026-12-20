//! Un fondo vivo detrás de una interfaz de Slint de verdad: tras muchos
//! repintados parciales y pasos al azar, la ventana tiene que quedar igual,
//! píxel a píxel, que repintada entera.
#![cfg(windows)]

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use dl_pixels::tiles::{Block, Painter, Source, TH, TW};
use i_slint_backend_winit::live::{Backdrop, Rect, render_offscreen};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, Image, PhysicalSize, Rgb8Pixel, SharedPixelBuffer};

slint::slint! {
    #[edition = "1.19"]
    export component Ui inherits Window {
        in property <length> scroll;
        in property <image> video;
        in property <length> video-x;
        in property <length> video-y;
        in property <bool> call;
        in property <int> hover;
        in property <string> clock;
        background: #05070d;
        Rectangle { width: 150px; background: #10182880; }
        for i in 30: Rectangle {
            x: 8px;
            y: 20px + i * 26px;
            width: 134px;
            height: 24px;
            border-radius: 6px;
            background: root.hover == i ? #4060c0a0 : #00000000;
            Text { x: 12px; text: "canal " + i; color: #d0d4dc; }
        }
        Rectangle {
            x: 160px;
            width: parent.width - 170px;
            height: parent.height - 50px;
            clip: true;
            for i in 40: Text {
                x: 10px;
                y: root.scroll + i * 31px;
                text: "Mensaje " + i + " con letras y más letras";
                color: #e8eaf0;
            }
            Rectangle { y: root.scroll + 400px; x: 30px; width: 200px; height: 120px; background: #285c28; }
        }
        if root.call: Rectangle {
            x: root.video-x;
            y: root.video-y;
            width: 300px;
            height: 170px;
            background: #000000c0;
            Image { x: 30px; y: 4px; width: 240px; height: 135px; source: root.video; }
            Text { y: 145px; text: root.clock; color: #60ff90; }
        }
        Text { x: 12px; y: parent.height - 20px; text: root.clock; color: white; }
    }
}

struct OneWindow(Rc<MinimalSoftwareWindow>);

impl Platform for OneWindow {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

/// Distinto en cada baldosa, cada píxel y cada paso. Unas baldosas se mueven
/// siempre y otras nunca.
struct Pattern(Rc<Cell<usize>>);

impl Source for Pattern {
    fn every(&self, col: usize, row: usize) -> u32 {
        u32::from(!(col + row * 3).is_multiple_of(5))
    }

    fn tile(&mut self, col: usize, row: usize, out: &mut Block) {
        let t = self.0.get() * self.every(col, row) as usize;
        for (y, line) in out.0.iter_mut().enumerate() {
            for (c, px) in line.iter_mut().enumerate() {
                for (x, v) in px.iter_mut().enumerate() {
                    *v = ((col * 977 + row * 5501 + x * 13 + y * 101 + c * 61 + t * 257) % 6400)
                        as u16;
                }
            }
        }
    }
}

struct Behind {
    painter: RefCell<Painter>,
    time: Rc<Cell<usize>>,
}

impl Behind {
    fn new(time: &Rc<Cell<usize>>, size: (usize, usize)) -> Behind {
        let mut painter = Painter::default();
        painter.set_keep(true);
        painter.resize(size.0, size.1);
        Behind {
            painter: RefCell::new(painter),
            time: time.clone(),
        }
    }
}

impl Backdrop for Behind {
    fn resize(&self, width: usize, height: usize) {
        self.painter.borrow_mut().resize(width, height);
    }

    fn compose(&self, pixels: &mut [u32], stride: usize, rect: Rect) {
        let source = &mut Pattern(self.time.clone());
        self.painter
            .borrow_mut()
            .compose(source, pixels, stride, rect);
    }

    fn step(&self, present: &mut dyn FnMut(&[u32], usize, Rect)) {
        self.painter.borrow_mut().frame(
            &mut Pattern(self.time.clone()),
            60,
            &mut Vec::new(),
            &mut |pixels, stride, x, y, w, h| present(pixels, stride, (x, y, w, h)),
        );
    }
}

/// Como `SetDIBitsToDevice`: `pixels` son filas enteras de la ventana.
fn copy(screen: &mut [u32], pixels: &[u32], stride: usize, (x, y, w, h): Rect) {
    for line in 0..h {
        screen[(y + line) * stride + x..][..w].copy_from_slice(&pixels[line * stride + x..][..w]);
    }
}

fn frame(window: &MinimalSoftwareWindow, behind: &Behind, screen: &mut [u32], whole: bool) {
    let width = window.window().size().width as usize;
    if whole {
        window.request_redraw();
    }
    window.draw_if_needed(|renderer| {
        renderer.set_repaint_buffer_type(if whole {
            RepaintBufferType::NewBuffer
        } else {
            RepaintBufferType::ReusedBuffer
        });
        render_offscreen(renderer, width, behind, &mut |pixels, stride, rect| {
            copy(screen, pixels, stride, rect);
        });
    });
}

fn picture(n: u32) -> Image {
    let mut px = SharedPixelBuffer::<Rgb8Pixel>::new(96, 54);
    for (i, p) in px.make_mut_slice().iter_mut().enumerate() {
        let v = (i as u32 * 7 + n * 31) as u8;
        *p = Rgb8Pixel::new(v, 255 - v, (n * 17) as u8);
    }
    Image::from_rgb8(px)
}

#[test]
fn partial_repaints_and_steps_match_a_whole_repaint() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
    slint::platform::set_platform(Box::new(OneWindow(window.clone()))).unwrap();
    let ui = Ui::new().unwrap();
    ui.show().unwrap();
    let mut seed = 20_261_220u32;
    let mut next = move |n: u32| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 12) % n
    };
    let time = Rc::new(Cell::new(0));
    for (round, (w, h, scale)) in [
        (1100, 700, 1.),
        (801, 603, 1.25),
        (1920, 1080, 1.),
        (640, 411, 1.5),
        (1279, 720, 1.),
    ]
    .into_iter()
    .enumerate()
    {
        window.dispatch_event(WindowEvent::ScaleFactorChanged {
            scale_factor: scale,
        });
        window.set_size(PhysicalSize::new(w, h));
        let size = (w as usize, h as usize);
        let behind = Behind::new(&time, size);
        let mut screen = vec![0; size.0 * size.1];
        frame(&window, &behind, &mut screen, true);
        for i in 0..64u32 {
            // Vídeo a 30 fotogramas por segundo y, entre medias, lo demás.
            if i % 2 == 0 {
                ui.set_video(picture(i));
            }
            for _ in 0..next(4) {
                match next(7) {
                    0 => ui.set_scroll(-(next(500) as f32)),
                    1 => ui.set_hover(next(30) as i32),
                    2 => ui.set_clock(format!("0:{i:02}").into()),
                    3 => ui.set_call(next(3) > 0),
                    4 => ui.set_video_x(next(500) as f32),
                    5 => ui.set_video_y(next(300) as f32),
                    _ => ui.set_scroll(ui.get_scroll() - 3.),
                }
            }
            frame(&window, &behind, &mut screen, false);
            if next(4) > 0 {
                time.set(time.get() + 1);
                behind.step(&mut |pixels, stride, rect| copy(&mut screen, pixels, stride, rect));
            }
            if i % 8 == 7 {
                let fresh = Behind::new(&time, size);
                let mut want = vec![0; screen.len()];
                frame(&window, &fresh, &mut want, true);
                if let Some(at) = (0..want.len()).find(|i| want[*i] != screen[*i]) {
                    let (x, y) = (at % size.0, at / size.0);
                    panic!(
                        "ronda {round}, paso {i}: {x},{y} (baldosa {},{}): {:08x}, no {:08x}",
                        x / TW,
                        y / TH,
                        screen[at],
                        want[at]
                    );
                }
            }
        }
    }
}
