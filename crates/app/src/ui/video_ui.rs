//! Vídeo de la llamada en la ventana: el diálogo de «Compartir pantalla»
//! (una ventana o una pantalla en tarjetas, la calidad y el audio), la
//! tarjeta del directo y el vídeo enfocado a pantalla completa.
//!
//! La calidad y el audio viven en `video_quality` (guardados en
//! `video.ini`). Lo que se toca en el diálogo queda en [`Open`] hasta
//! confirmarlo, así cancelar no cambia una emisión en marcha; las fotos, los
//! iconos y las miniaturas se crean al abrirlo y se sueltan al cerrarlo. La
//! lista es propia: el selector de Windows no se abre en algunos equipos
//! (`CapturePicker` sin registrar).

use dl_core::idioma::{self, Idioma};
use std::cell::RefCell;

use slint::Image;

use super::*;
use crate::video_quality::{self, Quality, Resolution, Source};
use crate::{ShareCard, ShareOps};

/// El diálogo abierto: lo que hay detrás de cada tarjeta y lo elegido.
struct Open {
    programs: Vec<(isize, u32, String)>,
    effects: video_quality::effects::Effects,
    sources: Vec<(Source, String)>,
    /// La pantalla principal en `sources`.
    primary: usize,
    pick: Option<usize>,
    quality: Quality,
    #[cfg(windows)]
    previews: video_quality::previews::Previews,
}

thread_local! {
    static LAST_ZOOM: std::cell::Cell<u8> = const { std::cell::Cell::new(20) };
    static OPEN: RefCell<Option<Open>> = const { RefCell::new(None) };
    /// La vista previa de una ventana que se emite, dibujada por Windows.
    #[cfg(windows)]
    static SELF_VIEW: RefCell<Option<(Source, video_quality::previews::Previews)>> =
        const { RefCell::new(None) };
    // Una tarjeta puede desaparecer al plegar la llamada o cambiar de canal.
    #[cfg(windows)]
    static VIEW_EXPIRY: Timer = Timer::default();
    /// Lo que muestra la tarjeta: nombre y calidad.
    static BAR: RefCell<Option<(String, Quality, Idioma)>> = const { RefCell::new(None) };
}

/// La tarjeta marcada en una pestaña: lo elegido antes si está en ella; si
/// no, la pantalla principal o, entre ventanas, ninguna. Lo marcado siempre
/// está a la vista: nunca se comparte algo de la otra pestaña.
fn marked(all: &[Source], chosen: Option<Source>, primary: usize, screens: bool) -> Option<usize> {
    let of_tab = |s: &Source| matches!(s, Source::Screen(..)) == screens;
    chosen
        .filter(of_tab)
        .and_then(|c| all.iter().position(|s| *s == c))
        .or_else(|| {
            screens
                .then_some(primary)
                .filter(|&i| all.get(i).is_some_and(of_tab))
        })
}

/// «brave · Título» → (programa como se lee, título).
fn split_name(name: &str) -> (String, &str) {
    let (exe, title) = name.split_once(" · ").unwrap_or((name, ""));
    let known = match exe.to_lowercase().as_str() {
        "chrome" => t!("Google Chrome"),
        "msedge" => t!("Microsoft Edge"),
        "applicationframehost" => t!("App de Windows"),
        "explorer" => t!("Explorador de archivos"),
        _ => "",
    };
    if !known.is_empty() {
        return (known.into(), title);
    }
    let mut chars = exe.chars();
    let program = chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default();
    (program, title)
}

/// Qué se oirá con el audio encendido.
fn audio_note(source: Source, name: &str) -> String {
    if matches!(source, Source::Screen(..)) {
        return t!("Todo lo que suene en el PC, menos DisCol: así la llamada no hace eco.").into();
    }
    let (program, _) = split_name(name);
    if video_quality::is_browser(name) {
        tf!(
            "El sonido de {} entero, con todas sus pestañas: un navegador no deja \
             separarlas.",
            program
        )
    } else {
        tf!("Solo el sonido de {}.", program)
    }
}

/// Lo que se lee en la tarjeta: el título de la ventana o la pantalla.
fn live_title(source: Option<Source>, name: &str) -> String {
    match source {
        Some(Source::Window { .. }) => {
            let (program, title) = split_name(name);
            format!("{program} · {title}")
        }
        _ => name.to_owned(),
    }
}

#[cfg(windows)]
fn icon_of(source: Source) -> Option<Image> {
    use video_quality::previews;
    let Source::Window { hwnd, .. } = source else {
        return None;
    };
    let side = previews::ICON as u32;
    let rgba = previews::icon(hwnd)?;
    Some(Image::from_rgba8(
        slint::SharedPixelBuffer::clone_from_slice(&rgba, side, side),
    ))
}

#[cfg(not(windows))]
fn icon_of(_: Source) -> Option<Image> {
    None
}

/// Foto de 320 px de ancho de una pantalla.
#[cfg(windows)]
fn picture_of(s: &video_quality::Screen) -> Image {
    let (_, _, w, h) = s.rect;
    if w <= 0 || h <= 0 {
        return Image::default();
    }
    let (pw, ph) = if w * 9 >= h * 16 {
        (320, (320 * h / w).max(1))
    } else {
        ((180 * w / h).max(1), 180)
    };
    video_quality::previews::screen(s.rect, pw, ph).map_or_else(Image::default, |rgb| {
        Image::from_rgb8(slint::SharedPixelBuffer::clone_from_slice(
            &rgb, pw as u32, ph as u32,
        ))
    })
}

#[cfg(not(windows))]
fn picture_of(_: &video_quality::Screen) -> Image {
    Image::default()
}

pub(super) fn connect(ctrl: &Rc<Controller>) {
    BAR.set(None);
    #[cfg(windows)]
    ctrl.drop_self_view();
    let g = ctrl.window.global::<ShareOps>();
    g.set_adaptive(video_quality::adaptive());
    g.on_set_adaptive(video_quality::set_adaptive);
    g.set_codec(i32::from(video_quality::codec()));
    g.on_pick_codec(video_quality::set_codec);
    g.set_audio(video_quality::audio_on());
    g.set_hq_audio(video_quality::hq_audio());
    g.set_volume(i32::from(video_quality::volume()));
    let weak = Rc::downgrade(ctrl);
    let with = move |f: &dyn Fn(&Controller)| {
        if let Some(c) = weak.upgrade() {
            f(&c);
        }
    };
    let cb = with.clone();
    g.on_mask(move |index| cb(&|c| c.share_masks(Some(index))));
    let cb = with.clone();
    g.on_magnify(move |zoom, follow, instant| cb(&|c| c.magnify(zoom as u8, follow, instant)));
    let cb = with.clone();
    g.on_toggle_zoom(move |instant| {
        cb(&|c| {
            let g = c.window.global::<ShareOps>();
            let zoom = if g.get_zoom() > 10 {
                10
            } else {
                LAST_ZOOM.get()
            };
            c.magnify(zoom, g.get_follow(), instant);
        })
    });
    let cb = with.clone();
    g.on_toggle_hq(move || {
        cb(&|c| {
            let on = !video_quality::hq_audio();
            video_quality::set_hq_audio(on);
            c.window.global::<ShareOps>().set_hq_audio(on);
        });
    });
    let cb = with.clone();
    g.on_toggle_pause(move || {
        cb(&|c| {
            if c.video.borrow().screen {
                let paused = !video_quality::paused();
                video_quality::set_paused(paused);
                c.window.global::<ShareOps>().set_paused(paused);
                if paused {
                    c.window.global::<ShareOps>().set_sending(false);
                    c.drop_self_view();
                }
            }
        });
    });
    let cb = with.clone();
    g.on_set_tab(move |tab| cb(&|c| c.share_tab(tab)));
    let cb = with.clone();
    g.on_set_audio(move |on, volume| {
        cb(&|c| {
            video_quality::set_audio(on, volume.clamp(0, 200) as u8);
            let g = c.window.global::<ShareOps>();
            g.set_audio(on);
            g.set_volume(volume);
        });
    });
    let cb = with.clone();
    g.on_self_view_closed(move || cb(&|c| c.drop_self_view()));
    g.on_audio_done(video_quality::store);
    let cb = with.clone();
    g.on_change(move || cb(&|c| c.open_share_dialog()));
    let cb = with.clone();
    g.on_stop(move || {
        cb(&|c| {
            if c.video.borrow().screen {
                c.toggle_share(ShareTarget::Screen);
            }
        });
    });
    #[cfg(windows)]
    let cb = with.clone();
    #[cfg(windows)]
    g.on_place_self(move |x, y, w, h, free| cb(&|c| c.place_self_view([x, y, w, h], free)));
    #[cfg(windows)]
    g.on_place(move |x, y, w, h, step_x, step_y, top, bottom| {
        with(&|c| {
            let scale = c.scale();
            let px = |l: f32| (l * scale).round() as i32;
            let grid = video_quality::previews::Grid {
                x: px(x),
                y: px(y),
                width: px(w),
                height: px(h),
                step_x: px(step_x),
                step_y: px(step_y),
                columns: 3,
                top: px(top),
                bottom: px(bottom),
            };
            let g = c.window.global::<ShareOps>();
            let windows = g.get_tab() == 0 && !g.get_protected_view();
            OPEN.with_borrow_mut(|o| {
                if let Some(o) = o {
                    o.previews.show(windows.then_some(grid));
                }
            });
        });
    });
}

fn toggle_rule<T: PartialEq>(rules: &mut Vec<T>, value: T) {
    if let Some(i) = rules.iter().position(|v| *v == value) {
        rules.swap_remove(i);
    } else {
        rules.push(value);
    }
}

#[test]
fn same_program_is_one_rule() {
    let mut rules = Vec::new();
    toggle_rule(&mut rules, "uno.exe");
    toggle_rule(&mut rules, "dos.exe");
    toggle_rule(&mut rules, "uno.exe");
    assert_eq!(rules, ["dos.exe"]);
}

impl Controller {
    fn magnify(&self, zoom: u8, follow: bool, instant: bool) {
        if !matches!(zoom, 10 | 15..=40) {
            return;
        }
        if zoom > 10 {
            LAST_ZOOM.set(zoom);
        }
        let g = self.window.global::<ShareOps>();
        g.set_zoom(i32::from(zoom));
        g.set_follow(follow);
        let set = |s: &mut video_quality::effects::Effects| {
            s.zoom = zoom;
            s.follow = follow;
            s.instant = instant;
        };
        OPEN.with_borrow_mut(|o| {
            if let Some(o) = o {
                set(&mut o.effects)
            }
        });
        if self.video.borrow().screen {
            self.drop_self_view();
            video_quality::EFFECTS.send_modify(set);
        }
    }

    fn share_masks(&self, index: Option<i32>) {
        let g = self.window.global::<ShareOps>();
        let apps = g.get_tab() == 3;
        OPEN.with_borrow_mut(|o| {
            let Some(o) = o else {
                return;
            };
            let s = &mut o.effects;
            if let Some(index) = index
                && !g.get_changing()
            {
                if index == -1 {
                    s.windows.clear();
                    s.apps.clear();
                } else if let Some((hwnd, pid, exe)) = o.programs.get(index as usize) {
                    if apps {
                        toggle_rule(&mut s.apps, exe.clone());
                    } else {
                        toggle_rule(&mut s.windows, (*hwnd, *pid));
                    }
                }
            }
            #[cfg(windows)]
            if s.private() || g.get_tab() != 0 {
                o.previews.show(None);
            }
            let flags: Vec<bool> = o
                .programs
                .iter()
                .map(|(hwnd, pid, exe)| {
                    if apps {
                        s.apps.contains(exe)
                    } else {
                        s.windows.contains(&(*hwnd, *pid))
                    }
                })
                .collect();
            g.set_marked(ModelRc::new(VecModel::from(flags)));
            g.set_protected_view(s.private());
        });
    }

    /// «Compartir pantalla», y «Cambiar» con una emisión en marcha.
    pub(super) fn open_share_dialog(&self) {
        self.close_share_dialog();
        let mut effects = video_quality::EFFECTS.borrow().clone();
        effects.instant = self.window.global::<crate::Theme>().get_reduce_motion();
        let screens = video_quality::screens();
        let windows = video_quality::windows();
        let programs = windows
            .iter()
            .map(|w| (w.hwnd, w.pid, w.exe.clone()))
            .collect();
        let primary = screens.iter().position(|s| s.primary).unwrap_or(0);
        let screen_cards: Vec<ShareCard> = screens
            .iter()
            .map(|s| {
                let (title, detail) = s.label.split_once(" · ").unwrap_or((&s.label, ""));
                ShareCard {
                    title: title.into(),
                    detail: detail.into(),
                    picture: if effects.private() {
                        Image::default()
                    } else {
                        picture_of(s)
                    },
                    ..ShareCard::default()
                }
            })
            .collect();
        let window_cards: Vec<ShareCard> = windows
            .iter()
            .map(|w| {
                let (program, title) = split_name(&w.label);
                let icon = icon_of(Source::Window {
                    hwnd: w.hwnd,
                    pid: w.pid,
                });
                ShareCard {
                    title: title.into(),
                    detail: program.into(),
                    has_icon: icon.is_some(),
                    icon: icon.unwrap_or_default(),
                    ..ShareCard::default()
                }
            })
            .collect();
        let labels: Vec<SharedString> = screens
            .iter()
            .map(|s| &s.label)
            .chain(windows.iter().map(|w| &w.label))
            .map(|l| l.as_str().into())
            .collect();
        #[cfg(windows)]
        let previews = video_quality::previews::Previews::new(
            crate::system::native_hwnd(self.window.window()).unwrap_or(0),
            windows.iter().map(|w| w.hwnd),
        );
        let count = screens.len();
        let sources: Vec<(Source, String)> = screens
            .into_iter()
            .map(|s| (Source::Screen(s.at.0, s.at.1), s.label))
            .chain(windows.into_iter().map(|w| {
                let source = Source::Window {
                    hwnd: w.hwnd,
                    pid: w.pid,
                };
                (source, w.label)
            }))
            .collect();
        let quality = video_quality::chosen();
        let ops = self.window.global::<ShareOps>();
        ops.set_zoom(effects.zoom.into());
        ops.set_follow(effects.follow);
        OPEN.set(Some(Open {
            programs,
            effects,
            sources,
            primary,
            pick: None,
            quality,
            #[cfg(windows)]
            previews,
        }));

        let w = &self.window;
        w.set_share_screens(count as i32);
        w.set_share_sources(ModelRc::new(VecModel::from(labels)));
        let g = w.global::<ShareOps>();
        // Compartir una ventana es lo normal; una pantalla, si fue lo último
        // o si no hay ninguna ventana.
        let on_screen = video_quality::source().is_some_and(|s| matches!(s, Source::Screen(..)));
        let tab = i32::from(window_cards.is_empty() || on_screen);
        g.set_screens(ModelRc::new(VecModel::from(screen_cards)));
        g.set_windows(ModelRc::new(VecModel::from(window_cards)));
        g.set_changing(self.video.borrow().screen);
        g.set_audio(video_quality::audio_on());
        g.set_volume(i32::from(video_quality::volume()));
        self.share_tab(tab);
        g.set_economy(quality.economy);
        g.set_mode(quality.mode as i32);
        self.show_share_choice(quality);
        w.set_share_dialog_open(true);
    }

    /// Cambia de pestaña y marca lo que toca en ella.
    fn share_tab(&self, tab: i32) {
        let pick = OPEN.with_borrow_mut(|o| {
            let o = o.as_mut()?;
            o.pick = None;
            if tab >= 2 {
                return None;
            }
            let all: Vec<Source> = o.sources.iter().map(|s| s.0).collect();
            marked(&all, video_quality::source(), o.primary, tab == 1)
        });
        let g = self.window.global::<ShareOps>();
        g.set_tab(tab);
        self.share_masks(None);
        g.set_audio_note(t!("Solo el sonido del programa que elijas.").into());
        self.window.set_share_source(-1);
        if let Some(pick) = pick {
            self.share_pick_source(pick as i32);
        }
    }

    fn show_share_choice(&self, mut q: Quality) {
        q.economy = self.window.global::<ShareOps>().get_economy();
        q.mode =
            video_quality::Mode::from_index(self.window.global::<crate::ShareOps>().get_mode());
        OPEN.with_borrow_mut(|o| {
            if let Some(o) = o {
                o.quality = q;
            }
        });
        let premium = video_quality::premium();
        let w = &self.window;
        w.set_share_quality(i32::from(q.res.index()));
        w.set_share_fps(i32::from(q.fps_index()));
        w.set_share_max_quality(i32::from(premium.max_res().index()));
        w.set_share_notice(video_quality::notice(q, premium).unwrap_or_default().into());
    }

    fn picked_quality(&self) -> Quality {
        OPEN.with_borrow(|o| o.as_ref().map(|o| o.quality))
            .unwrap_or_else(video_quality::chosen)
    }

    pub(super) fn share_pick(&self, index: i32) {
        let res = Resolution::from_index(index);
        self.show_share_choice(self.picked_quality().with_res(res));
    }

    pub(super) fn share_pick_fps(&self, index: i32) {
        self.show_share_choice(self.picked_quality().with_fps_index(index));
    }

    pub(super) fn share_pick_source(&self, index: i32) {
        let note = OPEN.with_borrow_mut(|o| {
            let o = o.as_mut()?;
            let at = usize::try_from(index).ok()?;
            let (source, name) = o.sources.get(at)?;
            o.pick = Some(at);
            Some(audio_note(*source, name))
        });
        if let Some(note) = note {
            self.window.set_share_source(index);
            self.window
                .global::<ShareOps>()
                .set_audio_note(note.as_str().into());
        }
    }

    /// «Compartir», o «Cambiar» sin cortar lo que ya se emite.
    pub(super) fn share_confirm(&self) {
        let chosen = OPEN.with_borrow(|o| {
            let o = o.as_ref()?;
            let (source, name) = o.sources.get(o.pick?)?;
            Some((*source, name.clone(), o.quality, o.effects.clone()))
        });
        self.close_share_dialog();
        let Some((source, name, quality, effects)) = chosen else {
            return;
        };
        self.drop_self_view();
        #[cfg(windows)]
        if let Ok(mut slot) = video_quality::PROTECTED_PREVIEW.lock() {
            *slot = None;
        }
        video_quality::EFFECTS.send_replace(effects);
        video_quality::set_source(Some(source));
        video_quality::set_name(name);
        video_quality::choose(quality);
        if self.video.borrow().screen {
            video_quality::apply_live();
            self.refresh_share_bar();
        } else {
            self.start_share(ShareTarget::Screen);
        }
    }

    pub(super) fn close_share_dialog(&self) {
        let w = &self.window;
        w.set_share_dialog_open(false);
        w.set_share_notice(SharedString::default());
        w.set_share_sources(ModelRc::default());
        let g = w.global::<ShareOps>();
        g.set_marked(ModelRc::default());
        g.set_screens(ModelRc::default());
        g.set_windows(ModelRc::default());
        OPEN.set(None);
    }

    /// Lo que se emite, en la tarjeta (cuatro veces por segundo mientras está
    /// abierta). Una ventana la dibuja Windows y no ocupa memoria nuestra;
    /// de una pantalla se guarda solo la última foto pequeña.
    #[cfg(windows)]
    fn place_self_view(&self, at: [f32; 4], free: bool) {
        use video_quality::previews;
        let g = self.window.global::<ShareOps>();
        if !free
            || !self.visible.get()
            || self.window.window().is_minimized()
            || self.window.get_covered()
        {
            self.drop_self_view();
            return;
        }
        // DWM no pertenece al árbol de Slint. Si dejan de llegar posiciones,
        // retirar también la miniatura nativa y la última foto de pantalla.
        let generation = self.generation;
        VIEW_EXPIRY.with(|timer| {
            if timer.running() {
                timer.restart();
                return;
            }
            timer.start(
                TimerMode::SingleShot,
                Duration::from_millis(550),
                move || {
                    SELF_VIEW.set(None);
                    if let Some(c) = current().filter(|c| c.generation == generation) {
                        c.window
                            .global::<ShareOps>()
                            .set_live_picture(Image::default());
                    }
                },
            );
        });
        let protected = {
            let s = video_quality::EFFECTS.borrow();
            s.private() || s.zoom > 10
        };
        if protected {
            SELF_VIEW.set(None);
            g.set_live_window(false);
            if let Ok(slot) = video_quality::PROTECTED_PREVIEW.lock()
                && let Some(rgb) = slot.as_ref()
            {
                g.set_live_picture(Image::from_rgb8(
                    slint::SharedPixelBuffer::clone_from_slice(rgb, 320, 180),
                ));
            }
            return;
        }
        match video_quality::source() {
            Some(source @ Source::Window { hwnd, .. }) => {
                let [x, y, width, height] = at.map(|l| (l * self.scale()).round() as i32);
                let grid = previews::Grid {
                    x,
                    y,
                    width,
                    height,
                    step_x: 0,
                    step_y: 0,
                    columns: 1,
                    top: y,
                    bottom: y + height,
                };
                g.set_live_window(true);
                SELF_VIEW.with_borrow_mut(|v| {
                    if v.as_ref().is_none_or(|(s, _)| *s != source) {
                        let owner = crate::system::native_hwnd(self.window.window()).unwrap_or(0);
                        *v = Some((
                            source,
                            previews::Previews::new(owner, std::iter::once(hwnd)),
                        ));
                    }
                    if let Some((_, p)) = v {
                        p.show(Some(grid));
                    }
                });
            }
            Some(Source::Screen(x, y)) => {
                SELF_VIEW.set(None);
                g.set_live_window(false);
                let screens = video_quality::screens();
                if let Some(s) = screens.iter().find(|s| s.at == (x, y)) {
                    g.set_live_picture(picture_of(s));
                }
            }
            _ => {}
        }
    }

    /// Plegada o sin emisión: nada en memoria.
    fn drop_self_view(&self) {
        #[cfg(windows)]
        {
            VIEW_EXPIRY.with(Timer::stop);
            SELF_VIEW.set(None);
        }
        self.window
            .global::<ShareOps>()
            .set_live_picture(Image::default());
    }

    /// La tarjeta del directo, al día con lo que se emite.
    pub(super) fn refresh_share_bar(&self) {
        let live = self.video.borrow().screen;
        let shown = live.then(|| {
            (
                video_quality::name(),
                video_quality::chosen(),
                idioma::actual(),
            )
        });
        if BAR.with_borrow(|b| *b == shown) {
            return;
        }
        let g = self.window.global::<ShareOps>();
        let source = video_quality::source();
        let icon = source.filter(|_| live).and_then(icon_of);
        g.set_live_has_icon(icon.is_some());
        g.set_live_icon(icon.unwrap_or_default());
        if let Some((name, quality, _)) = &shown {
            g.set_live_title(live_title(source, name).into());
            let q = quality.effective();
            g.set_live_quality(tf!("Hasta {}p · {} fps", q.height, q.fps).into());
        }
        g.set_live(live);
        if !live {
            #[cfg(windows)]
            if let Ok(mut slot) = video_quality::PROTECTED_PREVIEW.lock() {
                *slot = None;
            }
            video_quality::set_paused(false);
            g.set_paused(false);
            g.set_sending(false);
            g.set_network_reduced(false);
            self.drop_self_view();
        }
        BAR.set(shown);
    }

    /// El vídeo enfocado ocupa la ventana, y la ventana la pantalla.
    pub(super) fn set_video_full(&self, on: bool) {
        let on = on && self.video.borrow().focus.is_some();
        if self.window.get_video_full() == on {
            return;
        }
        self.window.set_video_full(on);
        self.window.window().set_fullscreen(on);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_tab_marks_only_its_own() {
        let window = Source::Window { hwnd: 5, pid: 6 };
        let all = [Source::Screen(-960, 540), Source::Screen(1280, 720), window];
        assert_eq!(marked(&all, None, 1, true), Some(1));
        assert_eq!(marked(&all, Some(all[0]), 1, true), Some(0));
        assert_eq!(marked(&all, Some(window), 1, true), Some(1));
        assert_eq!(marked(&all, Some(window), 1, false), Some(2));
        // Nada elegido aún, o cerrada, o el mismo HWND ya de otro proceso:
        // ninguna ventana, y «Compartir» espera.
        assert_eq!(marked(&all, Some(all[0]), 1, false), None);
        let reused = Source::Window { hwnd: 5, pid: 7 };
        assert_eq!(marked(&all, Some(reused), 1, false), None);
        // Sin pantallas no hay principal.
        assert_eq!(marked(&all[2..], None, 0, true), None);
    }

    #[test]
    fn names_and_sound_of_what_is_shared() {
        assert_eq!(
            split_name("brave · HBO · Max"),
            ("Brave".into(), "HBO · Max")
        );
        assert_eq!(split_name("msedge · x").0, "Microsoft Edge");
        assert_eq!(split_name(""), (String::new(), ""));
        let window = Source::Window { hwnd: 1, pid: 2 };
        assert!(audio_note(window, "brave · x").contains("todas sus pestañas"));
        assert_eq!(audio_note(window, "vlc · x"), "Solo el sonido de Vlc.");
        let screen = Source::Screen(0, 0);
        assert!(audio_note(screen, "Pantalla 1 · 1 × 1").contains("menos DisCol"));
        assert_eq!(live_title(Some(window), "vlc · a"), "Vlc · a");
        assert_eq!(live_title(Some(screen), "Pantalla 1"), "Pantalla 1");
    }
}
