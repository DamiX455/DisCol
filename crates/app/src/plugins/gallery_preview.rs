//! Una única vista temporal. El decodificador espera a que Slint consuma
//! cada imagen antes de preparar la siguiente.
use super::{AppWindow, Cell, ComponentHandle, Duration, Gallery, INDEX, Pixels, Variant};
use crate::animated_bg::{bucle, escena};
use dl_pixels::tiles::{Block, Source, TH, TW};
use dl_pixels::video::Video;
use slint::{SharedPixelBuffer, Timer, TimerMode, Weak};
use std::io;
use tokio::sync::oneshot;

const W: usize = 144;
const H: usize = 81;
const PREF: &str = "galeria-vistas.ini";
thread_local! {
    static WAIT: Timer = Timer::default();
    static CANCEL: Cell<Option<oneshot::Sender<()>>> = const { Cell::new(None) };
    static CURRENT: Cell<(i32,u64)> = const { Cell::new((0,0)) };
}

pub(super) fn stop(w: &AppWindow) {
    WAIT.with(Timer::stop);
    CANCEL.set(None);
    CURRENT.set((0, CURRENT.get().1.wrapping_add(1)));
    let g = w.global::<Gallery>();
    g.set_playing(0);
    g.set_frame(Default::default());
}

pub(super) fn connect(w: &AppWindow) {
    let g = w.global::<Gallery>();
    g.set_animate_previews(crate::prefs::read(PREF).as_deref() != Some("0"));
    let weak = w.as_weak();
    g.on_enable_previews(move |enabled| {
        if let Some(w) = weak.upgrade() {
            if !enabled {
                stop(&w);
            }
            w.global::<Gallery>().set_animate_previews(enabled);
            crate::prefs::save(PREF, if enabled { "1" } else { "0" });
        }
    });
    let weak = w.as_weak();
    g.on_hover(move |id, over| {
        let Some(w) = weak.upgrade() else { return };
        // Al pasar de A a B, la salida de A puede llegar después de la entrada de B.
        if !over && CURRENT.get().0 != id {
            return;
        }
        stop(&w);
        if !over || !visible(&w) {
            return;
        }
        let Some(v) = INDEX.with_borrow(|c| {
            let entry = c.as_ref()?.fondos.iter().find(|e| i32::from(e.id) == id)?;
            Some(entry.variantes[0].clone())
        }) else {
            return;
        };
        let key = (id, CURRENT.get().1);
        CURRENT.set(key);
        let weak = w.as_weak();
        WAIT.with(|timer| {
            timer.start(
                TimerMode::SingleShot,
                Duration::from_millis(260),
                move || {
                    if CURRENT.get() == key && weak.upgrade().is_some_and(|w| visible(&w)) {
                        start(weak.clone(), key, v.clone());
                    }
                },
            )
        });
    });
}

fn visible(w: &AppWindow) -> bool {
    let g = w.global::<Gallery>();
    let theme = w.global::<crate::Theme>();
    w.window().is_visible()
        && !w.window().is_minimized()
        && g.get_animate_previews()
        && !g.get_busy()
        && !theme.get_reduce_motion()
        && !theme.get_low_power()
}

fn start(weak: Weak<AppWindow>, key: (i32, u64), v: Variant) {
    let (tx, rx) = oneshot::channel();
    let thread = std::thread::Builder::new()
        .name("vista-fondo".into())
        .spawn(move || {
            if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                rt.block_on(async {
                    tokio::select! {
                        biased;
                        _ = rx => (),
                        _ = play(&weak, key, v) => (),
                    }
                });
            }
            let _ = weak.upgrade_in_event_loop(move |w| {
                if CURRENT.get() == key {
                    stop(&w);
                }
            });
        });
    if thread.is_ok() {
        CANCEL.set(Some(tx));
    }
}

async fn play(weak: &Weak<AppWindow>, key: (i32, u64), v: Variant) -> Option<()> {
    let (file, _temporary) = super::transfer(&super::client().ok()?, key.0 as u8, &v, key.1, true)
        .await
        .ok()?;
    let mut render = open(bucle::Source::File(file)).ok()?;
    let start = std::time::Instant::now();
    let mut ticks = tokio::time::interval(Duration::from_secs_f64(1. / 15.));
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        ticks.tick().await;
        let frame = render(start.elapsed().as_secs_f64()).ok()?;
        let (tx, rx) = oneshot::channel();
        weak.upgrade_in_event_loop(move |w| {
            if CURRENT.get() == key && visible(&w) {
                let g = w.global::<Gallery>();
                g.set_frame(frame.image());
                g.set_playing(key.0);
                let _ = tx.send(());
            }
        })
        .ok()?;
        rx.await.ok()?;
    }
}

type Render = Box<dyn FnMut(f64) -> io::Result<Pixels>>;
fn open(source: bucle::Source) -> io::Result<Render> {
    if &source.magic()? == bucle::MAGIC {
        let mut clip = bucle::Bucle::open(source)?;
        if clip.fps != 15 || clip.frames() < 2 {
            return Err(bucle::bad());
        }
        let mut video = Video::new((clip.width as usize, clip.height as usize), 0);
        video.resize(W, H);
        Ok(Box::new(move |seconds| {
            let at = (seconds * 15.) as usize % clip.frames();
            clip.frame(at, &mut video.rgb)?;
            Ok(thumbnail(&mut video))
        }))
    } else {
        let file = escena::Escena::open(source)?;
        let mut scene = file.scene()?;
        if !scene.moves() {
            return Err(bucle::bad());
        }
        scene.set_still((W, H), 0, Box::new(file.still((W, H), 0)?));
        Ok(Box::new(move |seconds| {
            scene.set_time(seconds);
            Ok(thumbnail(&mut scene))
        }))
    }
}

fn thumbnail(source: &mut dyn Source) -> Pixels {
    let mut rgb = SharedPixelBuffer::<slint::Rgb8Pixel>::new(W as u32, H as u32);
    let bytes = rgb.make_mut_bytes();
    let mut block = Block::default();
    for row in 0..H.div_ceil(TH) {
        for col in 0..W.div_ceil(TW) {
            source.tile(col, row, &mut block);
            for y in row * TH..((row + 1) * TH).min(H) {
                for x in col * TW..((col + 1) * TW).min(W) {
                    for c in 0..3 {
                        bytes[(y * W + x) * 3 + c] = (block.0[y % TH][c][x % TW] >> 6) as u8;
                    }
                }
            }
        }
    }
    Pixels::Rgb(rgb)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_the_15_fps_video_loops_and_scenes_are_supported() {
        let mut data = bucle::tests::sample(16, 8, &[10, 180]);
        assert!(open(bucle::Source::Built(data.clone().leak())).is_err());
        data[14] = 15;
        let mut render = open(bucle::Source::Built(data.leak())).unwrap();
        let first = render(0.).unwrap();
        assert_ne!(first.as_bytes(), render(0.08).unwrap().as_bytes());
        assert_eq!(first.as_bytes(), render(0.14).unwrap().as_bytes());
        let scene = escena::tests::sample(100, 150, 200);
        let mut render = open(bucle::Source::Built(scene.leak())).unwrap();
        assert_eq!(render(0.5).unwrap().width(), W as u32);
    }
    #[test]
    fn thumbnail_crops_partial_tiles_and_keeps_rgb() {
        let mut video = Video::new((1, 1), 0);
        video.rgb.copy_from_slice(&[8, 64, 127]);
        video.resize(W, H);
        let frame = thumbnail(&mut video);
        assert_eq!((frame.width(), frame.height()), (144, 81));
        assert!(
            frame
                .as_bytes()
                .as_chunks::<3>()
                .0
                .iter()
                .all(|p| *p == [8, 64, 127])
        );
    }
    #[test]
    fn damaged_preview_does_not_start() {
        assert!(open(bucle::Source::Built(b"DCBUCLE1")).is_err());
        assert!(open(bucle::Source::Built(b"DCBUCLE2")).is_err());
    }
}
