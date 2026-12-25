//! Solo se guardan combinaciones elegidas explícitamente, nunca eventos.
use std::{fs, path::PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Action {
    Mute,
    Deaf,
    Talk,
    Silence,
    Hang,
    Answer,
    Camera,
    Screen,
    Main,
    Overlay,
    Up,
    Down,
    Noise,
    Game,
    Work,
    Night,
    Back,
    Magnify,
    Panic,
    Find,
}
use Action::*;
pub const ALL: [Action; 20] = [
    Mute, Deaf, Talk, Silence, Hang, Answer, Camera, Screen, Main, Overlay, Up, Down, Noise, Game,
    Work, Night, Back, Magnify, Panic, Find,
];
pub const N: usize = ALL.len();

impl Action {
    pub fn hold(self) -> bool {
        matches!(self, Talk | Silence)
    }
    pub fn title(self) -> &'static str {
        match self {
            Mute => t!("Silenciar o activar el micrófono"),
            Deaf => t!("Ensordecer o volver a escuchar"),
            Talk => t!("Pulsar para hablar"),
            Silence => t!("Pulsar para silenciar"),
            Hang => t!("Colgar"),
            Answer => t!("Contestar"),
            Camera => t!("Encender o apagar la cámara"),
            Screen => t!("Compartir pantalla o dejar de compartir"),
            Main => t!("Mostrar u ocultar DisCol"),
            Overlay => t!("Mostrar u ocultar la ventana flotante"),
            Up => t!("Subir el volumen de la llamada"),
            Down => t!("Bajar el volumen de la llamada"),
            Noise => t!("Activar o desactivar la supresión de ruido"),
            Game => t!("Poner o quitar el perfil Juego"),
            Work => t!("Poner o quitar el perfil Trabajo"),
            Night => t!("Poner o quitar el perfil Noche"),
            Magnify => t!("Activar o desactivar la lupa del directo"),
            Panic => t!("Pánico · ocultar y silenciar o volver"),
            Back => t!("Quitar el perfil y volver a lo de antes"),
            Find => t!("Abrir o cerrar el buscador flotante de música"),
        }
    }
}

// Bits de RegisterHotKey: Alt, Ctrl, Mayús y Windows.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Binding {
    pub key: u16,
    pub mods: u8,
    pub global: bool,
}
pub fn modifier(key: u16) -> u8 {
    match key {
        16 | 160 | 161 => 4,
        17 | 162 | 163 => 2,
        18 | 164 | 165 => 1,
        91 | 92 => 8,
        _ => 0,
    }
}
impl Binding {
    pub fn valid(self, a: Action) -> bool {
        self.mods < 16
            && modifier(self.key) == 0
            && self.key != 27
            && (matches!(self.key, 8..=254) || a.hold() && self.mouse())
    }
    pub fn mouse(self) -> bool {
        matches!(self.key, 5 | 6)
    }
    pub fn label(self) -> String {
        if self.key == 0 {
            return t!("Sin asignar").into();
        }
        let mut s = String::new();
        for (bit, name) in [
            (2, "Ctrl + "),
            (4, t!("Mayús + ")),
            (1, "Alt + "),
            (8, t!("Win + ")),
        ] {
            if self.mods & bit != 0 {
                s.push_str(name);
            }
        }
        s.push_str(&native::name(self.key));
        s
    }
    fn reserved(self) -> bool {
        matches!(
            (self.mods, self.key),
            (2, 75 | 70) | (2 | 6, 188 | 187 | 189 | 48 | 107 | 109) | (1 | 5, 38 | 40)
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Config {
    pub keys: [Binding; N],
    pub delay: u16,
}
impl Default for Config {
    fn default() -> Self {
        let mut keys = [Binding::default(); N];
        for (a, key) in [(Mute, 77), (Deaf, 68)] {
            keys[a as usize] = Binding {
                key,
                mods: 6,
                global: false,
            };
        }
        keys[Magnify as usize] = Binding {
            key: 76,
            mods: 3,
            global: false,
        };
        Self { keys, delay: 200 }
    }
}
impl Config {
    pub fn conflict(&self, a: Action) -> bool {
        let b = self.keys[a as usize];
        b.key != 0
            && (b.reserved()
                || ALL.iter().any(|&other| {
                    let x = self.keys[other as usize];
                    other != a && x.key == b.key && x.mods == b.mods
                }))
    }
    pub fn active(&self, a: Action) -> Option<Binding> {
        let b = self.keys[a as usize];
        (b.key != 0 && !self.conflict(a)).then_some(b)
    }
    // Teclado y ratón se registran por separado. Un botón con modificadores
    // también necesita recibir la liberación de Ctrl, Alt, Mayús o Windows.
    fn raw_devices(&self, call: bool) -> [bool; 2] {
        let mut devices = [false; 2];
        if call {
            for a in [Talk, Silence] {
                if let Some(b) = self.active(a).filter(|b| b.global) {
                    devices[usize::from(b.mouse())] = true;
                    devices[0] |= b.mods != 0;
                }
            }
        }
        devices
    }
    fn parse(s: &str) -> Self {
        let mut p = Self::default();
        for line in s.lines() {
            let Some((name, value)) = line.trim().split_once('=') else {
                continue;
            };
            if name == "delay" {
                if let Ok(n) = value.parse::<u16>() {
                    p.delay = n.min(500);
                }
                continue;
            }
            let Some(a) = ALL.into_iter().find(|a| format!("{a:?}") == name) else {
                continue;
            };
            let mut parts = value.split(',');
            if let (Some(Ok(key)), Some(Ok(mods)), Some(g @ ("0" | "1")), None) = (
                parts.next().map(str::parse),
                parts.next().map(str::parse),
                parts.next(),
                parts.next(),
            ) {
                let b = Binding {
                    key,
                    mods,
                    global: g == "1",
                };
                if b.valid(a) || b == Binding::default() {
                    p.keys[a as usize] = b;
                }
            }
        }
        p
    }
    fn text(&self) -> String {
        let mut s = format!("delay={}\n", self.delay);
        for (a, b) in ALL.into_iter().zip(self.keys) {
            s.push_str(&format!(
                "{a:?}={},{},{}\n",
                b.key,
                b.mods,
                u8::from(b.global)
            ));
        }
        s
    }
    fn path() -> Option<PathBuf> {
        Some(
            PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
                .join("DiscordLigero")
                .join("atajos.ini"),
        )
    }
    pub fn load() -> Self {
        if !crate::prefs::is_volatile()
            && let Some(path) = Self::path()
            && let Ok(s) = fs::read_to_string(path)
        {
            return Self::parse(&s);
        }
        Self::default()
    }
    pub fn save(&self) -> bool {
        if crate::prefs::is_volatile() {
            return true;
        }
        let Some(path) = Self::path() else {
            return false;
        };
        fs::create_dir_all(path.parent().unwrap())
            .and_then(|_| fs::write(path, self.text()))
            .is_ok()
    }
}

/// El silencio manual tiene prioridad sobre las dos teclas mantenidas.
#[derive(Default)]
pub struct Gate {
    pub talk: bool,
    pub silence: bool,
    pub manual: bool,
}
impl Gate {
    pub fn panic_lock(&mut self) {
        self.cancel();
        self.manual = true;
    }
    pub fn muted(&self, ptt: bool) -> bool {
        self.manual || self.silence || (ptt && !self.talk)
    }
    pub fn cancel(&mut self) {
        self.release(true, true);
    }
    /// Suelta solo las teclas mantenidas que se indican.
    pub fn release(&mut self, talk: bool, silence: bool) {
        self.talk &= !talk;
        self.silence &= !silence;
    }
}

#[derive(Clone, Copy)]
pub enum Event {
    Press(Action),
    Release(Action),
    Lost,
}

#[cfg(windows)]
pub mod native {
    use super::*;
    use std::{cell::Cell, ptr::null_mut};
    use windows_sys::Win32::{
        Foundation::*,
        UI::{
            Input::{KeyboardAndMouse::*, *},
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    };

    pub fn vk(scan: u32) -> u16 {
        unsafe { MapVirtualKeyW(scan, MAPVK_VSC_TO_VK_EX) as u16 }
    }
    pub fn name(key: u16) -> String {
        match key {
            5 => return t!("Ratón 4").into(),
            6 => return t!("Ratón 5").into(),
            48..=57 | 65..=90 => return char::from(key as u8).to_string(),
            _ => {}
        }
        let mut buf = [0; 64];
        unsafe {
            let sc = MapVirtualKeyW(key.into(), MAPVK_VK_TO_VSC_EX);
            let bits = ((sc & 255) << 16) | (u32::from(sc > 255) << 24);
            let n = GetKeyNameTextW(bits as i32, buf.as_mut_ptr(), 64);
            if n > 0 {
                return String::from_utf16_lossy(&buf[..n as usize]);
            }
        }
        format!("VK {key}")
    }

    // Ventana propia: Slint destruye el HWND principal al ir a la bandeja.
    #[derive(Default)]
    pub struct Listener {
        hwnd: HWND,
        raw: [bool; 2],
        pub failed: [bool; N],
        registered: [bool; N],
        sink: Option<Box<Sink>>,
    }
    struct Sink {
        send: Box<dyn Fn(Event)>,
        holds: [Option<Binding>; 2],
        down: Cell<[bool; 2]>,
    }
    impl Sink {
        fn input(&self, key: u16, pressed: bool) {
            let mut down = self.down.get();
            for (i, a) in [Talk, Silence].into_iter().enumerate() {
                let Some(b) = self.holds[i] else { continue };
                if !pressed && modifier(key) & b.mods != 0 && down[i] {
                    (self.send)(Event::Release(a));
                }
                if b.key != key || down[i] == pressed {
                    continue;
                }
                down[i] = pressed;
                if !pressed {
                    (self.send)(Event::Release(a));
                } else {
                    // Solo al pulsar la tecla elegida, sin sondeo.
                    let mut mods = 0;
                    for v in [16, 17, 18, 91, 92] {
                        if unsafe { GetAsyncKeyState(v) } < 0 {
                            mods |= modifier(v as u16);
                        }
                    }
                    if mods == b.mods {
                        (self.send)(Event::Press(a));
                    }
                }
            }
            self.down.set(down);
        }
    }
    unsafe extern "system" fn proc(
        h: HWND,
        msg: u32,
        w: WPARAM,
        l: LPARAM,
        id: usize,
        data: usize,
    ) -> LRESULT {
        // El Box vive hasta retirar la subclase. Nunca se modifica la entrada.
        unsafe {
            let sink = &*(data as *const Sink);
            match msg {
                WM_HOTKEY => {
                    if let Some(&a) = ALL.get(w) {
                        (sink.send)(Event::Press(a));
                    }
                }
                WM_INPUT_DEVICE_CHANGE if w == GIDC_REMOVAL as usize => {
                    sink.down.set([false; 2]);
                    (sink.send)(Event::Lost);
                }
                WM_DEVICECHANGE if w == 0x0007 => (sink.send)(Event::Lost),
                WM_INPUT => {
                    let mut r = RAWINPUT::default();
                    let mut size = size_of::<RAWINPUT>() as u32;
                    if GetRawInputData(
                        l as _,
                        RID_INPUT,
                        (&raw mut r).cast(),
                        &mut size,
                        size_of::<RAWINPUTHEADER>() as u32,
                    ) == u32::MAX
                    {
                        (sink.send)(Event::Lost);
                    } else if r.header.dwType == RIM_TYPEKEYBOARD {
                        let k = r.data.keyboard;
                        sink.input(k.VKey, k.Flags & RI_KEY_BREAK as u16 == 0);
                    } else if r.header.dwType == RIM_TYPEMOUSE {
                        let flags = r.data.mouse.Anonymous.Anonymous.usButtonFlags as u32;
                        for (key, bit) in [(5, RI_MOUSE_BUTTON_4_DOWN), (6, RI_MOUSE_BUTTON_5_DOWN)]
                        {
                            if flags & bit != 0 {
                                sink.input(key, true)
                            }
                            if flags & (bit << 1) != 0 {
                                sink.input(key, false)
                            }
                        }
                    }
                }
                WM_NCDESTROY => {
                    RemoveWindowSubclass(h, Some(proc), id);
                }
                _ => {}
            }
            DefSubclassProc(h, msg, w, l)
        }
    }
    fn raw(h: HWND, mouse: bool) -> bool {
        let d = RAWINPUTDEVICE {
            usUsagePage: 1,
            usUsage: if mouse { 2 } else { 6 },
            dwFlags: if h.is_null() {
                RIDEV_REMOVE
            } else {
                RIDEV_INPUTSINK | RIDEV_DEVNOTIFY
            },
            hwndTarget: h,
        };
        unsafe { RegisterRawInputDevices(&d, 1, size_of::<RAWINPUTDEVICE>() as u32) != 0 }
    }
    impl Listener {
        pub fn start(&mut self, p: &Config, call: bool, send: impl Fn(Event) + 'static) {
            let wanted = |a: Action| {
                p.active(a)
                    .filter(|b| if a.hold() { call } else { b.global })
            };
            if !ALL.into_iter().any(|a| wanted(a).is_some()) {
                return;
            }
            let holds = [Talk, Silence].map(|a| wanted(a).filter(|b| b.global));
            let sink = Box::new(Sink {
                send: Box::new(send),
                holds,
                down: Cell::default(),
            });
            unsafe {
                let h = CreateWindowExW(
                    WS_EX_TOOLWINDOW,
                    windows_sys::w!("STATIC"),
                    null_mut(),
                    WS_POPUP,
                    0,
                    0,
                    0,
                    0,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    null_mut(),
                );
                if h.is_null()
                    || SetWindowSubclass(h, Some(proc), 1, (&*sink as *const Sink) as usize) == 0
                {
                    if !h.is_null() {
                        DestroyWindow(h);
                    }
                    self.failed = ALL.map(|a| wanted(a).is_some());
                    return;
                }
                self.hwnd = h;
                self.sink = Some(sink);
                for (i, needed) in p.raw_devices(call).into_iter().enumerate() {
                    self.raw[i] = needed && raw(h, i == 1);
                }
                for a in ALL {
                    let Some(b) = wanted(a) else { continue };
                    let i = a as usize;
                    if !a.hold() {
                        self.registered[i] = RegisterHotKey(
                            h,
                            i as i32,
                            u32::from(b.mods) | MOD_NOREPEAT,
                            b.key.into(),
                        ) != 0;
                        self.failed[i] = !self.registered[i];
                    } else if b.global {
                        self.failed[i] =
                            !self.raw[usize::from(b.mouse())] || (b.mods != 0 && !self.raw[0]);
                    }
                }
            }
        }
    }
    impl Drop for Listener {
        fn drop(&mut self) {
            if self.hwnd.is_null() {
                return;
            }
            unsafe {
                for (i, &on) in self.registered.iter().enumerate() {
                    if on {
                        UnregisterHotKey(self.hwnd, i as i32);
                    }
                }
                for (i, &on) in self.raw.iter().enumerate() {
                    if on {
                        raw(null_mut(), i == 1);
                    }
                }
                RemoveWindowSubclass(self.hwnd, Some(proc), 1);
                DestroyWindow(self.hwnd);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn panic_blocks_even_global_talk_after_focus_returns() {
        let mut gate = Gate {
            talk: true,
            ..Default::default()
        };
        gate.panic_lock();
        assert!(!gate.talk);
        gate.release(true, true);
        gate.talk = true;
        assert!(gate.muted(true) && gate.muted(false));
    }
    #[test]
    fn defaults_and_damaged_ini() {
        assert_eq!(Config::default().active(Panic), None);
        assert_eq!(Config::default().active(Find), None);
        let panic = Config::parse("Panic=80,3,1");
        assert!(panic.active(Panic).unwrap().global);
        assert_eq!(Config::parse(&panic.text()), panic);
        let p = Config::parse("delay=999\nMute=4,0,1\nTalk=5,0,1\nDeaf=65,16,1\nNoise=65,0,yes\n?");
        assert_eq!(p.delay, 500);
        assert_eq!(p.active(Mute), Config::default().active(Mute));
        assert!(p.active(Talk).unwrap().mouse());
        assert_eq!(p.active(Noise), None);
        assert_eq!(Config::parse(&p.text()), p);
        assert_eq!(Config::default().delay, 200);
        assert_eq!(
            p.active(Magnify),
            Some(Binding {
                key: 76,
                mods: 3,
                global: false
            })
        );
        assert!(Config::default().keys.iter().all(|b| !b.global));
    }
    #[test]
    fn removal_and_factory_reset() {
        let p = Config::parse("Mute=0,0,0\nTalk=66,2,0\ndelay=0");
        assert!(p.active(Mute).is_none());
        assert_eq!(p.delay, 0);
        assert_eq!(Config::parse(&p.text()), p);
        assert_eq!(Config::default().active(Mute).unwrap().mods, 6);
    }
    #[test]
    fn duplicates_disable_both_scopes() {
        let p = Config::parse("Talk=77,6,1\nUp=75,2,0");
        assert!(p.conflict(Mute) && p.conflict(Talk) && p.conflict(Up));
        assert!(p.active(Talk).is_none());
        assert!(p.active(Deaf).is_some());
    }
    #[test]
    fn raw_input_only_during_calls_with_global_holds() {
        let p = Config::parse("Talk=5,0,1\nSilence=32,0,0\nHang=72,2,1");
        assert_eq!(p.raw_devices(false), [false, false]);
        assert_eq!(p.raw_devices(true), [false, true]);
        assert_eq!(Config::parse("Talk=6,2,1").raw_devices(true), [true, true]);
        assert_eq!(
            Config::parse("Talk=65,0,1").raw_devices(true),
            [true, false]
        );
        assert_eq!(
            Config::parse("Talk=65,0,0").raw_devices(true),
            [false, false]
        );
        assert_eq!(
            Config::parse("Talk=77,6,1").raw_devices(true),
            [false, false]
        );
    }
    #[test]
    fn a_global_hold_survives_a_window_change() {
        let mut g = Gate {
            talk: true,
            silence: true,
            ..Gate::default()
        };
        g.release(false, true);
        assert!(g.talk && !g.silence && !g.muted(true));
        g.release(true, false);
        assert!(g.muted(true));
    }
    #[test]
    fn silence_wins_and_focus_loss_closes() {
        let mut g = Gate::default();
        assert!(g.muted(true));
        g.talk = true;
        assert!(!g.muted(true));
        g.silence = true;
        assert!(g.muted(true));
        g.cancel();
        assert!(g.muted(true));
        g.manual = true;
        g.talk = true;
        assert!(g.muted(true) && g.muted(false));
    }
}
