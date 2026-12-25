//! Enlace entre los atajos, Ajustes y las acciones existentes.
use super::space::{self, Act};
use super::{Controller, ShareTarget, Shortcut, UiCommand, current, hide_main};
use crate::hotkeys::{ALL, Action, Action::*, Binding, Config, Event, Gate, modifier, native};
use crate::{HotkeyRow, Hotkeys, LilyFind, Settings};
use slint::winit_030::winit::{
    event::{ElementState, MouseButton, WindowEvent},
    platform::scancode::PhysicalKeyExtScancode,
};
use slint::{ComponentHandle, ModelRc, Timer, TimerMode, VecModel};
use std::{cell::Cell, rc::Rc, time::Duration};

#[derive(Default)]
pub(super) struct State {
    config: Config,
    listener: native::Listener,
    epoch: Rc<Cell<u64>>,
    call: Option<u64>,
    recording: Option<Action>,
    focused: bool,
    mods: u8,
    gate: Gate,
    delay: Timer,
    noise: i32,
}
impl State {
    fn ptt(&self) -> bool {
        self.config.keys[Talk as usize].key != 0
    }
    fn cancel(&mut self) {
        self.epoch.set(self.epoch.get().wrapping_add(1));
        self.delay.stop();
        self.gate.cancel();
    }
    fn register(&mut self, generation: u64) {
        self.cancel();
        self.listener = native::Listener::default();
        if self.recording.is_some() {
            return;
        }
        let epoch = self.epoch.clone();
        self.listener
            .start(&self.config, self.call.is_some(), move |event| {
                defer(generation, epoch.get(), event);
            });
    }
}

fn defer(generation: u64, epoch: u64, event: Event) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(c) = current()
            .filter(|c| c.generation == generation && c.hotkeys.borrow().epoch.get() == epoch)
        {
            handle(&c, event);
        }
    });
}

pub(super) fn connect(c: &Rc<Controller>) {
    let ui = c.window.global::<Hotkeys>();
    let weak = Rc::downgrade(c);
    ui.on_edit(move |what, i| {
        let Some(c) = weak.upgrade() else { return };
        let ui = c.window.global::<Hotkeys>();
        let mut s = c.hotkeys.borrow_mut();
        let mut save = true;
        match what.as_str() {
            "open" => {
                drop(s);
                fill(&c);
                return;
            }
            "close" => {
                ui.set_rows(ModelRc::default());
                if s.recording.is_none() {
                    return;
                }
                s.recording = None;
                save = false;
            }
            "cancel" => {
                s.recording = None;
                save = false;
            }
            "reset" => {
                s.config = Config::default();
                s.recording = None;
            }
            "delay" => {
                s.config.delay = i.clamp(0, 500) as u16;
                ui.set_delay(i.clamp(0, 500));
                ui.set_save_error(!s.config.save());
                return;
            }
            _ => {
                let Some(&a) = ALL.get(i as usize) else {
                    return;
                };
                s.recording = None;
                match what.as_str() {
                    "record" => {
                        s.recording = Some(a);
                        save = false;
                    }
                    "remove" => s.config.keys[a as usize] = Binding::default(),
                    "global" => {
                        let b = &mut s.config.keys[a as usize];
                        if b.key == 0 {
                            return;
                        }
                        b.global = !b.global;
                    }
                    _ => return,
                }
            }
        }
        drop(s);
        configure(&c, save);
    });
    c.hotkeys.borrow_mut().config = Config::load();
    c.hotkeys.borrow_mut().register(c.generation);
    fill(c);
    sync(c);
}

fn configure(c: &Controller, save: bool) {
    let mut s = c.hotkeys.borrow_mut();
    if save {
        c.window
            .global::<Hotkeys>()
            .set_save_error(!s.config.save());
    }
    s.register(c.generation);
    drop(s);
    fill(c);
    c.refresh_voice();
}

pub(super) fn language_changed(c: &Controller) {
    fill(c);
}

fn fill(c: &Controller) {
    let ui = c.window.global::<Hotkeys>();
    let s = c.hotkeys.borrow();
    ui.set_invalid(false);
    ui.set_recording(s.recording.map_or(-1, |a| a as i32));
    ui.set_delay(i32::from(s.config.delay));
    ui.set_ptt(s.ptt());
    let find = s
        .config
        .active(Find)
        .filter(|_| !s.listener.failed[Find as usize]);
    c.window
        .global::<LilyFind>()
        .set_shortcut(find.map_or_else(String::new, Binding::label).into());
    let settings = c.window.global::<Settings>();
    if !settings.get_shown() || settings.get_page() != 7 {
        return;
    }
    let rows = ALL.map(|a| {
        let i = a as usize;
        let b = s.config.keys[i];
        let warning = if s.config.conflict(a) {
            t!("Combinación repetida. Elige otra para usar este atajo.")
        } else if s.listener.failed[i] {
            t!("Windows rechazó este atajo. Prueba otra combinación.")
        } else {
            ""
        };
        HotkeyRow {
            title: a.title().into(),
            combo: b.label().into(),
            outside: b.global,
            assigned: b.key != 0,
            warning: warning.into(),
        }
    });
    ui.set_rows(ModelRc::new(VecModel::from(Vec::from(rows))));
}

pub(super) fn focus(c: &Controller, on: bool) {
    let mut s = c.hotkeys.borrow_mut();
    s.focused = on;
    s.mods = 0;
    if on {
        return;
    }
    // Una tecla global mantenida sigue valiendo al cambiar de ventana: solo
    // se sueltan las que escucha esta ventana.
    let local = |a: Action| !s.config.keys[a as usize].global;
    let (talk, silence) = (local(Talk), local(Silence));
    if talk {
        s.delay.stop();
    }
    s.gate.release(talk, silence);
    let recording = s.recording.take().is_some();
    drop(s);
    if recording {
        configure(c, false)
    } else if sync(c) {
        c.refresh_voice()
    }
}

pub(super) fn lock_mic(c: &Controller) {
    let mut s = c.hotkeys.borrow_mut();
    s.cancel();
    s.gate.panic_lock();
}

// Se llama también antes de enviar JoinVoice, para entrar ya en silencio.
pub(super) fn sync(c: &Controller) -> bool {
    let mut s = c.hotkeys.borrow_mut();
    let p = c.panel.borrow();
    let call = p.channel.filter(|_| p.connected);
    let changed = call != s.call;
    if changed {
        s.call = call;
        s.register(c.generation);
    }
    let mute = s.gate.muted(s.ptt());
    c.window.global::<Hotkeys>().set_blocked(s.gate.manual);
    let update = mute != p.mute;
    drop(s);
    drop(p);
    if changed {
        fill(c)
    }
    if update && c.command(UiCommand::SetMute(mute)) {
        c.panel.borrow_mut().mute = mute;
        return true;
    }
    false
}

pub(super) fn manual(c: &Controller) -> bool {
    let mut s = c.hotkeys.borrow_mut();
    if s.ptt() || s.gate.silence {
        s.gate.manual = !s.gate.manual;
        drop(s);
        c.refresh_voice();
        return true;
    }
    let p = c.panel.borrow();
    s.gate.manual = !p.deaf && !p.mute;
    false
}

// Conserva el manejo físico de Ctrl+Mayús+M/D mientras sigan de fábrica.
pub(super) fn factory(c: &Controller, key: char) -> bool {
    let a = if key == 'm' { Mute } else { Deaf };
    c.hotkeys.borrow().config.active(a) == Config::default().active(a)
}

pub(super) fn input(c: &Controller, e: &WindowEvent) -> bool {
    if !matches!(
        e,
        WindowEvent::KeyboardInput { .. }
            | WindowEvent::MouseInput { .. }
            | WindowEvent::ModifiersChanged(_)
    ) {
        return false;
    }
    let mut s = c.hotkeys.borrow_mut();
    if !s.focused {
        return false;
    }
    let (key, pressed, repeat) = match e {
        WindowEvent::ModifiersChanged(m) => {
            let m = m.state();
            let mods = u8::from(m.alt_key())
                | (u8::from(m.control_key()) << 1)
                | (u8::from(m.shift_key()) << 2)
                | (u8::from(m.super_key()) << 3);
            for a in [Talk, Silence] {
                if let Some(b) = s.config.active(a)
                    && !b.global
                    && b.mods & s.mods & !mods != 0
                {
                    defer(c.generation, s.epoch.get(), Event::Release(a));
                }
            }
            s.mods = mods;
            return false;
        }
        WindowEvent::KeyboardInput {
            event,
            is_synthetic: false,
            ..
        } => {
            let Some(scan) = event.physical_key.to_scancode() else {
                return false;
            };
            (
                native::vk(scan),
                event.state == ElementState::Pressed,
                event.repeat,
            )
        }
        WindowEvent::MouseInput { button, state, .. } => {
            let key = match button {
                MouseButton::Back => 5,
                MouseButton::Forward => 6,
                _ => return false,
            };
            (key, *state == ElementState::Pressed, false)
        }
        _ => return false,
    };
    if modifier(key) != 0 {
        return false;
    }
    if let Some(a) = s.recording {
        if !pressed || repeat {
            return true;
        }
        let b = Binding {
            key,
            mods: s.mods,
            global: matches!(a, Panic | Find) || s.config.keys[a as usize].global,
        };
        if key != 27 && !b.valid(a) {
            c.window.global::<Hotkeys>().set_invalid(true);
            return true;
        }
        if key != 27 {
            s.config.keys[a as usize] = b;
        }
        s.recording = None;
        drop(s);
        configure(c, key != 27);
        return true;
    }
    if key == 0 {
        return false;
    }
    let mut handled = false;
    for a in ALL {
        let Some(b) = s.config.active(a) else {
            continue;
        };
        if b.global
            || b.key != key
            || (a.hold() && s.call.is_none())
            || (a == Magnify && !c.video.borrow().screen)
        {
            continue;
        }
        if matches!(a, Mute | Deaf) && Some(b) == Config::default().active(a) {
            continue;
        }
        if pressed && b.mods == s.mods {
            if !repeat {
                defer(c.generation, s.epoch.get(), Event::Press(a));
            }
            handled = true;
        } else if !pressed && a.hold() {
            defer(c.generation, s.epoch.get(), Event::Release(a));
        }
    }
    handled
}

/// Lo que pide cada atajo, para la pantalla de bloqueo.
fn asks(a: Action) -> Act {
    match a {
        Panic => Act::Panic,
        Mute | Talk | Silence => Act::Mic,
        Hang => Act::HangUp,
        Answer => Act::Answer,
        Main => Act::Show,
        _ => Act::Other,
    }
}

fn handle(c: &Controller, event: Event) {
    if crate::guard::hidden() && !matches!(&event, Event::Press(Panic | Main)) {
        return;
    }
    // Soltar pasa siempre: hablar pulsando no se queda abierto.
    if matches!(&event, Event::Press(a) if !space::allows(c, asks(*a))) {
        return;
    }
    let mut s = c.hotkeys.borrow_mut();
    match event {
        Event::Lost => s.cancel(),
        Event::Press(a) if a.hold() && (s.call.is_none() || s.listener.failed[a as usize]) => {
            return;
        }
        // Pulsada justo al perder el foco: nadie avisaría de que se suelta.
        Event::Press(a) if a.hold() && !s.focused && !s.config.keys[a as usize].global => return,
        Event::Press(Talk) => {
            s.delay.stop();
            s.gate.talk = true;
        }
        Event::Release(Talk) if !s.gate.talk || s.delay.running() => return,
        Event::Release(Talk) if s.config.delay > 0 => {
            let generation = c.generation;
            let epoch = s.epoch.get();
            s.delay.start(
                TimerMode::SingleShot,
                Duration::from_millis(s.config.delay.into()),
                move || {
                    if let Some(c) = current().filter(|c| {
                        c.generation == generation && c.hotkeys.borrow().epoch.get() == epoch
                    }) {
                        c.hotkeys.borrow_mut().gate.talk = false;
                        c.refresh_voice();
                    }
                },
            );
            return;
        }
        Event::Release(Talk) => s.gate.talk = false,
        Event::Press(Silence) => s.gate.silence = true,
        Event::Release(Silence) if !s.gate.silence => return,
        Event::Release(Silence) => s.gate.silence = false,
        Event::Press(a) => {
            drop(s);
            run(c, a);
            return;
        }
        Event::Release(_) => return,
    }
    drop(s);
    c.refresh_voice();
}

fn run(c: &Controller, a: Action) {
    let audio = c.window.global::<crate::AudioSettings>();
    match a {
        Panic => super::privacy_ui::panic_key(c),
        Find => crate::music::find_window(),
        Mute => c.shortcut(Shortcut::Mute),
        Deaf => c.shortcut(Shortcut::Deaf),
        Hang => c.hang_up(),
        Answer => {
            let ring = c.ringer.borrow().current();
            if let Some(r) = ring {
                c.answer(r.channel);
            }
        }
        Camera | Screen => {
            let starting = if a == Camera {
                !c.video.borrow().camera
            } else {
                !c.video.borrow().screen
            };
            if starting && (!c.panel.borrow().connected || !c.show_window()) {
                return;
            }
            c.toggle_share(if a == Camera {
                ShareTarget::Camera
            } else {
                ShareTarget::Screen
            });
        }
        Main => {
            if c.visible.get() && !c.window.window().is_minimized() {
                c.revoke_video();
                hide_main();
            } else {
                c.show_window();
            }
        }
        Overlay => c.window.invoke_toggle_call_overlay(),
        Up | Down => {
            let v = (audio.get_output_volume() + if a == Up { 5 } else { -5 }).clamp(0, 200);
            audio.set_output_volume(v);
            audio.invoke_set_output_volume(v);
        }
        Noise => {
            let level = audio.get_noise_level();
            let next = if level == 0 {
                c.hotkeys.borrow().noise.max(1)
            } else {
                c.hotkeys.borrow_mut().noise = level;
                0
            };
            audio.set_noise_level(next);
            audio.invoke_noise_changed(next, audio.get_voice_threshold());
        }
        Game => super::modes_ui::press(c, 0),
        Work => super::modes_ui::press(c, 1),
        Night => super::modes_ui::press(c, 2),
        Back => super::modes_ui::back(c),
        Magnify => {
            if c.video.borrow().screen {
                c.window
                    .global::<crate::ShareOps>()
                    .invoke_toggle_zoom(c.window.global::<crate::Theme>().get_reduce_motion());
            }
        }
        Talk | Silence => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locked_shortcuts_only_touch_the_call_and_the_window() {
        let pass: Vec<Action> = ALL
            .into_iter()
            .filter(|&a| dl_home::lock::allows(true, asks(a)))
            .collect();
        let mut short = vec![Talk, Silence, Mute, Hang, Answer, Panic, Main];
        short.sort_by_key(|&a| ALL.iter().position(|&b| b == a));
        assert_eq!(pass, short);
        for a in [Camera, Screen, Deaf, Overlay, Game, Magnify] {
            assert_eq!(asks(a), Act::Other);
        }
    }
}
