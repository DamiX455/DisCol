//! Bajar las demás aplicaciones mientras alguien habla en la llamada.
//!
//! Apagado de fábrica. Encendido, un hilo vive solo mientras hay algo
//! bajado: baja suave, espera a que se callen, sube suave y devuelve el
//! volumen exacto que había. Antes de tocar nada apunta en disco lo que hay
//! que devolver; si la app muere a medias, se devuelve al arrancar.
//!
//! Los programas de [`crate::extras::never`] (Epic, Rocket League,
//! antitrampas…) se descartan por su nombre, que sale de la lista de
//! procesos de Windows: no se abre su proceso ni se pide su volumen. Con
//! Rocket League o su antitrampas abiertos no se enumera nada.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::prefs;

const FILE: &str = "bajar.ini";
/// Lo que falta por devolver.
const PENDING: &str = "volumenes.ini";
const TICK: Duration = Duration::from_millis(20);
/// De todo a bajado, y al revés.
const DOWN: f32 = 0.18;
const UP: f32 = 0.7;
/// Silencio que se espera antes de volver a subir.
const HOLD: f32 = 0.9;
/// Cada cuánto se buscan programas nuevos.
const SCAN: f32 = 3.;
const EPS: f32 = 0.004;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prefs {
    pub on: bool,
    /// Cuánto se baja, en % (10–100).
    pub amount: u8,
    /// Solo este programa (`juego.exe`); vacío: todos.
    pub only: String,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            on: false,
            amount: 60,
            only: String::new(),
        }
    }
}

impl Prefs {
    fn parse(s: &str) -> Self {
        let mut p = Prefs::default();
        for (k, v) in s.lines().filter_map(|l| l.split_once('=')) {
            match (k.trim(), v.trim()) {
                ("activo", v) => p.on = v == "1",
                ("baja", v) => {
                    if let Ok(n) = v.parse::<u8>() {
                        p.amount = n.clamp(10, 100);
                    }
                }
                ("solo", v) if !crate::extras::never(v) => p.only = v.into(),
                _ => {}
            }
        }
        p
    }

    fn text(&self) -> String {
        format!(
            "activo={}\nbaja={}\nsolo={}\n",
            u8::from(self.on),
            self.amount,
            self.only
        )
    }

    /// ¿Se baja este programa?
    fn wants(&self, exe: &str) -> bool {
        !exe.is_empty()
            && !crate::extras::never(exe)
            && !exe.to_lowercase().starts_with("discol")
            // LilyMusic tiene su propio ajuste.
            && !exe.eq_ignore_ascii_case("lily-engine.exe")
            && (self.only.is_empty() || self.only.eq_ignore_ascii_case(exe))
    }
}

static PREFS: Mutex<Option<Prefs>> = Mutex::new(None);

pub fn get() -> Prefs {
    PREFS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get_or_insert_with(|| {
            prefs::read(FILE)
                .map(|s| Prefs::parse(&s))
                .unwrap_or_default()
        })
        .clone()
}

pub fn set(p: Prefs) {
    prefs::save(FILE, &p.text());
    *PREFS.lock().unwrap_or_else(|e| e.into_inner()) = Some(p);
}

// ------------------------------------------------------------------ lógica

/// El volumen de los demás programas. Las sesiones se nombran con el texto
/// que Windows les da, que no cambia aunque el programa se reinicie.
trait Board {
    /// (sesión, programa) de lo que suena ahora.
    fn sessions(&mut self) -> Vec<(String, String)>;
    fn volume(&mut self, session: &str) -> Option<f32>;
    fn set_volume(&mut self, session: &str, volume: f32) -> bool;
}

#[derive(Debug, Clone, PartialEq)]
struct Held {
    session: String,
    /// El volumen del usuario.
    original: f32,
    /// El último que pusimos: si ya no es ese, lo cambió el usuario.
    last: f32,
}

/// Líneas `original,mínimo,sesión` de lo que falta por devolver.
fn pending_text(held: &[Held], floor: f32) -> String {
    held.iter()
        .map(|h| format!("{},{},{}\n", h.original, h.original * floor, h.session))
        .collect()
}

fn parse_pending(s: &str) -> Vec<(f32, f32, String)> {
    s.lines()
        .filter_map(|l| {
            let mut p = l.splitn(3, ',');
            let volume =
                |t: Option<&str>| t?.parse::<f32>().ok().filter(|v| (0. ..=1.).contains(v));
            let (original, low) = (volume(p.next())?, volume(p.next())?);
            Some((original, low, p.next()?.to_owned()))
        })
        .collect()
}

/// Devuelve lo que quedó a medias. Lo que el usuario movió después se queda
/// como esté; lo que no suena ahora sigue pendiente (se devuelve el texto).
fn restore(board: &mut impl Board, pending: &str) -> String {
    let mut left = String::new();
    for (original, low, session) in parse_pending(pending) {
        match board.volume(&session) {
            Some(now) if now < original - EPS && now > low - EPS => {
                board.set_volume(&session, original);
            }
            Some(_) => {}
            // No suena ahora.
            None => left.push_str(&format!("{original},{low},{session}\n")),
        }
    }
    left
}

#[derive(Default)]
struct Ducker {
    held: Vec<Held>,
    /// 0: volumen normal; 1: bajado del todo.
    depth: f32,
    quiet: f32,
    scan: f32,
}

impl Ducker {
    /// Un paso de `dt` segundos. `save` apunta lo pendiente antes de tocar
    /// nada. `false`: todo devuelto, se acabó.
    fn step(
        &mut self,
        board: &mut impl Board,
        p: &Prefs,
        talking: bool,
        dt: f32,
        save: &mut impl FnMut(&[Held], f32),
    ) -> bool {
        let floor = 1. - f32::from(p.amount.min(100)) / 100.;
        self.quiet = if talking { 0. } else { self.quiet + dt };
        let down = p.on && self.quiet < HOLD;
        self.scan -= dt;
        if down && self.scan <= 0. {
            self.scan = SCAN;
            let mut added = false;
            for (session, exe) in board.sessions() {
                if p.wants(&exe)
                    && !self.held.iter().any(|h| h.session == session)
                    && let Some(v) = board.volume(&session)
                    && v > EPS
                {
                    self.held.push(Held {
                        session,
                        original: v,
                        last: v,
                    });
                    added = true;
                }
            }
            if added {
                save(&self.held, floor);
            }
        }
        let target = if down { 1. } else { 0. };
        let step = if down { dt / DOWN } else { dt / UP };
        self.depth += (target - self.depth).clamp(-step, step);
        // Arranca y frena suave.
        let d = self.depth * self.depth * (3. - 2. * self.depth);
        let gain = 1. - d * (1. - floor);
        let before = self.held.len();
        self.held.retain_mut(|h| {
            let Some(now) = board.volume(&h.session) else {
                // Se cerró bajado: sigue apuntado en el disco.
                return true;
            };
            if (now - h.last).abs() > EPS {
                return false;
            }
            let wanted = if self.depth <= 0. {
                h.original
            } else {
                h.original * gain
            };
            if wanted != h.last && board.set_volume(&h.session, wanted) {
                h.last = wanted;
            }
            true
        });
        if self.held.len() != before {
            save(&self.held, floor);
        }
        self.depth > 0. || down
    }

    /// Devuelve todo ahora mismo; lo que no se pueda sigue apuntado en el
    /// disco.
    fn release(&mut self, board: &mut impl Board) {
        for h in self.held.drain(..) {
            if board
                .volume(&h.session)
                .is_some_and(|now| (now - h.last).abs() <= EPS)
            {
                board.set_volume(&h.session, h.original);
            }
        }
    }
}

// -------------------------------------------------------------------- hilo

static TALKING: AtomicBool = AtomicBool::new(false);
static CLOSING: AtomicBool = AtomicBool::new(false);
static WORKER: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

fn worker() -> MutexGuard<'static, Option<JoinHandle<()>>> {
    WORKER.lock().unwrap_or_else(|p| p.into_inner())
}

/// Alguien (que no somos nosotros) empezó a hablar, o ya no habla nadie.
pub fn speaking(on: bool) {
    // Las pruebas y la app falsa nunca tocan el volumen de nadie.
    if TALKING.swap(on, Ordering::Relaxed) == on || !on || prefs::is_volatile() || !get().on {
        return;
    }
    let mut w = worker();
    if w.as_ref().is_some_and(|j| !j.is_finished()) {
        return;
    }
    *w = std::thread::Builder::new()
        .name("bajar-juego".into())
        .spawn(run)
        .ok();
}

/// Cerrando: devuelve los volúmenes antes de salir.
pub fn shutdown() {
    CLOSING.store(true, Ordering::Relaxed);
    let Some(j) = worker().take() else { return };
    let start = Instant::now();
    while !j.is_finished() && start.elapsed() < Duration::from_secs(1) {
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Al arrancar: lo que una salida a medias dejó bajado.
pub fn recover() {
    if prefs::read(PENDING).is_none_or(|s| s.trim().is_empty()) {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("volumenes".into())
        .spawn(|| {
            if let Some(mut board) = native::Windows::open() {
                settle(&mut board);
            }
        });
}

/// Devuelve lo pendiente del disco y apunta lo que siga faltando.
fn settle(board: &mut impl Board) {
    let old = prefs::read(PENDING).unwrap_or_default();
    let left = restore(board, &old);
    if left.is_empty() {
        if let Some(path) = prefs::file(PENDING) {
            let _ = std::fs::remove_file(path);
        }
    } else {
        prefs::save(PENDING, &left);
    }
}

fn run() {
    let Some(mut board) = native::Windows::open() else {
        return;
    };
    settle(&mut board);
    // Lo de programas que hoy no suenan no se pierde al apuntar lo nuevo.
    let older = prefs::read(PENDING).unwrap_or_default();
    let mut save = |held: &[Held], floor: f32| {
        prefs::save(PENDING, &(older.clone() + &pending_text(held, floor)))
    };
    let mut d = Ducker::default();
    let mut last = Instant::now();
    loop {
        let dt = last.elapsed().as_secs_f32().min(0.1);
        last = Instant::now();
        let p = get();
        let talking = TALKING.load(Ordering::Relaxed);
        if CLOSING.load(Ordering::Relaxed) || !d.step(&mut board, &p, talking, dt, &mut save) {
            d.release(&mut board);
            settle(&mut board);
            return;
        }
        std::thread::sleep(TICK);
    }
}

/// Programas que suenan ahora y se podrían bajar, para elegir uno.
/// Bloquea unos milisegundos: nunca en el hilo de la interfaz.
pub fn programs() -> Vec<String> {
    if prefs::is_volatile() {
        return vec!["juego.exe".into(), "musica.exe".into()];
    }
    let all = Prefs::default();
    let mut names: Vec<String> = native::Windows::open()
        .map(|mut b| b.sessions())
        .unwrap_or_default()
        .into_iter()
        .map(|s| s.1)
        .filter(|exe| all.wants(exe))
        .collect();
    names.sort_by_key(|n| n.to_lowercase());
    names.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    names
}

/// Rocket League o su antitrampas: mientras exista, ni se enumera.
fn hands_off(exe: &str) -> bool {
    let exe = exe.to_lowercase();
    exe.starts_with("rocketleague") || exe.starts_with("easyanticheat")
}

#[cfg(windows)]
mod native {
    use super::Board;
    use windows::Win32::Media::Audio::{
        DEVICE_STATE_ACTIVE, IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator,
        ISimpleAudioVolume, MMDeviceEnumerator, eRender,
    };
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
        CoUninitialize,
    };
    use windows::core::Interface;

    pub struct Windows {
        /// Las sesiones de la última búsqueda. Van antes que `_com`: se
        /// sueltan antes.
        found: Vec<(String, ISimpleAudioVolume)>,
        /// Lo que dio la última búsqueda.
        last: Vec<(String, String)>,
        devices: IMMDeviceEnumerator,
        own: u32,
        _com: Com,
    }

    struct Com;
    impl Drop for Com {
        fn drop(&mut self) {
            // SAFETY: empareja el CoInitializeEx correcto de este hilo.
            unsafe { CoUninitialize() };
        }
    }

    impl Windows {
        pub fn open() -> Option<Self> {
            Self::ignoring(std::process::id())
        }

        /// `own`: el proceso que no se cuenta (nosotros).
        pub fn ignoring(own: u32) -> Option<Self> {
            // SAFETY: COM en un hilo propio; se cierra al soltar `Com`.
            unsafe {
                CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()?;
                let com = Com;
                let devices = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
                let mut board = Self {
                    found: Vec::new(),
                    last: Vec::new(),
                    devices,
                    own,
                    _com: com,
                };
                board.sessions();
                Some(board)
            }
        }

        fn scan(
            &mut self,
            names: &[(u32, String)],
        ) -> windows::core::Result<Vec<(String, String)>> {
            let mut out = Vec::new();
            // SAFETY: interfaces vivas mientras se usan; el texto de la
            // sesión se copia y se libera aquí mismo.
            unsafe {
                let list = self
                    .devices
                    .EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
                for d in 0..list.GetCount()? {
                    // Un altavoz que falla no tapa a los demás.
                    let Ok(sessions) = list
                        .Item(d)
                        .and_then(|d| d.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None))
                        .and_then(|m| m.GetSessionEnumerator())
                    else {
                        continue;
                    };
                    for i in 0..sessions.GetCount().unwrap_or(0) {
                        let Ok(control) = sessions
                            .GetSession(i)
                            .and_then(|s| s.cast::<IAudioSessionControl2>())
                        else {
                            continue;
                        };
                        let pid = control.GetProcessId().unwrap_or(0);
                        if pid == 0 || pid == self.own || control.IsSystemSoundsSession().0 == 0 {
                            continue;
                        }
                        // Sin nombre no se sabe qué es: no se toca. Los
                        // prohibidos no pasan de aquí.
                        let Some(exe) = names.iter().find(|n| n.0 == pid).map(|n| &n.1) else {
                            continue;
                        };
                        if crate::extras::never(exe) {
                            continue;
                        }
                        let (Ok(id), Ok(volume)) = (
                            control.GetSessionIdentifier(),
                            control.cast::<ISimpleAudioVolume>(),
                        ) else {
                            continue;
                        };
                        let key = id
                            .to_string()
                            .unwrap_or_default()
                            .replace(['\r', '\n'], " ");
                        CoTaskMemFree(Some(id.0 as _));
                        if key.is_empty() {
                            continue;
                        }
                        self.found.push((key.clone(), volume));
                        if !out.iter().any(|(k, _)| *k == key) {
                            out.push((key, exe.clone()));
                        }
                    }
                }
            }
            Ok(out)
        }
    }

    impl Board for Windows {
        fn sessions(&mut self) -> Vec<(String, String)> {
            let names = names();
            // Con el juego abierto no se mira la lista de sonidos: lo ya
            // encontrado basta para devolver lo que se bajó.
            if names.iter().any(|n| super::hands_off(&n.1)) {
                return self.last.clone();
            }
            self.found.clear();
            self.last = self.scan(&names).unwrap_or_default();
            self.last.clone()
        }

        fn volume(&mut self, session: &str) -> Option<f32> {
            let v = &self.found.iter().find(|f| f.0 == session)?.1;
            // SAFETY: interfaz viva de esta misma búsqueda.
            unsafe { v.GetMasterVolume().ok() }
        }

        fn set_volume(&mut self, session: &str, volume: f32) -> bool {
            let mut ok = false;
            // Un programa puede tener varias sesiones con el mismo nombre.
            for (_, v) in self.found.iter().filter(|f| f.0 == session) {
                // SAFETY: como arriba; sin contexto de evento.
                ok |= unsafe { v.SetMasterVolume(volume.clamp(0., 1.), std::ptr::null()) }.is_ok();
            }
            ok
        }
    }

    /// (proceso, programa) de una instantánea: no abre ninguno.
    fn names() -> Vec<(u32, String)> {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        };
        let mut out = Vec::new();
        // SAFETY: instantánea de la tabla de procesos con un solo dueño; `e`
        // lleva su tamaño.
        unsafe {
            let h = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if h == INVALID_HANDLE_VALUE || h.is_null() {
                return out;
            }
            let h = OwnedHandle::from_raw_handle(h);
            let mut e = PROCESSENTRY32W {
                dwSize: size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            let mut more = Process32FirstW(h.as_raw_handle(), &mut e) != 0;
            while more {
                let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
                out.push((e.th32ProcessID, String::from_utf16_lossy(&e.szExeFile[..n])));
                more = Process32NextW(h.as_raw_handle(), &mut e) != 0;
            }
        }
        out
    }
}

#[cfg(not(windows))]
mod native {
    pub struct Windows;
    impl Windows {
        pub fn open() -> Option<Self> {
            None
        }
    }
    impl super::Board for Windows {
        fn sessions(&mut self) -> Vec<(String, String)> {
            Vec::new()
        }
        fn volume(&mut self, _: &str) -> Option<f32> {
            None
        }
        fn set_volume(&mut self, _: &str, _: f32) -> bool {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Fake {
        list: Vec<(String, String, f32)>,
        touched: Vec<String>,
    }
    impl Fake {
        fn new(list: &[(&str, f32)]) -> Self {
            Fake {
                list: list
                    .iter()
                    .map(|(exe, v)| (format!("s|{exe}"), (*exe).into(), *v))
                    .collect(),
                touched: Vec::new(),
            }
        }
        fn at(&self, exe: &str) -> f32 {
            self.list.iter().find(|s| s.1 == exe).unwrap().2
        }
    }
    impl Board for Fake {
        fn sessions(&mut self) -> Vec<(String, String)> {
            self.list
                .iter()
                .map(|s| (s.0.clone(), s.1.clone()))
                .collect()
        }
        fn volume(&mut self, session: &str) -> Option<f32> {
            self.list.iter().find(|s| s.0 == session).map(|s| s.2)
        }
        fn set_volume(&mut self, session: &str, volume: f32) -> bool {
            self.touched.push(session.into());
            let s = self.list.iter_mut().find(|s| s.0 == session);
            s.map(|s| s.2 = volume).is_some()
        }
    }

    fn on() -> Prefs {
        Prefs {
            on: true,
            amount: 75,
            only: String::new(),
        }
    }

    /// `seconds` a 50 pasos por segundo; devuelve lo apuntado y si sigue.
    fn run_for(
        d: &mut Ducker,
        b: &mut Fake,
        p: &Prefs,
        talk: bool,
        seconds: f32,
    ) -> (String, bool) {
        let mut saved = String::new();
        let mut alive = true;
        for _ in 0..(seconds * 50.) as usize {
            alive = d.step(b, p, talk, 0.02, &mut |h, f| saved = pending_text(h, f));
        }
        (saved, alive)
    }

    #[test]
    fn goes_down_softly_and_back_to_the_exact_volume() {
        let mut b = Fake::new(&[("juego.exe", 0.83), ("musica.exe", 0.4)]);
        let mut d = Ducker::default();
        let p = on();
        let mut before = 0.83;
        let mut drop_max = 0f32;
        for _ in 0..25 {
            d.step(&mut b, &p, true, 0.02, &mut |_, _| ());
            drop_max = drop_max.max(before - b.at("juego.exe"));
            before = b.at("juego.exe");
        }
        assert!(drop_max < 0.15, "salto {drop_max}");
        assert!((b.at("juego.exe") - 0.83 * 0.25).abs() < 1e-4);
        assert!((b.at("musica.exe") - 0.1).abs() < 1e-4);
        // Una pausa corta entre frases no lo sube.
        run_for(&mut d, &mut b, &p, false, 0.5);
        assert!((b.at("musica.exe") - 0.1).abs() < 1e-4);
        let (_, alive) = run_for(&mut d, &mut b, &p, false, 2.);
        assert!(!alive);
        assert_eq!((b.at("juego.exe"), b.at("musica.exe")), (0.83, 0.4));
        assert!(d.held.iter().all(|h| h.last == h.original));
    }

    #[test]
    fn forbidden_programs_are_never_touched() {
        let names = [
            "RocketLeague.exe",
            "EpicGamesLauncher.exe",
            "EpicWebHelper.exe",
            "EasyAntiCheat_EOS.exe",
            "DisCol.exe",
            "",
        ];
        let mut b = Fake::new(&names.map(|n| (n, 0.9)));
        let mut p = on();
        run_for(&mut Ducker::default(), &mut b, &p, true, 1.);
        p.only = "RocketLeague.exe".into();
        run_for(&mut Ducker::default(), &mut b, &p, true, 1.);
        assert!(b.touched.is_empty(), "{:?}", b.touched);
        // Ni siquiera se pueden elegir.
        assert_eq!(Prefs::parse("solo=RocketLeague.exe").only, "");
    }

    #[test]
    fn nothing_is_listed_next_to_the_game() {
        for exe in [
            "RocketLeague.exe",
            "EasyAntiCheat_EOS.exe",
            "EasyAntiCheat.exe",
        ] {
            assert!(hands_off(exe), "{exe}");
        }
        assert!(!hands_off("EpicGamesLauncher.exe") && !hands_off("musica.exe"));
    }

    #[test]
    fn only_the_chosen_program() {
        let mut b = Fake::new(&[("juego.exe", 1.), ("musica.exe", 1.)]);
        let p = Prefs {
            only: "JUEGO.exe".into(),
            ..on()
        };
        run_for(&mut Ducker::default(), &mut b, &p, true, 1.);
        assert!(b.at("juego.exe") < 0.3);
        assert_eq!(b.at("musica.exe"), 1.);
    }

    #[test]
    fn a_volume_the_user_moves_is_theirs() {
        let mut b = Fake::new(&[("juego.exe", 1.)]);
        let mut d = Ducker::default();
        run_for(&mut d, &mut b, &on(), true, 1.);
        b.list[0].2 = 0.6;
        run_for(&mut d, &mut b, &on(), true, 0.1);
        run_for(&mut d, &mut b, &on(), false, 3.);
        assert_eq!(b.at("juego.exe"), 0.6);
    }

    #[test]
    fn hanging_up_or_turning_it_off_gives_it_back() {
        let mut b = Fake::new(&[("juego.exe", 0.7)]);
        let mut d = Ducker::default();
        run_for(&mut d, &mut b, &on(), true, 0.1);
        assert!(b.at("juego.exe") < 0.7);
        d.release(&mut b);
        assert_eq!(b.at("juego.exe"), 0.7);

        let mut d = Ducker::default();
        run_for(&mut d, &mut b, &on(), true, 1.);
        let off = Prefs { on: false, ..on() };
        let (_, alive) = run_for(&mut d, &mut b, &off, true, 1.);
        assert!(!alive);
        assert_eq!(b.at("juego.exe"), 0.7);
    }

    #[test]
    fn a_crash_is_repaired_at_the_next_start() {
        let mut b = Fake::new(&[("juego.exe", 0.8), ("musica.exe", 0.5), ("otro.exe", 1.)]);
        let mut d = Ducker::default();
        // Apuntado antes del primer cambio.
        let mut first = None;
        d.step(&mut b, &on(), true, 0.02, &mut |h, f| {
            first = Some(pending_text(h, f));
        });
        let saved = first.unwrap();
        assert_eq!(parse_pending(&saved).len(), 3);
        run_for(&mut d, &mut b, &on(), true, 1.);
        drop(d);
        // El usuario subió la música y cerró el otro.
        b.list[1].2 = 0.9;
        let other = b.list.pop().unwrap();
        let left = restore(&mut b, &saved);
        assert_eq!((b.at("juego.exe"), b.at("musica.exe")), (0.8, 0.9));
        assert!(left.contains("otro.exe") && left.lines().count() == 1);
        // Vuelve a sonar, todavía bajado: se arregla entonces.
        b.list.push(other);
        assert_eq!(restore(&mut b, &left), "");
        assert_eq!(b.at("otro.exe"), 1.);
        assert_eq!(restore(&mut b, "basura\n2,0,x\n,,\n"), "");
    }

    #[test]
    fn a_program_closed_while_low_stays_pending() {
        let mut b = Fake::new(&[("juego.exe", 0.8)]);
        let mut d = Ducker::default();
        let (saved, _) = run_for(&mut d, &mut b, &on(), true, 1.);
        b.list.clear();
        d.release(&mut b);
        let left = restore(&mut b, &saved);
        assert!(left.starts_with("0.8,0.2"), "{left}");
    }

    #[test]
    fn prefs_round_trip() {
        let p = Prefs {
            on: true,
            amount: 30,
            only: "a b.exe".into(),
        };
        assert_eq!(Prefs::parse(&p.text()), p);
        assert!(!Prefs::default().on);
        assert_eq!(Prefs::parse("baja=250\nbaja=3").amount, 10);
    }

    /// Con el Windows de verdad, pero solo con nuestro propio sonido:
    /// `cargo test duck -- --ignored`.
    #[cfg(windows)]
    #[test]
    #[ignore = "abre el altavoz"]
    fn lowers_and_restores_our_own_session() {
        let (_solo, mut playback) = crate::audio::Solo::output().unwrap();
        let mut out = crate::audio::Output::new(playback.rate, playback.channels).unwrap();
        for _ in 0..out.wanted(&playback) {
            out.push(&[0.; 2 * dl_voice::FRAME_SAMPLES], &mut playback);
        }
        std::thread::sleep(Duration::from_millis(300));
        let own = std::env::current_exe().unwrap();
        let own = own.file_name().unwrap().to_string_lossy().into_owned();
        // En un hilo suyo, como en la app: el del altavoz ya tiene otro COM.
        std::thread::spawn(move || own_session(own)).join().unwrap();
    }

    fn own_session(own: String) {
        // `ignoring(0)`: aquí sí contamos nosotros; y solo nosotros.
        let mut b = native::Windows::ignoring(0).unwrap();
        let p = Prefs {
            only: own.clone(),
            ..on()
        };
        let (key, _) = b.sessions().into_iter().find(|s| s.1 == own).unwrap();
        let before = b.volume(&key).unwrap();
        let mut d = Ducker::default();
        for _ in 0..50 {
            d.step(&mut b, &p, true, 0.02, &mut |_, _| ());
        }
        let low = b.volume(&key).unwrap();
        d.release(&mut b);
        assert_eq!(b.volume(&key).unwrap(), before);
        assert!((low - before * 0.25).abs() < 0.01, "{before} → {low}");
    }
}
