//! Lo que pinta el fondo detrás de la interfaz: una escena (`escena.rs`) o
//! un vídeo (`bucle.rs`). El renderizador lo llama al pintar la ventana
//! (`compose`) y, entre medias, en cada paso del fondo (`step`), que toca
//! solo las baldosas que se mueven y no vuelve a pintar la interfaz.
use super::bucle::{Bucle, MAGIC, Source, bad};
use super::escena::{self, Escena};
use super::pages::Pages;
use dl_pixels::scene::Scene;
use dl_pixels::still::Framing;
use dl_pixels::tiles::{self, Painter};
use dl_pixels::video::Video;
use i_slint_backend_winit::live::{Backdrop, Rect};
use std::cell::{Cell, RefCell};
use std::io;
use std::sync::{Arc, mpsc};

enum Picture {
    Scene {
        file: Arc<Escena>,
        scene: Box<Scene>,
    },
    Video {
        bucle: Bucle,
        video: Video,
        at: usize,
    },
}

impl Picture {
    fn source(&mut self) -> &mut dyn tiles::Source {
        match self {
            Picture::Scene { scene, .. } => &mut **scene,
            Picture::Video { video, .. } => video,
        }
    }
}

type Target = ((usize, usize), u8, Framing);

struct Inner {
    painter: Painter,
    picture: Picture,
    size: (usize, usize),
    dim: u8,
    framing: Framing,
    /// Para qué tamaño y oscurecido está hecha la imagen de la escena.
    have: Option<Target>,
    #[cfg(windows)]
    softening: Option<mpsc::Receiver<io::Result<Bucle>>>,
    building: Option<(Target, mpsc::Receiver<io::Result<Pages>>)>,
}

pub struct Engine {
    inner: RefCell<Inner>,
    /// Pasos por segundo: cada cuántos se pinta una baldosa lenta.
    pub fps: Cell<u32>,
    /// Avisa, desde otro hilo, de que hay que llamar a `arrived`.
    notify: Arc<dyn Fn() + Send + Sync>,
}

impl Engine {
    pub fn open(
        source: Source,
        dim: u8,
        notify: impl Fn() + Send + Sync + 'static,
    ) -> io::Result<Engine> {
        let picture = if &source.magic()? == MAGIC {
            let mut bucle = Bucle::open(source)?;
            let video = first_frame(&mut bucle, dim)?;
            Picture::Video {
                bucle,
                video,
                at: 0,
            }
        } else {
            let file = Escena::open(source)?;
            Picture::Scene {
                scene: Box::new(file.scene()?),
                file: Arc::new(file),
            }
        };
        Ok(Engine {
            inner: RefCell::new(Inner {
                painter: Painter::default(),
                picture,
                size: (0, 0),
                dim,
                framing: Framing::default(),
                have: None,
                #[cfg(windows)]
                softening: None,
                building: None,
            }),
            fps: Cell::new(60),
            notify: Arc::new(notify),
        })
    }

    pub fn is_video(&self) -> bool {
        matches!(&self.inner.borrow().picture, Picture::Video { .. })
    }

    #[cfg(windows)]
    pub fn soften(&self, source: Source, level: u8) -> io::Result<()> {
        let (tx, rx) = mpsc::sync_channel(1);
        let notify = Arc::downgrade(&self.notify);
        std::thread::Builder::new()
            .name("fondo-desenfoque".into())
            .spawn(move || {
                let result = Bucle::open(source)
                    .and_then(|b| b.softened(level, || notify.strong_count() > 0));
                if tx.send(result).is_ok()
                    && let Some(notify) = notify.upgrade()
                {
                    notify();
                }
            })?;
        self.inner.borrow_mut().softening = Some(rx);
        Ok(())
    }

    /// La cadencia más alta que aprovecha; 0, si está quieto.
    pub fn top_fps(&self) -> u32 {
        match &self.inner.borrow().picture {
            Picture::Scene { scene, .. } if scene.moves() => 60,
            Picture::Scene { .. } => 0,
            Picture::Video { bucle, .. } if bucle.frames() > 1 => bucle.fps.into(),
            Picture::Video { .. } => 0,
        }
    }

    /// Guarda la interfaz para moverse detrás de ella, o la suelta. Si
    /// devuelve `true`, hay que volver a pintar la ventana entera.
    pub fn set_moving(&self, moving: bool) -> bool {
        self.inner.borrow_mut().painter.set_keep(moving) && moving
    }

    /// Otro oscurecido: se ve el de antes hasta que el nuevo está listo.
    #[cfg(test)]
    pub fn set_dim(&self, dim: u8) -> io::Result<()> {
        self.adjust(dim, Framing::default())
    }

    pub fn adjust(&self, dim: u8, framing: Framing) -> io::Result<()> {
        let inner = &mut *self.inner.borrow_mut();
        if inner.dim == dim && inner.framing == framing {
            return Ok(());
        }
        inner.framing = framing;
        inner.dim = dim;
        if let Picture::Video { bucle, video, at } = &mut inner.picture {
            let mut next = Video::new((bucle.width as usize, bucle.height as usize), dim);
            bucle.frame(*at, &mut next.rgb)?;
            next.resize_framed(inner.size.0.max(1), inner.size.1.max(1), framing);
            *video = next;
        }
        self.build(inner);
        Ok(())
    }

    /// Lleva la animación al segundo `time`.
    pub fn advance(&self, time: f64) -> io::Result<()> {
        match &mut self.inner.borrow_mut().picture {
            Picture::Scene { scene, .. } => scene.set_time(time),
            Picture::Video { bucle, video, at } => {
                let next = (time * f64::from(bucle.fps)) as usize % bucle.frames();
                if next != *at {
                    bucle.frame(next, &mut video.rgb)?;
                    *at = next;
                    video.fresh = true;
                }
            }
        }
        Ok(())
    }

    /// Toma una miniatura de la composición real, sin contaminar las
    /// baldosas que conservan la interfaz ni retener una copia de la ventana.
    pub fn preview(&self) -> slint::Image {
        use dl_pixels::tiles::{Block, TH, TW};
        let inner = &mut *self.inner.borrow_mut();
        let (w, h) = inner.size;
        if w < 2
            || h < 2
            || matches!(&inner.picture,Picture::Scene{scene,..} if !scene.ready_for(w,h))
        {
            return slint::Image::default();
        }
        let ratio = (w as f64 / 180.).max(h as f64 / 100.);
        let (pw, ph) = (
            ((w as f64 / ratio) as usize).max(1),
            ((h as f64 / ratio) as usize).max(1),
        );
        let mut rgb = slint::SharedPixelBuffer::<slint::Rgb8Pixel>::new(pw as u32, ph as u32);
        let bytes = rgb.make_mut_bytes();
        let mut block = Block::default();
        let source = inner.picture.source();
        for row in 0..h.div_ceil(TH) {
            for col in 0..w.div_ceil(TW) {
                source.tile(col, row, &mut block);
                for y in (row * TH * ph).div_ceil(h)..((row + 1) * TH * ph).div_ceil(h).min(ph) {
                    for x in (col * TW * pw).div_ceil(w)..((col + 1) * TW * pw).div_ceil(w).min(pw)
                    {
                        for c in 0..3 {
                            bytes[(y * pw + x) * 3 + c] =
                                (block.0[y * h / ph % TH][c][x * w / pw % TW] >> 6) as u8;
                        }
                    }
                }
            }
        }
        slint::Image::from_rgb8(rgb)
    }

    /// Qué parte de la ventana pintó la interfaz desde el último paso.
    pub fn take_touched(&self) -> f32 {
        self.inner.borrow_mut().painter.take_touched()
    }

    /// Prepara la imagen en otro hilo, si la que hay no sirve. De una en una:
    /// al estirar la ventana se hacen las que da tiempo.
    fn build(&self, inner: &mut Inner) {
        let target = (inner.size, inner.dim, inner.framing);
        let Picture::Scene { file, .. } = &inner.picture else {
            return;
        };
        let (w, h) = inner.size;
        if inner.building.is_some() || inner.have == Some(target) || w < 2 || h < 2 {
            return;
        }
        let (tx, rx) = mpsc::sync_channel(1);
        let (file, notify) = (file.clone(), self.notify.clone());
        let work = move || {
            let _ = tx.send(file.framed(target.0, target.1, target.2));
            drop(file);
            notify();
        };
        let thread = std::thread::Builder::new()
            .name("fondo-imagen".into())
            .stack_size(512 * 1024);
        if thread.spawn(work).is_ok() {
            inner.building = Some((target, rx));
        }
    }

    /// Recoge la imagen que se preparaba. `true`: hay una nueva y toca pintar
    /// la ventana entera.
    pub fn arrived(&self) -> io::Result<bool> {
        let inner = &mut *self.inner.borrow_mut();
        #[cfg(windows)]
        if let Some(rx) = &inner.softening {
            let result = match rx.try_recv() {
                Ok(value) => value,
                Err(mpsc::TryRecvError::Empty) => return Ok(false),
                Err(mpsc::TryRecvError::Disconnected) => Err(bad()),
            };
            inner.softening = None;
            let mut bucle = result?;
            if let Picture::Video {
                at,
                bucle: original,
                ..
            } = &inner.picture
            {
                if bucle.frames() != original.frames() || bucle.fps != original.fps {
                    return Err(bad());
                }
                let mut video =
                    Video::new((bucle.width as usize, bucle.height as usize), inner.dim);
                bucle.frame(*at, &mut video.rgb)?;
                video.resize_framed(inner.size.0.max(1), inner.size.1.max(1), inner.framing);
                inner.picture = Picture::Video {
                    bucle,
                    video,
                    at: *at,
                };
                return Ok(true);
            }
        }
        let Some((target, rx)) = &inner.building else {
            return Ok(false);
        };
        let target = *target;
        let pages = match rx.try_recv() {
            Ok(pages) => pages,
            Err(mpsc::TryRecvError::Empty) => return Ok(false),
            Err(mpsc::TryRecvError::Disconnected) => Err(bad()),
        };
        inner.building = None;
        if let Picture::Scene { scene, .. } = &mut inner.picture {
            scene.set_framed(target.0, target.1, Box::new(pages?), target.2);
            inner.have = Some(target);
        }
        self.build(inner);
        Ok(true)
    }

    /// Espera a la imagen (pruebas).
    #[cfg(test)]
    fn wait(&self) {
        while self.inner.borrow().building.is_some() {
            std::thread::sleep(std::time::Duration::from_millis(2));
            self.arrived().unwrap();
        }
    }

    /// El primer byte del fotograma puesto (pruebas).
    #[cfg(test)]
    pub fn first_byte(&self) -> u8 {
        match &self.inner.borrow().picture {
            Picture::Video { video, .. } => video.rgb[0],
            Picture::Scene { .. } => 0,
        }
    }
}

fn first_frame(bucle: &mut Bucle, dim: u8) -> io::Result<Video> {
    let mut video = Video::new((bucle.width as usize, bucle.height as usize), dim);
    bucle.frame(0, &mut video.rgb)?;
    Ok(video)
}

/// Comprueba un `.bucle` ajeno entero por dentro antes de aceptarlo.
pub fn check(source: Source) -> io::Result<()> {
    if &source.magic()? == MAGIC {
        return first_frame(&mut Bucle::open(source)?, 70).map(|_| ());
    }
    let file = escena::Escena::open(source)?;
    file.scene()?;
    file.still((64, 36), 70).map(|_| ())
}

impl Backdrop for Engine {
    fn resize(&self, width: usize, height: usize) {
        let inner = &mut *self.inner.borrow_mut();
        inner.painter.resize(width, height);
        if inner.size != (width, height) {
            inner.size = (width, height);
            if let Picture::Video { video, .. } = &mut inner.picture {
                video.resize_framed(width.max(1), height.max(1), inner.framing);
            }
            self.build(inner);
        }
    }

    fn compose(&self, pixels: &mut [u32], stride: usize, rect: Rect) {
        let inner = &mut *self.inner.borrow_mut();
        inner
            .painter
            .compose(inner.picture.source(), pixels, stride, rect);
    }

    fn step(&self, present: &mut dyn FnMut(&[u32], usize, Rect)) {
        let inner = &mut *self.inner.borrow_mut();
        // Se suelta al acabar: medio MB que no hace falta tener en reposo.
        let mut line = Vec::new();
        inner.painter.frame(
            inner.picture.source(),
            self.fps.get(),
            &mut line,
            &mut |pixels, stride, x, y, w, h| present(pixels, stride, (x, y, w, h)),
        );
        if let Picture::Video { video, .. } = &mut inner.picture {
            video.fresh = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{bucle, escena};
    use super::*;

    fn open(data: Vec<u8>) -> Engine {
        Engine::open(Source::Built(data.leak()), 70, || {}).unwrap()
    }

    /// Pinta la ventana entera, con una interfaz toda transparente.
    fn whole(e: &Engine, w: usize, h: usize) -> Vec<u32> {
        e.resize(w, h);
        e.wait();
        let mut px = vec![0; w * h];
        e.compose(&mut px, w, (0, 0, w, h));
        px
    }

    #[test]
    fn a_scene_moves_at_any_size() {
        let e = open(escena::tests::sample(100, 64, 200));
        assert_eq!(e.top_fps(), 60);
        assert!(e.set_moving(true));
        for (w, h) in [(130, 40), (64, 16), (700, 90)] {
            let before = whole(&e, w, h)[0];
            assert!(before & 0xff > 20, "{w}: {before:x}");
            let mut seen = 0;
            for i in 1..5 {
                e.advance(0.25 + f64::from(i) / 60.).unwrap();
                e.step(&mut |px, stride, (x, _, _, _)| {
                    assert_eq!(stride, w);
                    seen = px[x];
                });
            }
            // A un cuarto de vuelta la luz está en lo más alto.
            assert!(seen & 0xff > before & 0xff, "{w}: {seen:x} {before:x}");
            e.advance(0.).unwrap();
        }
        // En pausa no guarda la interfaz ni pinta pasos.
        assert!(!e.set_moving(false));
        e.step(&mut |_, _, _| panic!("en pausa"));
    }

    #[test]
    fn changing_the_darkness_keeps_the_old_picture_meanwhile() {
        let e = open(escena::tests::sample(100, 64, 250));
        let light = whole(&e, 80, 40)[5] & 0xff;
        e.set_dim(90).unwrap();
        let mut px = vec![0; 80 * 40];
        e.compose(&mut px, 80, (0, 0, 80, 40));
        assert_eq!(px[5] & 0xff, light);
        e.wait();
        let dark = whole(&e, 80, 40)[5] & 0xff;
        assert!(dark > 5 && dark < light / 2, "{dark} {light}");
    }

    #[test]
    fn a_video_paints_only_when_its_frame_changes() {
        let e = open(bucle::tests::sample(16, 8, &[20, 220]));
        e.set_moving(true);
        whole(&e, 128, 32);
        let paints = |time: f64| {
            e.advance(time).unwrap();
            let mut n = 0;
            e.step(&mut |_, _, _| n += 1);
            n
        };
        paints(0.);
        assert_eq!(paints(0.01), 0);
        assert!(paints(1.02 / f64::from(e.top_fps())) > 0);
        assert!(e.first_byte() > 150);
        e.set_dim(95).unwrap();
        assert!(e.first_byte() > 150);
    }

    #[test]
    fn a_still_never_moves_and_broken_files_are_refused() {
        let mut still = Vec::new();
        escena::write_still(&mut still, &image::RgbImage::new(90, 40)).unwrap();
        let e = open(still.clone());
        assert_eq!(e.top_fps(), 0);
        check(Source::Built(still.clone().leak())).unwrap();
        // Con la última tira rota la cabecera es buena, pero no entra.
        let n = still.len();
        still[n - 300..].fill(0);
        assert!(check(Source::Built(still.leak())).is_err());
        assert!(check(Source::Built(b"DCBUCLE1")).is_err());
        assert!(check(Source::Built(b"nada")).is_err());
    }
}
