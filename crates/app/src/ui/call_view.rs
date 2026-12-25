//! La experiencia de llamada en la ventana: la pantalla de llamada del MD
//! (rejilla, quién habla, quién suena, duración y controles), el aviso de
//! «Llamada en curso» con «Unirse» en el MD y su fila, y la ventana
//! flotante siempre encima cuando DisCol no tiene el foco.
//!
//! Memoria: el modelo de la rejilla solo tiene filas durante una llamada;
//! la ventana flotante se crea al mostrarla y se destruye al ocultarla; el
//! reloj de la duración y del medidor solo corre durante una llamada.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use dl_core::model::ChannelKind;
use dl_core::store::Store;
use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};

use super::call_cards::{self, Mode, Prefs};
use super::{
    Controller, Focus, Selection, auto_camera, avatar_tint, call_popout, current, initials, lock,
    panes, show_channel, space, sync_model, user_info, voice_avatar_req,
};
use crate::call::Shortcut;
use crate::call_stats;
use crate::{AudioSettings, CallCard, CallOverlay, CallTile, CallUi, ChannelItem};

/// Espera tras perder el foco antes de sacar la ventana flotante: un clic
/// en el timbre o un menú no la hace parpadear.
const OVERLAY_DELAY: Duration = Duration::from_millis(450);
/// Personas como mucho en la rejilla (Discord: 25 en un grupo).
const MAX_TILES: usize = 25;
/// Cada cuánto crece o encoge el aro de quien habla.
const LEVEL_EVERY: Duration = Duration::from_millis(100);
/// Los deslizadores cambian en cada paso: se guarda cuando paran.
const SAVE_AFTER: Duration = Duration::from_millis(600);

// ------------------------------------------------------------ lógica pura

/// «0:07», «12:34», «1:02:03».
pub fn format_duration(d: Duration) -> String {
    let s = d.as_secs();
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Quién suena todavía: los llamados que aún no están dentro, sin repetir.
pub fn pending_users(ringing: &[u64], present: &[u64]) -> Vec<u64> {
    let mut out: Vec<u64> = Vec::new();
    for &u in ringing {
        if !present.contains(&u) && !out.contains(&u) {
            out.push(u);
        }
    }
    out
}

/// Línea de la ventana flotante: quién habla ahora (`None`: nadie).
pub fn speaker_line(names: &[String]) -> Option<String> {
    match names {
        [] => None,
        [one] => Some(one.clone()),
        [a, b] => Some(tf!("{} y {}", a, b)),
        [a, rest @ ..] => Some(tf!("{} y {} más", a, rest.len())),
    }
}

/// Aviso del MD abierto con una llamada en la que no estamos.
pub fn banner_text(people: usize) -> String {
    match people {
        0 => String::new(),
        1 => t!("Llamada en curso · 1 persona dentro").into(),
        n => tf!("Llamada en curso · {} personas dentro", n),
    }
}

/// La ventana flotante se ve si estamos en una llamada, está activada y la
/// ventana principal no se ve o no tiene el foco.
pub fn overlay_wanted(
    in_call: bool,
    enabled: bool,
    main_visible: bool,
    main_focused: bool,
) -> bool {
    in_call && enabled && !(main_visible && main_focused)
}

// ------------------------------------------------------------ preferencias

fn prefs_path() -> Option<PathBuf> {
    // Ni las pruebas ni la app falsa tocan lo guardado de verdad.
    if cfg!(test) || crate::prefs::is_volatile() {
        return None;
    }
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(
        PathBuf::from(base)
            .join("DiscordLigero")
            .join("llamada.ini"),
    )
}

fn load_prefs() -> Prefs {
    prefs_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|s| Prefs::parse(&s))
        .unwrap_or_default()
}

fn store_prefs(prefs: &Prefs) {
    let Some(path) = prefs_path() else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let old = std::fs::read_to_string(&path).unwrap_or_default();
    if std::fs::write(&path, prefs.text(&old)).is_err() {
        eprintln!("ui: no se pudieron guardar las preferencias de la llamada");
    }
}

fn prefs<T>(f: impl FnOnce(&mut Prefs) -> T) -> T {
    VIEW.with_borrow_mut(|v| f(v.prefs.get_or_insert_with(load_prefs)))
}

/// Cambia una preferencia y la guarda cuando deje de cambiar.
fn change<T>(f: impl FnOnce(&mut Prefs) -> T) -> T {
    let out = prefs(f);
    VIEW.with_borrow(|v| {
        v.save_timer.start(TimerMode::SingleShot, SAVE_AFTER, || {
            store_prefs(&prefs(|p| p.clone()))
        });
    });
    out
}

// ------------------------------------------------------------------ estado

/// Una entrada por persona aunque salga y vuelva. Nunca incluye a quien solo suena.
#[derive(Default)]
struct Attendance {
    seen: std::collections::BTreeSet<u64>,
    names: Vec<String>,
    overflow: bool,
}

impl Attendance {
    const LIMIT: usize = 256;

    fn note(&mut self, user: u64, name: impl FnOnce() -> Option<String>) {
        if self.overflow || self.seen.contains(&user) {
            return;
        }
        if self.seen.len() == Self::LIMIT {
            self.overflow = true;
            return;
        }
        self.seen.insert(user);
        if self.names.len() < 4
            && let Some(name) = name()
        {
            self.names.push(name.chars().take(32).collect());
        }
    }

    fn observe(&mut self, store: &Store, ch: u64) {
        self.note(store.me().id, || Some(t!("Tú").into()));
        let guild = store.channel_ref(ch).and_then(|c| c.guild);
        for state in store.voice().in_channel(ch) {
            self.note(state.user, || {
                user_info(store, state.user, guild).map(|n| n.0)
            });
            if self.overflow {
                break;
            }
        }
    }

    fn summary(&self, elapsed: Duration) -> String {
        let time = format_duration(elapsed);
        if self.overflow {
            tf!("Llamada de {} · Más de {} participantes", time, Self::LIMIT)
        } else if self.seen.len() == 1 {
            tf!("Llamada de {} · 1 participante", time)
        } else {
            tf!("Llamada de {} · {} participantes", time, self.seen.len())
        }
    }
}

struct CallView {
    tiles: Rc<VecModel<CallTile>>,
    cards: Rc<VecModel<CallCard>>,
    /// Quién hay en la llamada del MD abierto, si no estamos en ella.
    waiting: Rc<VecModel<CallCard>>,
    /// La situación actual: qué alto se está usando.
    mode: Option<(Mode, bool)>,
    streams: (bool, Option<u64>),
    sound_user: Option<u64>,
    sounds: std::collections::BTreeMap<u64, (u16, bool)>,
    save_timer: Timer,
    /// La llamada en la que estamos y desde cuándo (primer «Conectado»).
    since: Option<(u64, Instant)>,
    attendance: Attendance,
    clock: Timer,
    overlay: Option<CallOverlay>,
    /// Dónde la dejó el usuario (físicos), para la próxima vez.
    overlay_pos: Option<slint::PhysicalPosition>,
    overlay_timer: Timer,
    /// `None` hasta leer el archivo la primera vez.
    prefs: Option<Prefs>,
    /// Apertura de la ventana flotante ya pedida (fuera del evento actual).
    opening: bool,
    /// MD con gente en llamada la última vez (para no rehacer la lista de
    /// MD con cada cambio de quién habla). Acotada por `MAX_CALLS` del núcleo.
    active_dms: Vec<u64>,
    /// El volumen de cada persona que se está dibujando, y la lista donde se
    /// lee el siguiente (para no reservar diez veces por segundo).
    levels: Vec<(u64, u8)>,
    fresh: Vec<(u64, u8)>,
    level_timer: Timer,
}

impl Default for CallView {
    fn default() -> Self {
        Self {
            tiles: Rc::new(VecModel::default()),
            cards: Rc::new(VecModel::default()),
            waiting: Rc::new(VecModel::default()),
            mode: None,
            streams: (false, None),
            sound_user: None,
            sounds: Default::default(),
            save_timer: Timer::default(),
            since: None,
            attendance: Attendance::default(),
            clock: Timer::default(),
            overlay: None,
            overlay_pos: None,
            overlay_timer: Timer::default(),
            prefs: None,
            opening: false,
            active_dms: Vec::new(),
            levels: Vec::new(),
            fresh: Vec::new(),
            level_timer: Timer::default(),
        }
    }
}

thread_local! {
    static VIEW: RefCell<CallView> = RefCell::default();
    /// La próxima ventana es la flotante: sin botón en la barra de tareas.
    pub(super) static TOOL_WINDOW: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn enabled() -> bool {
    prefs(|p| p.overlay || p.game_overlay)
}

/// Gancho de atributos de winit: la ventana flotante no sale en la barra
/// de tareas.
pub(super) fn window_attributes(
    attrs: slint::winit_030::winit::window::WindowAttributes,
) -> slint::winit_030::winit::window::WindowAttributes {
    #[cfg(windows)]
    if TOOL_WINDOW.get() {
        use slint::winit_030::winit::platform::windows::WindowAttributesExtWindows;
        return attrs.with_skip_taskbar(true).with_undecorated_shadow(true);
    }
    #[cfg(windows)]
    {
        use slint::winit_030::winit::platform::windows::WindowAttributesExtWindows;
        // Sin la barra de Windows, la ventana conserva su sombra.
        attrs.with_undecorated_shadow(true)
    }
    #[cfg(not(windows))]
    attrs
}

pub(super) fn connect(ctrl: &Rc<Controller>) {
    VIEW.with_borrow_mut(|v| {
        v.since = None;
        v.attendance = Attendance::default();
        v.clock.stop();
    });
    let w = &ctrl.window;
    w.global::<crate::CallStats>()
        .on_watch_video(call_stats::watch_video);
    show_enabled(ctrl, enabled());
    let generation = ctrl.generation;
    connect_ui(ctrl);
    w.on_join_call(move || {
        if let Some(c) = current().filter(|c| c.generation == generation) {
            let open = c.state.borrow().open;
            if let Some(ch) = open {
                c.join_voice(ch);
            }
        }
    });
    let toggle = move || {
        if let Some(c) = current().filter(|c| c.generation == generation) {
            let on = change(|p| {
                p.overlay = !(p.overlay || p.game_overlay);
                p.game_overlay = false;
                p.overlay
            });
            show_enabled(&c, on);
            check_overlay(&c);
        }
    };
    w.on_toggle_call_overlay(toggle);
    w.global::<AudioSettings>().on_toggle_overlay(toggle);
    w.global::<AudioSettings>().on_toggle_game_overlay(move || {
        if let Some(c) = current().filter(|c| c.generation == generation) {
            change(|p| p.game_overlay = !p.game_overlay);
            close_overlay();
            show_enabled(&c, enabled());
            check_overlay(&c);
        }
    });
}

/// La vista de llamada (`CallUi`): altos, tarjetas, sonido del directo,
/// cámaras y ventana aparte.
fn connect_ui(ctrl: &Controller) {
    let g = ctrl.window.global::<CallUi>();
    VIEW.with_borrow(|v| {
        g.set_cards(ModelRc::from(Rc::clone(&v.cards)));
        g.set_waiting(ModelRc::from(Rc::clone(&v.waiting)));
    });
    let p = prefs(|p| p.clone());
    g.set_strip(p.strip);
    g.set_hide_idle(p.hide_idle);
    crate::cameras::choose(p.camera);
    show_sound(ctrl);
    let generation = ctrl.generation;
    let with = move |f: &dyn Fn(&Controller)| {
        if let Some(c) = current().filter(|c| c.generation == generation) {
            f(&c);
        }
    };
    g.on_columns(call_cards::columns);
    g.on_resized(move |f| {
        with(&|c| {
            if let Some((mode, _)) = VIEW.with_borrow(|v| v.mode) {
                change(|p| p.set_height(mode, f));
                show_height(c);
            }
        });
    });
    g.on_action(move |what| with(&|c| action(c, &what)));
    g.on_open(move |id, stream| {
        with(&|c| {
            if let Ok(user) = id.parse() {
                open_video(c, user, stream);
            }
        });
    });
    g.on_set_stream_volume(move |v| with(&|c| set_stream_volume(c, v)));
    g.on_toggle_stream_silent(move || with(&|c| toggle_stream_silent(c)));
    g.on_load_cameras(move || with(&|c| load_cameras(c)));
    g.on_pick_camera(move |i| with(&|c| pick_camera(c, i)));
}

fn action(ctrl: &Controller, what: &str) {
    let g = ctrl.window.global::<CallUi>();
    let Some((mode, any_video)) = VIEW.with_borrow(|v| v.mode) else {
        return;
    };
    match what {
        "default" => change(|p| {
            p.reset(mode);
            // En un servidor lo de siempre es plegada: doble clic la abre.
            p.unfold(mode, any_video);
        }),
        "fold" => change(|p| p.set_height(mode, 0.0)),
        "unfold" => change(|p| p.unfold(mode, any_video)),
        "big" => change(|p| p.toggle_big(mode)),
        "strip" => g.set_strip(change(|p| {
            p.strip = !p.strip;
            p.strip
        })),
        "idle" => {
            g.set_hide_idle(change(|p| {
                p.hide_idle = !p.hide_idle;
                p.hide_idle
            }));
            refresh(ctrl);
        }
        "popout" => {
            if call_popout::open() {
                attach(ctrl);
            } else {
                // Crear una ventana, fuera del evento de la principal.
                let generation = ctrl.generation;
                Timer::single_shot(Duration::ZERO, move || {
                    if let Some(c) = current().filter(|c| c.generation == generation) {
                        detach(&c);
                    }
                });
            }
        }
        _ => {}
    }
    g.set_hint(SharedString::default());
    show_height(ctrl);
}

/// Pone el alto de la situación actual.
fn show_height(ctrl: &Controller) {
    if let Some((mode, any_video)) = VIEW.with_borrow(|v| v.mode) {
        let h = prefs(|p| p.height(mode, any_video));
        ctrl.window.global::<CallUi>().set_height(h);
    }
}

fn unfold_if_needed(mode: Mode, any_video: bool) {
    prefs(|p| {
        if p.height(mode, any_video) <= 0.0 {
            p.unfold(mode, any_video);
        }
    });
}

/// El usuario pidió ver algo: lo que elige se ve, aunque la última vez
/// plegara la llamada.
fn open_video(ctrl: &Controller, user: u64, stream: bool) {
    if !stream {
        unfold_if_needed(Mode::Video, true);
    }
    let focus = Focus { user, stream };
    if call_popout::open() && ctrl.video.borrow().focus == Some(focus) {
        attach(ctrl);
        return;
    }
    if !stream {
        auto_camera::chosen(user);
        ctrl.set_focus(Some(focus));
        return;
    }
    let channel = ctrl.panel.borrow().channel;
    if let Some(ch) = channel {
        ctrl.join_stream(ch, user);
    }
}

// ------------------------------------------------- ventana aparte del vídeo

pub(super) fn detach(ctrl: &Controller) {
    if ctrl.video.borrow().focus.is_none() || call_popout::open() || space::locked(ctrl) {
        return;
    }
    ctrl.set_video_full(false);
    if call_popout::detach(ctrl, prefs(|p| p.topmost)) {
        show_sound(ctrl);
        refresh(ctrl);
    }
}

/// El vídeo vuelve a la ventana principal.
pub(super) fn attach(ctrl: &Controller) {
    if call_popout::close(ctrl) {
        refresh(ctrl);
    }
}

pub(super) fn set_topmost(on: bool) {
    change(|p| p.topmost = on);
}

// ------------------------------------------------------- sonido del directo

fn show_sound(ctrl: &Controller) {
    let (volume, silent) = VIEW
        .with_borrow(|v| v.sound_user.and_then(|id| v.sounds.get(&id).copied()))
        .unwrap_or_else(|| prefs(|p| (p.stream_volume, p.stream_silent)));
    crate::audio::set_stream_volume(if silent { 0 } else { volume });
    let g = ctrl.window.global::<CallUi>();
    g.set_stream_volume(i32::from(volume));
    g.set_stream_silent(silent);
    call_popout::fill_sound(volume, silent);
}

pub(super) fn set_stream_volume(ctrl: &Controller, percent: i32) {
    update_sound(ctrl, (percent.clamp(0, 200) as u16, false));
}

pub(super) fn toggle_stream_silent(ctrl: &Controller) {
    let g = ctrl.window.global::<CallUi>();
    let volume = g.get_stream_volume() as u16;
    update_sound(
        ctrl,
        if volume == 0 {
            (100, false)
        } else {
            (volume, !g.get_stream_silent())
        },
    );
}

fn update_sound(ctrl: &Controller, sound: (u16, bool)) {
    VIEW.with_borrow_mut(|v| {
        if let Some(id) = v.sound_user {
            v.sounds.insert(id, sound);
        }
    });
    show_sound(ctrl);
}

// ---------------------------------------------------------------- cámaras

fn load_cameras(ctrl: &Controller) {
    let all = crate::cameras::list();
    let chosen = crate::cameras::chosen();
    let at = all.iter().position(|c| c.id == chosen).unwrap_or(0);
    let g = ctrl.window.global::<CallUi>();
    g.set_camera_index(at as i32);
    g.set_cameras(ModelRc::new(VecModel::from(
        all.into_iter()
            .map(|c| SharedString::from(c.name))
            .collect::<Vec<_>>(),
    )));
}

/// Cambia de cámara; si la nuestra está encendida, pasa a la nueva.
fn pick_camera(ctrl: &Controller, index: i32) {
    let Some(camera) = usize::try_from(index)
        .ok()
        .and_then(|i| crate::cameras::list().into_iter().nth(i))
    else {
        return;
    };
    ctrl.window.global::<CallUi>().set_camera_index(index);
    if camera.id == crate::cameras::chosen() {
        return;
    }
    crate::cameras::choose(camera.id);
    change(|p| p.camera = camera.id);
    let channel = ctrl.panel.borrow().channel;
    if ctrl.video.borrow().camera && channel.is_some() {
        ctrl.command(crate::bridge::UiCommand::Share {
            target: crate::bridge::ShareTarget::Camera,
            on: true,
            channel,
        });
    }
}

/// Nuestra cámara en pequeño, del auxiliar; solo si hay quien la mire.
pub(super) fn camera_preview(ctrl: &Controller, rgb: &[u8]) {
    let g = ctrl.window.global::<CallUi>();
    let (w, h) = crate::share::PREVIEW_SIZE;
    if !ctrl.video.borrow().camera
        || !g.get_shown()
        || g.get_height() <= 0.0
        || rgb.len() != (w * h * 3) as usize
    {
        return;
    }
    g.set_preview(slint::Image::from_rgb8(
        slint::SharedPixelBuffer::clone_from_slice(rgb, w, h),
    ));
}

/// El botón de la llamada y el interruptor de Ajustes dicen lo mismo.
fn show_enabled(ctrl: &Controller, on: bool) {
    ctrl.window.set_call_overlay_enabled(on);
    ctrl.window.global::<AudioSettings>().set_overlay_on(on);
    ctrl.window
        .global::<AudioSettings>()
        .set_game_overlay(prefs(|p| p.game_overlay));
}

/// Marca las filas de MD con una llamada en curso (teléfono verde).
pub(super) fn mark_dm_rows(s: &Store, items: &mut [ChannelItem]) {
    for item in items.iter_mut().filter(|i| i.kind == "dm") {
        item.in_call = item
            .id
            .parse::<u64>()
            .is_ok_and(|ch| s.voice().in_channel(ch).next().is_some());
    }
}

/// Un `VoiceStates`: la llamada en curso o la fila de un MD cambiaron. La
/// lista de MD solo se rehace si su teléfono verde aparece o se va.
pub(super) fn voice_states(ctrl: &Controller, channel: u64) {
    let (dm, active) = {
        let s = lock(&ctrl.store);
        VIEW.with_borrow_mut(|v| {
            if v.since.is_some_and(|(ch, _)| ch == channel)
                && ctrl.window.global::<crate::Panes>().get_enhanced()
            {
                v.attendance.observe(&s, channel);
            }
        });
        (
            s.dm(channel).is_some(),
            s.voice().in_channel(channel).next().is_some(),
        )
    };
    if !dm {
        if ctrl.panel.borrow().channel == Some(channel) {
            refresh(ctrl);
        }
        return;
    }
    let flipped = VIEW.with_borrow_mut(|v| note_active(&mut v.active_dms, channel, active));
    if flipped && ctrl.state.borrow().selection == Some(Selection::Dms) {
        ctrl.refresh_channels();
    } else {
        refresh(ctrl);
    }
}

/// Apunta si el MD `channel` tiene gente en llamada; `true` si cambió.
pub fn note_active(list: &mut Vec<u64>, channel: u64, active: bool) -> bool {
    let was = list.contains(&channel);
    if was == active {
        return false;
    }
    if active {
        // Acotada: como mucho las llamadas que sigue el núcleo.
        if list.len() >= dl_core::voice::MAX_CALLS {
            list.remove(0);
        }
        list.push(channel);
    } else {
        list.retain(|&c| c != channel);
    }
    true
}

/// Una llamada privada empezó, cambió quién suena o terminó.
pub(super) fn calls_changed(ctrl: &Controller) {
    if ctrl.state.borrow().selection == Some(Selection::Dms) {
        ctrl.refresh_channels();
    } else {
        refresh(ctrl);
    }
}

/// Llegaron avatares: la rejilla y la ventana flotante los recogen.
pub(super) fn refresh_images(ctrl: &Controller) {
    refresh(ctrl);
}

/// La ventana principal ganó o perdió el foco.
pub(super) fn main_focus(ctrl: &Controller, focused: bool) {
    if focused {
        VIEW.with_borrow(|v| v.overlay_timer.stop());
        // Fuera del evento de winit de la ventana principal.
        Timer::single_shot(Duration::ZERO, close_overlay);
        return;
    }
    let generation = ctrl.generation;
    VIEW.with_borrow(|v| {
        v.overlay_timer
            .start(TimerMode::SingleShot, OVERLAY_DELAY, move || {
                if let Some(c) = current().filter(|c| c.generation == generation) {
                    check_overlay(&c);
                }
            });
    });
}

/// Tras cualquier cambio de voz o de la conversación abierta: rejilla,
/// duración, aviso del MD y ventana flotante.
pub(super) fn refresh(ctrl: &Controller) {
    let (channel, connected) = {
        let p = ctrl.panel.borrow();
        (p.channel, p.connected)
    };
    // Una reconexión al mismo canal mantiene el reloj y los participantes.
    let enhanced = ctrl.window.global::<crate::Panes>().get_enhanced();
    let g = ctrl.window.global::<CallUi>();
    VIEW.with_borrow_mut(|v| {
        if let Some((old, start)) = v.since
            && channel != Some(old)
        {
            v.since = None;
            let attendance = std::mem::take(&mut v.attendance);
            if enhanced
                && !attendance.seen.is_empty()
                && !crate::guard::hidden()
                && ctrl.window.window().is_visible()
                && !ctrl.window.window().is_minimized()
            {
                g.set_summary_names(attendance.names.join(", ").into());
                g.set_summary(attendance.summary(start.elapsed()).into());
            }
        }
        if let Some(ch) = channel
            && connected
        {
            if v.since.is_none() {
                v.since = Some((ch, Instant::now()));
                g.set_summary(Default::default());
                g.set_summary_names(Default::default());
            }
            if enhanced && v.attendance.seen.is_empty() {
                v.attendance.observe(&lock(&ctrl.store), ch);
            } else if !enhanced {
                v.attendance = Attendance::default();
            }
        }
    });
    let open = ctrl.state.borrow().open;
    let shown = fill_stage(ctrl, channel, connected);
    let tiles = match channel {
        Some(ch)
            if shown || VIEW.with_borrow(|v| v.overlay.as_ref().is_some_and(|o| !o.get_game())) =>
        {
            build_tiles(ctrl, ch)
        }
        _ => Vec::new(),
    };
    fill_cards(ctrl, &tiles);
    VIEW.with_borrow(|v| sync_model(&v.tiles, tiles));
    // Aviso del MD abierto con una llamada en la que no estamos.
    let banner = match open {
        Some(o) if channel != Some(o) => {
            let s = lock(&ctrl.store);
            if s.dm(o).is_some() {
                banner_text(s.voice().in_channel(o).count())
            } else {
                String::new()
            }
        }
        _ => String::new(),
    };
    let waiting = match open {
        Some(o) if !banner.is_empty() => call_cards::cards(&build_tiles(ctrl, o), None, false),
        _ => Vec::new(),
    };
    VIEW.with_borrow(|v| call_cards::sync(&v.waiting, waiting));
    ctrl.window.set_call_banner(banner.into());
    tick(ctrl);
    check_overlay(ctrl);
    arm_levels(ctrl);
}

/// Solo una emisión nueva o cambiar de emisor debe desplegar la cuadrícula.
fn stream_started(old: (bool, Option<u64>), new: (bool, Option<u64>)) -> bool {
    (new.0 && !old.0) || (new.1.is_some() && old.1 != new.1)
}

/// Dónde está el vídeo y qué alto toca. `true`: la
/// llamada se enseña en la conversación abierta.
fn fill_stage(ctrl: &Controller, channel: Option<u64>, connected: bool) -> bool {
    let w = &ctrl.window;
    let g = w.global::<CallUi>();
    let (focus, unsupported, camera, sharing) = {
        let v = ctrl.video.borrow();
        (v.focus, v.unsupported, v.camera, v.screen)
    };
    if focus.is_none() {
        ctrl.set_video_full(false);
        call_popout::close(ctrl);
        g.set_label(SharedString::default());
    }
    if !camera {
        g.set_preview(slint::Image::default());
    }
    let (guild, any_video, name) = {
        let s = lock(&ctrl.store);
        let guild = channel.and_then(|ch| s.channel_ref(ch)?.guild);
        let any_video = sharing
            || channel.is_some_and(|ch| s.voice().in_channel(ch).any(|v| v.video || v.stream));
        let name = focus.map_or_else(String::new, |f| {
            user_info(&s, f.user, guild).map_or_else(|| t!("Alguien").into(), |(name, _)| name)
        });
        (guild, any_video, name)
    };
    let notice = if unsupported {
        t!("Códec no soportado")
    } else {
        ""
    };
    let stream = focus.is_some_and(|f| f.stream);
    let user = focus.filter(|f| f.stream).map(|f| f.user);
    let changed = VIEW.with_borrow_mut(|v| {
        if channel.is_none() {
            v.sounds.clear();
        }
        std::mem::replace(&mut v.sound_user, user) != user
    });
    if changed {
        show_sound(ctrl);
        g.set_label(SharedString::default());
    }
    let popped = call_popout::open();
    call_popout::fill(&name, stream, notice, &g.get_label());
    w.set_video_focus_name(name.into());
    w.set_video_focus_stream(stream);
    w.set_video_notice(notice.into());
    g.set_popped(popped);

    let watching = focus.is_some() && !popped;
    let (selection, open) = {
        let s = ctrl.state.borrow();
        (s.selection, s.open)
    };
    // En su conversación, o en cualquier sitio de su servidor; en otro lado,
    // solo si se está viendo algo.
    let here = match guild {
        Some(id) => connected && selection == Some(Selection::Guild(id)),
        None => {
            (selection == Some(Selection::Dms) && open.is_some() && open == channel)
                || channel.is_some_and(|ch| panes::idle_side(ctrl, ch).is_some())
        }
    };
    let shown = channel.is_some() && (here || watching);
    let mode = if watching && !stream {
        Mode::Video
    } else if guild.is_some() {
        Mode::Guild
    } else {
        Mode::Plain
    };
    // Abrir una vez al entrar al directo, sin deshacer un plegado posterior.
    let inline = focus.filter(|f| f.stream && !popped).map(|f| f.user);
    let started = VIEW.with_borrow_mut(|v| {
        v.mode = Some((mode, any_video));
        let next = (sharing, inline);
        stream_started(std::mem::replace(&mut v.streams, next), next)
    });
    if started {
        unfold_if_needed(mode, any_video);
    }
    show_height(ctrl);
    if g.get_shown() != shown {
        g.set_hint(SharedString::default());
        g.set_shown(shown);
    }
    shown
}

fn fill_cards(ctrl: &Controller, tiles: &[CallTile]) {
    let focus = ctrl.video.borrow().focus.map(|f| (f.user, f.stream));
    let cards = call_cards::cards(tiles, focus, prefs(|p| p.hide_idle));
    ctrl.window
        .global::<CallUi>()
        .set_live(call_cards::unwatched(&cards).into());
    VIEW.with_borrow(|v| call_cards::sync(&v.cards, cards));
}

/// «1080p 60 FPS» del vídeo que llega.
pub(super) fn stream_label(ctrl: &Controller, info: crate::video::StreamInfo) {
    let g = ctrl.window.global::<CallUi>();
    let label = info.label();
    if g.get_label() != label.as_str() {
        call_popout::fill_label(&label);
        g.set_label(label.into());
    }
}

// ------------------------------------------------------- volumen de los aros

/// Los aros solo se mueven en llamada y con tarjetas a la vista.
fn levels_wanted(ctrl: &Controller) -> bool {
    ctrl.panel.borrow().connected
        && ctrl.visible.get()
        && ctrl.window.global::<CallUi>().get_shown()
        && !ctrl.window.window().is_minimized()
}

/// Arranca el reloj de los volúmenes si hace falta; se para él solo.
pub(super) fn arm_levels(ctrl: &Controller) {
    if !levels_wanted(ctrl) || VIEW.with_borrow(|v| v.level_timer.running()) {
        return;
    }
    call_stats::watch_levels(true);
    let generation = ctrl.generation;
    VIEW.with_borrow(|v| {
        v.level_timer
            .start(TimerMode::Repeated, LEVEL_EVERY, move || {
                let c = current().filter(|c| c.generation == generation);
                match c.filter(|c| levels_wanted(c)) {
                    Some(_) => level_tick(),
                    None => {
                        call_stats::watch_levels(false);
                        VIEW.with_borrow_mut(|v| {
                            v.level_timer.stop();
                            v.levels.clear();
                        });
                    }
                }
            });
    });
}

/// Escalón del aro de `user`: 0 si no habla.
pub(super) fn level_of(user: u64, speaking: bool) -> i32 {
    if !speaking {
        return 0;
    }
    VIEW.with_borrow(|v| level_in(&v.levels, user))
}

fn level_in(levels: &[(u64, u8)], user: u64) -> i32 {
    levels
        .iter()
        .find(|l| l.0 == user)
        .map_or(0, |l| i32::from(l.1))
}

/// Diez veces por segundo: solo se tocan las tarjetas cuyo escalón cambió.
fn level_tick() {
    let changed = VIEW.with_borrow_mut(|v| {
        call_stats::voice_levels(&mut v.fresh);
        std::mem::swap(&mut v.levels, &mut v.fresh);
        v.levels != v.fresh
    });
    if !changed {
        return;
    }
    let level = |id: &str, speaking: bool| id.parse().map_or(0, |id| level_of(id, speaking));
    let tiles = VIEW.with_borrow(|v| Rc::clone(&v.tiles));
    for i in 0..tiles.row_count() {
        if let Some(mut t) = tiles.row_data(i) {
            let now = level(&t.id, t.speaking);
            if std::mem::replace(&mut t.level, now) != now {
                tiles.set_row_data(i, t);
            }
        }
    }
    let cards = VIEW.with_borrow(|v| Rc::clone(&v.cards));
    for i in 0..cards.row_count() {
        if let Some(mut t) = cards.row_data(i) {
            let now = level(&t.id, t.speaking);
            if std::mem::replace(&mut t.level, now) != now {
                cards.set_row_data(i, t);
            }
        }
    }
}

/// Una persona de la rejilla: nombre, avatar (si está en caché, si no se
/// pide) y su estado.
fn build_tiles(ctrl: &Controller, ch: u64) -> Vec<CallTile> {
    let s = lock(&ctrl.store);
    let me = s.me().id;
    let guild = s.channel_ref(ch).and_then(|c| c.guild);
    let (my_mute, my_deaf) = {
        let p = ctrl.panel.borrow();
        (p.mic_off(), p.deaf)
    };
    let speaking = ctrl.speaking.borrow();
    let scale = ctrl.scale();
    let mut cache = ctrl.images.borrow_mut();
    let mut names = ctrl.names.borrow_mut();
    let (my_camera, my_screen) = {
        let video = ctrl.video.borrow();
        (video.camera, video.screen)
    };
    let ringing = s
        .voice()
        .call(ch)
        .map(|c| c.ringing.clone())
        .unwrap_or_default();
    let sides = call_cards::face_sides(s.voice().in_channel(ch).count() + ringing.len());
    let mut wanted = Vec::new();
    let mut tile = |user: u64, [mute, deaf, pending, camera, stream]: [bool; 5]| {
        let info = match guild {
            Some(g) => names.get(&s, g, user),
            None => user_info(&s, user, None),
        };
        let (name, hash) = info.unwrap_or_else(|| (t!("Alguien").into(), None));
        let mut avatar = slint::Image::default();
        let mut tint = None;
        // La del tamaño que toca y, mientras llega, la del otro: al entrar la
        // décima persona nadie se queda sin foto.
        let reqs = sides
            .map(|side| voice_avatar_req(user, hash.as_deref()?, super::visual::call(side), scale));
        for (i, req) in reqs.into_iter().flatten().enumerate() {
            if let Some(px) = cache.get(&req.key) {
                avatar = px.image();
                if ctrl.window.global::<crate::Panes>().get_enhanced() {
                    tint = avatar_tint::of(&req.key, px);
                }
                break;
            }
            if i == 0 {
                wanted.push(req);
            }
        }
        CallTile {
            id: user.to_string().into(),
            initials: initials(&name).chars().take(2).collect::<String>().into(),
            name: name.into(),
            avatar,
            speaking: !pending && speaking.is(ch, user),
            level: level_of(user, !pending && speaking.is(ch, user)),
            tinted: tint.is_some(),
            tint: tint.unwrap_or_default(),
            mute,
            deaf,
            pending,
            me: user == me,
            camera: camera || user == me && my_camera,
            stream: stream || user == me && my_screen,
        }
    };
    let mut out = Vec::new();
    let mut present = Vec::new();
    for v in s.voice().in_channel(ch).take(MAX_TILES) {
        present.push(v.user);
        // Lo nuestro, del panel: más al día que el eco del servidor.
        let (mute, deaf) = if v.user == me {
            (my_mute, my_deaf)
        } else {
            (v.mute, v.deaf)
        };
        out.push(tile(v.user, [mute, deaf, false, v.video, v.stream]));
    }
    for user in pending_users(&ringing, &present) {
        if out.len() >= MAX_TILES {
            break;
        }
        out.push(tile(user, [false, false, true, false, false]));
    }
    drop(names);
    drop(cache);
    drop(speaking);
    drop(s);
    ctrl.request(wanted);
    out
}

/// Duración, ping y pérdida del medidor (pantalla de llamada y panel de
/// voz). Slint solo repinta lo que cambió.
fn fill_stats(ctrl: &Controller, duration: SharedString) {
    let s = call_stats::get();
    let g = ctrl.window.global::<crate::CallStats>();
    g.set_duration(duration);
    if g.get_duration().is_empty() && call_stats::watching_video() {
        call_stats::watch_video(false);
        g.set_video(SharedString::default());
    }
    if call_stats::watching_video() {
        g.set_video(call_stats::video_text().into());
    }
    g.set_ping(call_stats::ping_text(s.ping_ms).into());
    g.set_ping_level(call_stats::ping_level(s.ping_ms));
    g.set_loss(call_stats::loss_text(s.loss_permille).into());
    g.set_loss_level(call_stats::loss_level(s.loss_permille));
}

/// Pone la duración y las cifras, y arranca o para el reloj de un segundo:
/// solo corre con una llamada activa.
fn tick(ctrl: &Controller) {
    let since = VIEW.with_borrow(|v| v.since.map(|(_, t)| t));
    let text: SharedString = since
        .map(|t| format_duration(t.elapsed()))
        .unwrap_or_default()
        .into();
    ctrl.window.set_call_duration(text.clone());
    fill_stats(ctrl, text.clone());
    if ctrl.video.borrow().screen {
        use std::sync::atomic::Ordering;
        let g = ctrl.window.global::<crate::ShareOps>();
        g.set_sending(crate::video_quality::SENDING.load(Ordering::Relaxed));
        g.set_network_reduced(crate::video_quality::NETWORK_REDUCED.load(Ordering::Relaxed));
    }
    let generation = ctrl.generation;
    VIEW.with_borrow(|v| {
        if let Some(o) = &v.overlay {
            let detail = if text.is_empty() {
                ctrl.window.get_voice_status()
            } else {
                text.clone()
            };
            o.set_detail(detail);
        }
        match (since.is_some(), v.clock.running()) {
            (true, false) => {
                v.clock
                    .start(TimerMode::Repeated, Duration::from_secs(1), move || {
                        if let Some(c) = current().filter(|c| c.generation == generation) {
                            tick(&c);
                        }
                    })
            }
            (false, true) => v.clock.stop(),
            _ => {}
        }
    });
}

// --------------------------------------------------------- ventana flotante

fn main_focused(ctrl: &Controller) -> bool {
    let w = ctrl.window.window();
    !w.is_minimized() && crate::system::is_foreground(crate::system::native_hwnd(w))
}

/// Muestra, actualiza u oculta la ventana flotante según el estado.
fn check_overlay(ctrl: &Controller) {
    let in_call = ctrl.panel.borrow().channel.is_some();
    let wanted = overlay_wanted(in_call, enabled(), ctrl.visible.get(), main_focused(ctrl));
    if !wanted || crate::guard::hidden() {
        close_overlay();
        return;
    }
    let open = VIEW.with_borrow_mut(|v| {
        let open = v.overlay.is_none() && !v.opening;
        v.opening |= open;
        open
    });
    if open {
        // Fuera del evento actual (puede ser el cierre de la principal).
        let generation = ctrl.generation;
        Timer::single_shot(Duration::ZERO, move || {
            VIEW.with_borrow_mut(|v| v.opening = false);
            if let Some(c) = current().filter(|c| c.generation == generation) {
                let still = overlay_wanted(
                    c.panel.borrow().channel.is_some(),
                    enabled(),
                    c.visible.get(),
                    main_focused(&c),
                );
                if still && !crate::guard::hidden() && VIEW.with_borrow(|v| v.overlay.is_none()) {
                    open_overlay(&c);
                    fill_overlay(&c);
                }
            }
        });
        return;
    }
    fill_overlay(ctrl);
}

pub(super) fn refresh_colors(ctrl: &Controller) {
    call_popout::refresh_colors(&ctrl.window);
    VIEW.with_borrow(|v| {
        if let Some(o) = &v.overlay {
            crate::plugins::inherit(&ctrl.window, &o.global::<crate::Theme>());
            paint_border(o, o.get_speaking());
        }
    });
}

fn open_overlay(ctrl: &Controller) {
    let o = match super::floating(CallOverlay::new) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("ui: no se pudo crear la ventana flotante: {e}");
            return;
        }
    };
    crate::plugins::inherit(&ctrl.window, &o.global::<crate::Theme>());
    let game = prefs(|p| p.game_overlay);
    o.set_game(game);
    if !game && !space::private(ctrl) {
        o.set_people(VIEW.with_borrow(|v| ModelRc::from(Rc::clone(&v.tiles))));
    }
    let generation = ctrl.generation;
    let with = move |f: &dyn Fn(&Controller)| {
        if let Some(c) = current().filter(|c| c.generation == generation) {
            f(&c);
        }
    };
    o.on_toggle_mute(move || with(&|c| c.shortcut(Shortcut::Mute)));
    o.on_hang_up(move || with(&|c| c.hang_up()));
    o.on_back(move || {
        let open = current().and_then(|c| c.panel.borrow().channel);
        match open {
            // Vuelve a la conversación de la llamada si es un MD.
            Some(ch) if current().is_some_and(|c| lock(&c.store).dm(ch).is_some()) => {
                show_channel(ch);
            }
            _ => super::show_main(),
        }
    });
    let weak = o.as_weak();
    o.on_drag(move || {
        if let Some(o) = weak.upgrade() {
            o.window().with_winit_window(|w| {
                let _ = w.drag_window();
            });
        }
    });
    // Cerrar con Alt+F4: solo la oculta (vuelve con el próximo cambio).
    o.window()
        .on_close_requested(|| slint::CloseRequestResponse::HideWindow);
    let saved = VIEW.with_borrow(|v| v.overlay_pos.filter(|_| !game));
    let pos = saved.or_else(|| {
        // Arriba a la derecha del monitor de la ventana principal.
        ctrl.window
            .window()
            .with_winit_window(|w| {
                let m = w.current_monitor()?;
                let scale = m.scale_factor();
                let (mx, my) = (m.position().x, m.position().y);
                let width = i32::try_from(m.size().width).ok()?;
                let margin = (24.0 * scale) as i32;
                let side = (272.0 * scale) as i32;
                Some(slint::PhysicalPosition::new(
                    mx + width - side - margin,
                    my + margin,
                ))
            })
            .flatten()
    });
    // Antes de mostrarla: Slint la crea ya en su sitio.
    if let Some(p) = pos {
        o.window().set_position(p);
    }
    if let Err(e) = o.show() {
        eprintln!("ui: no se pudo mostrar la ventana flotante: {e}");
        return;
    }
    if game {
        // winit activa WS_EX_TRANSPARENT y WS_EX_LAYERED en nuestra propia ventana.
        if !o
            .window()
            .with_winit_window(|w| w.set_cursor_hittest(false).is_ok())
            .unwrap_or(false)
            || !game_alpha(&o, false)
        {
            let _ = o.hide();
            return;
        }
        VIEW.with_borrow_mut(|v| v.overlay = Some(o));
        return;
    }
    paint_border(&o, false);
    VIEW.with_borrow_mut(|v| v.overlay = Some(o));
    // Las fichas (quién habla) se construyen ahora que hay quien las vea.
    let channel = ctrl.panel.borrow().channel;
    if let Some(ch) = channel {
        let tiles = build_tiles(ctrl, ch);
        VIEW.with_borrow(|v| sync_model(&v.tiles, tiles));
    }
    tick(ctrl);
}

fn game_alpha(o: &CallOverlay, speaking: bool) -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{LWA_ALPHA, SetLayeredWindowAttributes};
        crate::system::native_hwnd(o.window()).is_some_and(|h| {
            // SAFETY: HWND propio, vivo mientras exista el componente en este hilo.
            unsafe {
                SetLayeredWindowAttributes(h as _, 0, if speaking { 210 } else { 0 }, LWA_ALPHA)
                    != 0
            }
        })
    }
    #[cfg(not(windows))]
    {
        let _ = (o, speaking);
        false
    }
}

fn game_speakers(
    users: &[(u64, bool, bool, bool)],
    me: u64,
    muted: bool,
) -> impl Iterator<Item = u64> + '_ {
    users
        .iter()
        .filter_map(move |&(id, talking, mic_off, deaf)| {
            (talking && !mic_off && !deaf && !(id == me && muted)).then_some(id)
        })
}

fn game_line(ctrl: &Controller, muted: bool) -> Option<String> {
    let ch = ctrl.panel.borrow().channel?;
    let speaking = ctrl.speaking.borrow();
    let users = speaking.0.get(&ch)?;
    let s = lock(&ctrl.store);
    let guild = s.channel_ref(ch).and_then(|c| c.guild);
    let mut names = ctrl.names.borrow_mut();
    let active = game_speakers(users, s.me().id, muted)
        .map(|user| {
            let info = match guild {
                Some(g) => names.get(&s, g, user),
                None => user_info(&s, user, None),
            };
            info.map_or_else(|| t!("Alguien").to_string(), |(name, _)| name)
        })
        .collect::<Vec<_>>();
    speaker_line(&active)
}

fn fill_overlay(ctrl: &Controller) {
    let muted = ctrl.panel.borrow().mic_off();
    // Bloqueada, ni caras ni nombres.
    let private = space::private(ctrl);
    VIEW.with_borrow(|v| {
        let Some(o) = &v.overlay else {
            return;
        };
        if o.get_game() {
            let line = game_line(ctrl, muted).filter(|_| !private);
            let speaking = line.is_some();
            o.set_line(line.unwrap_or_default().into());
            if speaking != o.get_speaking() && game_alpha(o, speaking) {
                o.set_speaking(speaking);
            }
            return;
        }
        let tiles: Vec<CallTile> = (0..v.tiles.row_count())
            .filter_map(|i| v.tiles.row_data(i))
            .collect();
        // Quien habla, sin nosotros salvo que solo hablemos nosotros.
        let mut talking: Vec<&CallTile> = tiles.iter().filter(|t| t.speaking && !t.me).collect();
        if talking.is_empty() {
            talking = tiles.iter().filter(|t| t.speaking).collect();
        }
        let names: Vec<String> = talking.iter().map(|t| t.name.to_string()).collect();
        let line = if private {
            t!("En llamada").into()
        } else {
            speaker_line(&names).unwrap_or_else(|| ctrl.window.get_voice_title().into())
        };
        o.set_line(line.into());
        o.set_people(if private {
            ModelRc::default()
        } else {
            ModelRc::from(Rc::clone(&v.tiles))
        });
        let speaking = !talking.is_empty();
        if speaking != o.get_speaking() {
            paint_border(o, speaking);
        }
        o.set_speaking(speaking);
        o.set_muted(muted);
    });
}

/// Esquinas redondas y borde de Windows 11 (antes no existen: se ignora).
/// Los pinta el sistema: ni transparencia ni memoria nuestra.
fn paint_border(o: &CallOverlay, speaking: bool) {
    if o.get_game() {
        return;
    }
    let theme = o.global::<crate::Theme>();
    let color = if speaking {
        theme.get_voice()
    } else {
        theme.get_surface_3()
    };
    if let Some(hwnd) = crate::system::native_hwnd(o.window()) {
        crate::system::round_window(hwnd, color);
    }
}

/// Oculta y suelta la ventana flotante (y recuerda dónde estaba).
pub(super) fn close_overlay() {
    let gone = VIEW.with_borrow_mut(|v| {
        let o = v.overlay.take()?;
        if !o.get_game() {
            v.overlay_pos = Some(o.window().position());
        }
        Some(o)
    });
    if let Some(o) = gone {
        let _ = o.hide();
        // Se suelta después del evento: puede venir de su propio botón.
        Timer::single_shot(Duration::ZERO, move || drop(o));
    }
}

/// La app falsa pliega o despliega la pantalla de llamada (capturas).
#[allow(dead_code, reason = "solo lo usa el ejemplo app_mock")]
pub fn call_script(folded: bool) {
    if let Some(c) = current() {
        action(&c, if folded { "fold" } else { "unfold" });
    }
}

/// La app falsa pone la ventana a una medida lógica (capturas).
#[allow(dead_code, reason = "solo lo usa el ejemplo app_mock")]
pub fn size_script(w: f32, h: f32) {
    if let Some(c) = current() {
        c.window.window().set_size(slint::LogicalSize::new(w, h));
    }
}

/// Nombre a mostrar en el timbre: en un grupo, quién llama y a qué grupo.
pub(super) fn ring_subtitle(s: &Store, channel: u64) -> String {
    match s.dm(channel) {
        Some(c) if c.kind == ChannelKind::GroupDm => {
            let name = dl_core::text::display_line(&c.name);
            if !dl_core::text::visible(&name) {
                t!("te llama al grupo").into()
            } else {
                tf!("te llama a «{}»", name)
            }
        }
        _ => t!("te está llamando…").into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streams_unfold_once_and_respect_a_later_fold() {
        assert!(stream_started((false, None), (true, None)));
        assert!(stream_started((true, None), (true, Some(7))));
        assert!(!stream_started((true, Some(7)), (true, Some(7))));
        assert!(stream_started((true, Some(7)), (true, Some(8))));
        assert!(!stream_started((true, Some(8)), (false, None)));
    }

    #[test]
    fn game_ignores_silence_and_stale_mute_rings() {
        let users = [
            (1, true, false, false),
            (2, false, false, false),
            (3, true, true, false),
            (4, true, false, true),
            (5, true, false, false),
        ];
        assert_eq!(game_speakers(&users, 1, false).collect::<Vec<_>>(), [1, 5]);
        assert_eq!(game_speakers(&users, 1, true).collect::<Vec<_>>(), [5]);
        assert_eq!(game_speakers(&[], 1, false).next(), None);
    }

    #[test]
    fn attendance_deduplicates_and_limits_names_and_ids() {
        let mut attendance = Attendance::default();
        attendance.note(1, || Some("Uno".into()));
        attendance.note(1, || panic!("No debe volver a pedir el nombre"));
        assert_eq!(attendance.seen.len(), 1);
        for id in 2..=Attendance::LIMIT as u64 {
            attendance.note(id, || Some("a".repeat(80)));
        }
        assert_eq!(attendance.names.len(), 4);
        assert_eq!(attendance.names[1].len(), 32);
        assert!(!attendance.overflow);
        attendance.note(500, || None);
        assert!(attendance.overflow);
        assert_eq!(attendance.seen.len(), Attendance::LIMIT);
        assert!(
            attendance
                .summary(Duration::from_secs(125))
                .contains("2:05")
        );
    }

    #[test]
    fn duration_text() {
        let d = Duration::from_secs;
        assert_eq!(format_duration(d(0)), "0:00");
        assert_eq!(format_duration(d(7)), "0:07");
        assert_eq!(format_duration(d(12 * 60 + 34)), "12:34");
        assert_eq!(format_duration(d(3723)), "1:02:03");
    }

    #[test]
    fn pending_are_rung_and_not_inside() {
        assert_eq!(pending_users(&[1, 2, 2, 3], &[2]), vec![1, 3]);
        assert!(pending_users(&[], &[1]).is_empty());
    }

    #[test]
    fn who_speaks() {
        let n = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(speaker_line(&n(&[])), None);
        assert_eq!(speaker_line(&n(&["Ana"])).unwrap(), "Ana");
        assert_eq!(speaker_line(&n(&["Ana", "Rocky"])).unwrap(), "Ana y Rocky");
        assert_eq!(
            speaker_line(&n(&["Ana", "Rocky", "Carla"])).unwrap(),
            "Ana y 2 más"
        );
    }

    #[test]
    fn banner_counts_people() {
        assert_eq!(banner_text(0), "");
        assert_eq!(banner_text(1), "Llamada en curso · 1 persona dentro");
        assert_eq!(banner_text(3), "Llamada en curso · 3 personas dentro");
    }

    #[test]
    fn overlay_only_in_call_and_away() {
        // En llamada, activada, ventana oculta o sin foco: se ve.
        assert!(overlay_wanted(true, true, false, false));
        assert!(overlay_wanted(true, true, true, false));
        // Ventana delante: no.
        assert!(!overlay_wanted(true, true, true, true));
        // Sin llamada o desactivada: nunca.
        assert!(!overlay_wanted(false, true, false, false));
        assert!(!overlay_wanted(true, false, false, false));
    }

    #[test]
    fn dm_rows_redrawn_only_when_the_phone_changes() {
        let mut l = Vec::new();
        assert!(note_active(&mut l, 7, true));
        // Otro cambio de quién habla: nada que rehacer.
        assert!(!note_active(&mut l, 7, true));
        assert!(note_active(&mut l, 7, false));
        assert!(!note_active(&mut l, 7, false));
        // Acotada.
        for c in 0..200 {
            note_active(&mut l, c, true);
        }
        assert_eq!(l.len(), dl_core::voice::MAX_CALLS);
    }

    #[test]
    fn rings_only_grow_for_who_speaks() {
        let levels = [(7, 3), (8, 1)];
        assert_eq!(level_in(&levels, 7), 3);
        assert_eq!(level_in(&levels, 9), 0);
        VIEW.with_borrow_mut(|v| v.levels = levels.to_vec());
        assert_eq!((level_of(7, true), level_of(7, false)), (3, 0));
    }
}
