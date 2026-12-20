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

use super::{
    Controller, Selection, avatar_tint, current, initials, lock, show_channel, sync_model,
    user_info, voice_avatar_req,
};
use crate::call::Shortcut;
use crate::call_stats;
use crate::{AudioSettings, CallOverlay, CallTile, ChannelItem};

/// Lado del avatar de la rejilla (lógicos); la ventana flotante lo reduce.
const GRID_AVATAR_SIDE: u32 = 64;
/// Espera tras perder el foco antes de sacar la ventana flotante: un clic
/// en el timbre o un menú no la hace parpadear.
const OVERLAY_DELAY: Duration = Duration::from_millis(450);
/// Personas como mucho en la rejilla (Discord: 25 en un grupo).
const MAX_TILES: usize = 25;
/// Cada cuánto crece o encoge el aro de quien habla.
const LEVEL_EVERY: Duration = Duration::from_millis(100);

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
        [a, b] => Some(format!("{a} y {b}")),
        [a, rest @ ..] => Some(format!("{a} y {} más", rest.len())),
    }
}

/// Aviso del MD abierto con una llamada en la que no estamos.
pub fn banner_text(people: usize) -> String {
    match people {
        0 => String::new(),
        1 => "Llamada en curso · 1 persona dentro".into(),
        n => format!("Llamada en curso · {n} personas dentro"),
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

/// `flotante=0|1` en `llamada.ini`; por defecto, activada.
pub fn parse_prefs(s: &str) -> bool {
    s.lines()
        .filter_map(|l| l.split_once('='))
        .filter(|(k, _)| k.trim() == "flotante")
        .map(|(_, v)| v.trim() != "0")
        .next_back()
        .unwrap_or(true)
}

// ------------------------------------------------------------ preferencias

fn prefs_path() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(
        PathBuf::from(base)
            .join("DiscordLigero")
            .join("llamada.ini"),
    )
}

fn load_pref() -> bool {
    prefs_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .is_none_or(|s| parse_prefs(&s))
}

fn save_pref(on: bool) {
    let Some(path) = prefs_path() else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if std::fs::write(&path, format!("flotante={}\n", u8::from(on))).is_err() {
        eprintln!("ui: no se pudo guardar la preferencia de la ventana flotante");
    }
}

// ------------------------------------------------------------------ estado

struct CallView {
    tiles: Rc<VecModel<CallTile>>,
    /// La llamada en la que estamos y desde cuándo (primer «Conectado»).
    since: Option<(u64, Instant)>,
    clock: Timer,
    overlay: Option<CallOverlay>,
    /// Dónde la dejó el usuario (físicos), para la próxima vez.
    overlay_pos: Option<slint::PhysicalPosition>,
    overlay_timer: Timer,
    /// `None` hasta leer el archivo la primera vez.
    enabled: Option<bool>,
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
            since: None,
            clock: Timer::default(),
            overlay: None,
            overlay_pos: None,
            overlay_timer: Timer::default(),
            enabled: None,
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
    static TOOL_WINDOW: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn enabled() -> bool {
    VIEW.with_borrow_mut(|v| *v.enabled.get_or_insert_with(load_pref))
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
    let w = &ctrl.window;
    w.set_call_tiles(VIEW.with_borrow(|v| ModelRc::from(Rc::clone(&v.tiles))));
    show_enabled(ctrl, enabled());
    let generation = ctrl.generation;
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
            let on = !enabled();
            VIEW.with_borrow_mut(|v| v.enabled = Some(on));
            save_pref(on);
            show_enabled(&c, on);
            check_overlay(&c);
        }
    };
    w.on_toggle_call_overlay(toggle);
    w.global::<AudioSettings>().on_toggle_overlay(toggle);
}

/// El botón de la llamada y el interruptor de Ajustes dicen lo mismo.
fn show_enabled(ctrl: &Controller, on: bool) {
    ctrl.window.set_call_overlay_enabled(on);
    ctrl.window.global::<AudioSettings>().set_overlay_on(on);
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
    // Duración desde el primer «Conectado» de esta llamada.
    VIEW.with_borrow_mut(|v| match (channel, connected) {
        (None, _) => v.since = None,
        (Some(ch), true) if v.since.is_none_or(|(c, _)| c != ch) => {
            v.since = Some((ch, Instant::now()));
        }
        (Some(ch), false) if v.since.is_some_and(|(c, _)| c != ch) => v.since = None,
        _ => {}
    });
    let open = ctrl.state.borrow().open;
    let here = channel.is_some() && open == channel;
    let tiles = match channel {
        Some(ch) if here || VIEW.with_borrow(|v| v.overlay.is_some()) => build_tiles(ctrl, ch),
        _ => Vec::new(),
    };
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
    ctrl.window.set_call_banner(banner.into());
    if channel.is_none() {
        ctrl.window.set_call_collapsed(false);
    }
    tick(ctrl);
    check_overlay(ctrl);
    arm_levels(ctrl);
}

// ------------------------------------------------------- volumen de los aros

/// Los aros solo se mueven en llamada y con tarjetas a la vista.
fn levels_wanted(ctrl: &Controller) -> bool {
    ctrl.panel.borrow().connected
        && ctrl.visible.get()
        && (ctrl.window.get_call_here() || ctrl.window.get_video_visible())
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
                    Some(c) => level_tick(&c),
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
fn level_tick(ctrl: &Controller) {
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
    for i in 0..ctrl.video_tiles.row_count() {
        if let Some(mut t) = ctrl.video_tiles.row_data(i) {
            let now = level(&t.id, t.speaking);
            if std::mem::replace(&mut t.level, now) != now {
                ctrl.video_tiles.set_row_data(i, t);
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
    let mut wanted = Vec::new();
    let mut tile = |user: u64, mute: bool, deaf: bool, pending: bool| {
        let (name, hash) = user_info(&s, user, guild).unwrap_or_else(|| ("Alguien".into(), None));
        let mut avatar = slint::Image::default();
        let mut tint = None;
        if let Some(req) = hash
            .as_deref()
            .and_then(|h| voice_avatar_req(user, h, GRID_AVATAR_SIDE, scale))
        {
            match cache.get(&req.key) {
                Some(px) => {
                    avatar = px.image();
                    tint = avatar_tint::of(&req.key, px);
                }
                None => wanted.push(req),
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
        out.push(tile(v.user, mute, deaf, false));
    }
    let ringing = s
        .voice()
        .call(ch)
        .map(|c| c.ringing.clone())
        .unwrap_or_default();
    for user in pending_users(&ringing, &present) {
        if out.len() >= MAX_TILES {
            break;
        }
        out.push(tile(user, false, false, true));
    }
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
    if !wanted {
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
                if still && VIEW.with_borrow(|v| v.overlay.is_none()) {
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
    VIEW.with_borrow(|v| {
        if let Some(o) = &v.overlay {
            crate::plugins::inherit(&ctrl.window, &o.global::<crate::Theme>());
            paint_border(o, o.get_speaking());
        }
    });
}

fn open_overlay(ctrl: &Controller) {
    super::NO_ACTIVATE.set(true);
    TOOL_WINDOW.set(true);
    let made = CallOverlay::new();
    super::NO_ACTIVATE.set(false);
    TOOL_WINDOW.set(false);
    let o = match made {
        Ok(o) => o,
        Err(e) => {
            eprintln!("ui: no se pudo crear la ventana flotante: {e}");
            return;
        }
    };
    crate::plugins::inherit(&ctrl.window, &o.global::<crate::Theme>());
    o.set_people(VIEW.with_borrow(|v| ModelRc::from(Rc::clone(&v.tiles))));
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
    let saved = VIEW.with_borrow(|v| v.overlay_pos);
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

fn fill_overlay(ctrl: &Controller) {
    let muted = ctrl.panel.borrow().mic_off();
    VIEW.with_borrow(|v| {
        let Some(o) = &v.overlay else {
            return;
        };
        let tiles: Vec<CallTile> = (0..v.tiles.row_count())
            .filter_map(|i| v.tiles.row_data(i))
            .collect();
        // Quien habla, sin nosotros salvo que solo hablemos nosotros.
        let mut talking: Vec<&CallTile> = tiles.iter().filter(|t| t.speaking && !t.me).collect();
        if talking.is_empty() {
            talking = tiles.iter().filter(|t| t.speaking).collect();
        }
        let names: Vec<String> = talking.iter().map(|t| t.name.to_string()).collect();
        let line = speaker_line(&names).unwrap_or_else(|| ctrl.window.get_voice_title().into());
        o.set_line(line.into());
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
fn close_overlay() {
    let gone = VIEW.with_borrow_mut(|v| {
        let o = v.overlay.take()?;
        v.overlay_pos = Some(o.window().position());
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
        c.window.set_call_collapsed(folded);
    }
}

/// Nombre a mostrar en el timbre: en un grupo, quién llama y a qué grupo.
pub(super) fn ring_subtitle(s: &Store, channel: u64) -> String {
    match s.dm(channel) {
        Some(c) if c.kind == ChannelKind::GroupDm => {
            let name = dl_core::text::display_line(&c.name);
            if name.is_empty() {
                "te llama al grupo".into()
            } else {
                format!("te llama a «{name}»")
            }
        }
        _ => "te está llamando…".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn prefs_default_on() {
        assert!(parse_prefs(""));
        assert!(parse_prefs("otra=0\n"));
        assert!(!parse_prefs("flotante=0\n"));
        assert!(parse_prefs("flotante=1\n"));
        assert!(parse_prefs("flotante=basura"));
    }
}
