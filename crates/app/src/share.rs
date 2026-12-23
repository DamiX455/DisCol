//! Captura saliente en un proceso desechable, independiente de la llamada.
//! `dl-video-helper.exe` va junto a `app.exe`: `tools/build-video-helper.ps1`
//! lo compila (workspace aparte) y lo copia a `target/<perfil>/`.
#![cfg(windows)]
#![deny(clippy::undocumented_unsafe_blocks)]

// El protocolo es Rust puro. No enlazar WGC, Media Foundation ni el codificador.
// Compartido con el auxiliar: aquí solo se lee su lado del protocolo.
#[allow(dead_code)]
#[path = "../../video-helper/src/ipc.rs"]
mod ipc;

use std::{
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    process::Command,
    ptr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc as sync,
    },
    thread,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::windows::named_pipe::{NamedPipeServer, ServerOptions},
    runtime::Builder,
    sync::{
        Notify, Semaphore, SemaphorePermit,
        mpsc::{self, Receiver, Sender, error::TrySendError},
        watch,
    },
    time::{self, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::{ERROR_INSUFFICIENT_BUFFER, WAIT_OBJECT_0, WAIT_TIMEOUT},
        Security::*,
        Storage::FileSystem::{FILE_GENERIC_READ, FILE_GENERIC_WRITE},
        System::{
            Com::CoCreateGuid,
            JobObjects::*,
            Pipes::GetNamedPipeClientProcessId,
            SystemServices::SECURITY_DESCRIPTOR_REVISION,
            Threading::{
                CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
                DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess,
                GetExitCodeProcess, INFINITE, InitializeProcThreadAttributeList, OpenProcessToken,
                PROC_THREAD_ATTRIBUTE_JOB_LIST, PROCESS_INFORMATION, ResumeThread, STARTUPINFOEXW,
                TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
            },
        },
    },
    core::GUID,
};

use crate::video_quality::Source as Picked;
pub use ipc::{Note, Order};

fn check_limits(bitrate: u32, fps: u32) -> io::Result<()> {
    if !(1..=20_000).contains(&bitrate) || !(1..=120).contains(&fps) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            t!("se requieren 1–20000 kbit/s y 1–120 fps"),
        ));
    }
    Ok(())
}

/// SHA-256 of `dl-video-helper.exe`, recorded by
/// `tools/build-video-helper.ps1` and embedded by `build.rs` (E11).
fn helper_hash() -> Option<[u8; 32]> {
    let hex = option_env!("DL_HELPER_SHA256")?;
    let mut out = [0u8; 32];
    if hex.len() != 64 {
        return None;
    }
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(hex.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

/// Opens the helper so that nobody can write, rename or delete it while
/// the handle lives, and checks its SHA-256 through that same handle.
/// Without a recorded hash only a debug build goes on (with a notice):
/// a release build refuses an unknown helper.
fn pin_helper(path: &std::path::Path, expected: Option<[u8; 32]>) -> io::Result<std::fs::File> {
    use std::io::Read;
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)?;
    let Some(expected) = expected else {
        // app_mock (`--features mock`) nunca se distribuye: mide con el
        // auxiliar real sin recompilar la app con su huella.
        if cfg!(debug_assertions) || cfg!(feature = "mock") {
            eprintln!("vídeo: auxiliar sin huella registrada (solo en desarrollo)");
            return Ok(file);
        }
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            t!("auxiliar de vídeo sin huella: compílalo con tools/build-video-helper.ps1"),
        ));
    };
    let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    if hash.finish().as_ref() != expected {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            t!("el auxiliar de vídeo no es el que se compiló con la app"),
        ));
    }
    Ok(file)
}

/// Lanza `dl-video-helper.exe` con `args` (además de `--pipe` y
/// `--parent-pid`) en su propio Job, con la misma huella y el mismo pipe
/// protegido que la captura, y espera a que el hijo se conecte. Soltar el
/// Job mata al auxiliar. Debe llamarse dentro de un runtime de tokio.
/// Lo usa la decodificación del vídeo entrante (`video_decode.rs`).
pub(crate) async fn open_helper(args: &[&str]) -> io::Result<(OwnedHandle, NamedPipeServer)> {
    let exe = std::env::current_exe()?.with_file_name("dl-video-helper.exe");
    let pin = pin_helper(&exe, helper_hash())?;
    let (name, pipe) = create_pipe()?;
    let mut cmd = Command::new(exe);
    cmd.args([
        "--pipe",
        &name,
        "--parent-pid",
        &std::process::id().to_string(),
    ]);
    cmd.args(args);
    let (job, child) = spawn_in_job(cmd, &AtomicBool::new(false))?;
    drop(pin);
    time::timeout(Duration::from_secs(5), pipe.connect())
        .await
        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??;
    let mut client = 0;
    // SAFETY: servidor conectado y u32 de salida válido durante la consulta.
    if unsafe { GetNamedPipeClientProcessId(pipe.as_raw_handle(), &mut client) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if client != child.pid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            t!("cliente de vídeo inesperado"),
        ));
    }
    Ok((job, pipe))
}

/// Prueba los MFT en un auxiliar efímero antes de SELECT_PROTOCOL.
pub async fn encoders(q: crate::video_quality::Limits) -> u8 {
    let probe = async {
        let (_job, mut pipe) = open_helper(&[
            "--source",
            "probe",
            "--max-size",
            &format!("{}x{}", q.width, q.height),
            "--fps",
            &q.fps.to_string(),
            "--max-bitrate",
            &q.kbps.to_string(),
        ])
        .await
        .ok()?;
        pipe.read_u8().await.ok()
    };
    time::timeout(Duration::from_secs(3), probe)
        .await
        .ok()
        .flatten()
        .unwrap_or(0)
        & 3
}

const STOP_TIMEOUT: Duration = Duration::from_secs(1);
const IDR_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Debug, Copy, Clone)]
pub enum ShareKind {
    Screen,
    /// Una sola ventana, elegida en el diálogo.
    Window,
    Camera,
}

#[derive(Debug)]
pub struct ShareFrame {
    /// Reloj RTP de 90 kHz, con vuelta natural de u32.
    pub ts: u32,
    /// AV1 necesita este dato antes de cifrar para marcar la nueva secuencia RTP.
    pub keyframe: bool,
    /// Una unidad de acceso H.264 Annex B, antes de DAVE y de la paquetización.
    pub data: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ShareEvent {
    Stopped { reason: String },
}

/// Lo que llega del auxiliar además del vídeo.
#[derive(Debug)]
pub enum Extra {
    Stats(u32, [u8; 5]),
    /// 20 ms de PCM estéreo de 16 bits a 48 kHz; `ts` en muestras.
    Audio {
        ts: u32,
        data: Vec<u8>,
    },
    Note(Note),
    /// Nuestra cámara en pequeño (RGB24, [`PREVIEW_SIZE`]).
    Preview(Vec<u8>),
}

pub use ipc::{PREVIEW_SIZE, camera_id};

/// Audio en espera (160 ms): si la red se atasca más, se descarta.
const EXTRA_QUEUE: usize = 10;
/// Huecos de esa cola reservados a los avisos.
const NOTE_ROOM: usize = 2;

pub type ShareError = io::Error;

pub struct ShareManager {
    /// Canal independiente para no perder el fin al saturarse la cola de vídeo.
    pub events: Receiver<ShareEvent>,
    pub extra: Receiver<Extra>,
    /// Órdenes con datos (fuente, audio) para una captura en marcha.
    orders: Sender<Vec<u8>>,
    idr: Arc<Notify>,
    paused: Option<watch::Sender<bool>>,
    job: Option<OwnedHandle>,
    killed: Arc<AtomicBool>,
    done: sync::Receiver<()>,
}

impl ShareManager {
    /// Bitrate en kbit/s. La selección de pantalla o ventana es asíncrona.
    #[cfg(test)]
    pub fn start(
        kind: ShareKind,
        bitrate: u32,
        fps: u32,
    ) -> Result<(Self, Receiver<ShareFrame>), ShareError> {
        Self::start_unless(kind, bitrate, fps, Arc::default())
    }

    /// Like `start`, but gives up (`Interrupted`) if `cancelled` is set
    /// before the process starts: hashing the helper takes a while and the
    /// user may have turned the capture off meanwhile (E04).
    pub fn start_unless(
        kind: ShareKind,
        bitrate: u32,
        fps: u32,
        cancelled: Arc<AtomicBool>,
    ) -> Result<(Self, Receiver<ShareFrame>), ShareError> {
        Self::start_sized(
            kind,
            bitrate,
            fps,
            (1280, 720),
            None,
            false,
            cancelled,
            (crate::video_quality::Mode::Auto, 0),
        )
    }

    /// Like `start_unless`, with the largest picture to encode (the
    /// quality the user chose for a screen; the camera is always 720p)
    /// and the screen or window chosen in DisCol's dialog. Windows' own
    /// picker is never used: on some PCs it does not open.
    #[allow(clippy::too_many_arguments)]
    pub fn start_sized(
        kind: ShareKind,
        bitrate: u32,
        fps: u32,
        max: (u32, u32),
        source: Option<Picked>,
        audio: bool,
        cancelled: Arc<AtomicBool>,
        (mode, codec): (crate::video_quality::Mode, u8),
    ) -> Result<(Self, Receiver<ShareFrame>), ShareError> {
        check_limits(bitrate, fps)?;
        check_cancelled(&cancelled)?;
        let exe = std::env::current_exe()?.with_file_name("dl-video-helper.exe");
        // E11: the very file that starts is the one built with this app;
        // the pin keeps it from being replaced until the process exists.
        let _pin = pin_helper(&exe, helper_hash())?;
        check_cancelled(&cancelled)?;
        let mut cmd = Command::new(exe);
        if !crate::video_quality::adaptive() {
            cmd.args(["--fixed", "on"]);
        }
        if mode == crate::video_quality::Mode::Game {
            cmd.args(["--game", "on"]);
        }
        if mode == crate::video_quality::Mode::Text {
            cmd.args(["--text", "on"]);
        }
        if codec != 0 {
            cmd.args(["--codec", if codec == 1 { "hevc" } else { "av1" }]);
        }
        if matches!(kind, ShareKind::Camera) && crate::cameras::chosen() != 0 {
            cmd.args(["--camera-id", &crate::cameras::chosen().to_string()]);
        }
        if max != (1280, 720) {
            cmd.args(["--max-size", &format!("{}x{}", max.0, max.1)]);
        }
        if let Some((flag, value)) = picked_argument(kind, source)? {
            cmd.args(["--effects", "on", flag, &value]);
            if audio {
                cmd.args(["--audio", "on"]);
            }
        }
        Self::launch(cmd, kind, bitrate, fps, cancelled)
    }

    fn launch(
        mut cmd: Command,
        kind: ShareKind,
        bitrate: u32,
        fps: u32,
        cancelled: Arc<AtomicBool>,
    ) -> io::Result<(Self, Receiver<ShareFrame>)> {
        check_limits(bitrate, fps)?;
        let effects = cmd
            .get_args()
            .any(|arg| arg == "--effects")
            .then(|| crate::video_quality::EFFECTS.subscribe());
        let source = match kind {
            ShareKind::Screen => "screen",
            ShareKind::Window => "window",
            ShareKind::Camera => "camera",
        };
        let (tx, frames) = mpsc::channel(4);
        let (event, events) = mpsc::channel(1);
        let (extra_tx, extra) = mpsc::channel(EXTRA_QUEUE);
        let (orders, mut pending) = mpsc::channel(8);
        let (paused, control) = watch::channel(false);
        let idr = Arc::new(Notify::new());
        let requests = idr.clone();
        let (ready, startup) = sync::sync_channel(1);
        let (finished, done) = sync::sync_channel(1);
        let killed = Arc::new(AtomicBool::new(false));
        let forced = killed.clone();
        thread::Builder::new()
            .name("vídeo saliente".into())
            .spawn(move || {
                let open = || -> io::Result<_> {
                    let runtime = Builder::new_current_thread().enable_all().build()?;
                    let (name, pipe) = {
                        let _entered = runtime.enter();
                        create_pipe()?
                    };
                    cmd.args([
                        "--pipe",
                        &name,
                        "--parent-pid",
                        &std::process::id().to_string(),
                        "--source",
                        source,
                        "--max-bitrate",
                        &bitrate.to_string(),
                        "--fps",
                        &fps.to_string(),
                    ]);
                    let (job, child) = spawn_in_job(cmd, &cancelled)?;
                    Ok((runtime, pipe, job, child))
                };
                let (runtime, pipe, job, child) = match open() {
                    Ok(started) => started,
                    Err(e) => {
                        let _ = ready.send(Err(e));
                        return;
                    }
                };
                if ready.send(Ok(job)).is_err() {
                    return;
                }
                let out = Outputs {
                    frames: tx,
                    extra: extra_tx,
                };
                let input = Inputs {
                    effects,
                    control,
                    orders: &mut pending,
                    idr: &requests,
                };
                let reason = runtime.block_on(supervise(child, pipe, out, input, &forced));
                let _ = event.try_send(ShareEvent::Stopped { reason });
                let _ = finished.send(());
            })?;
        let job = startup
            .recv()
            .map_err(|_| io::Error::other("falló el hilo de vídeo"))??;
        Ok((
            Self {
                events,
                extra,
                orders,
                idr,
                paused: Some(paused),
                job: Some(job),
                killed,
                done,
            },
            frames,
        ))
    }

    /// PLI, NACK y las pérdidas locales comparten un único permiso pendiente.
    pub fn request_keyframe(&self) {
        self.idr.notify_one();
    }

    /// Otra fuente o calidad sin cortar la emisión; responde con
    /// [`Note::Switched`] o [`Note::Kept`]. `false` si no cabe en la cola.
    pub fn set_source(&self, order: &Order) -> bool {
        let mut bytes = vec![ipc::Command::Source as u8];
        bytes.extend(order.encode());
        self.orders.try_send(bytes).is_ok()
    }

    /// Enciende o apaga la captura del audio de la fuente.
    pub fn set_audio(&self, on: bool) -> bool {
        let cmd = if on {
            ipc::Command::AudioOn
        } else {
            ipc::Command::AudioOff
        };
        self.orders.try_send(vec![cmd as u8]).is_ok()
    }

    /// El escritor convierte el estado deseado en la orden 3 si cambia.
    pub fn set_paused(&self, on: bool) {
        if let Some(paused) = &self.paused {
            paused.send_replace(on);
        }
    }

    pub fn stop(&mut self) {
        if let Some(job) = self.job.take() {
            // Cerrar el control despierta al escritor incluso sin vídeo.
            // Nunca esperar un join ni escribir el pipe desde aquí.
            drop(self.paused.take());
            if self.done.recv_timeout(STOP_TIMEOUT).is_err() {
                // El cierre forzado del Job puede dar incluso un código 0.
                self.killed.store(true, Ordering::Relaxed);
            }
            drop(job);
        }
    }
}

impl Drop for ShareManager {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Lo que entrega [`Sharing::next`].
#[derive(Debug)]
pub enum ShareNext {
    Frame(ShareFrame),
    Extra(Extra),
    /// El auxiliar terminó (ventana cerrada, fallo o caída).
    Stopped(String),
}

/// Una captura en curso, para el hilo de red: nunca bloquea al soltarla,
/// porque [`ShareManager::stop`] espera hasta 1 s en otro hilo.
pub struct Sharing {
    manager: Option<ShareManager>,
    frames: Receiver<ShareFrame>,
    frames_open: bool,
    // Solo la cámara cambia de perfil al ocupar o liberar la pantalla.
    compact: Option<bool>,
    /// The helper slot (E04, I2): freed only once the helper has stopped.
    slot: Option<Slot>,
}

/// Why a capture did not start.
#[derive(Debug, PartialEq, Eq)]
pub enum StartFailed {
    /// The helper did not start: the reason, for the user's toast.
    Failed(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Screen,
    Camera,
}

/// Un proceso por conexión. Al reiniciar una fuente esperamos a que
/// termine su proceso anterior, sin bloquear la otra conexión.
type Slot = SemaphorePermit<'static>;
fn slot(source: Source) -> &'static Semaphore {
    #[cfg(not(test))]
    static SLOTS: [Semaphore; 2] = [const { Semaphore::const_new(1) }; 2];
    #[cfg(not(test))]
    {
        &SLOTS[source as usize]
    }
    #[cfg(test)]
    {
        thread_local! {
            static LOCAL: &'static [Semaphore;2] = Box::leak(Box::new([Semaphore::new(1),Semaphore::new(1)]));
        }
        LOCAL.with(|&pair| &pair[source as usize])
    }
}

/// Marks a launch as abandoned when its future is dropped.
struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// La cámara: 720p30 a 2,5 Mbit/s. La pantalla usa la calidad elegida
/// (`video_quality`) con los límites de la cuenta.
const BITRATE_KBPS: u32 = 2500;
const FPS: u32 = 30;

impl Sharing {
    /// Lanza el auxiliar en el pool bloqueante: crear la pipe, el Job y
    /// el proceso tarda decenas de ms y el hilo de red lleva el audio.
    /// Cada fuente conserva su propio permiso hasta cerrar el proceso.
    #[cfg(test)]
    pub fn start(kind: ShareKind) -> impl Future<Output = Result<Self, StartFailed>> + 'static {
        Self::start_codec(kind, 0)
    }
    pub fn start_codec(
        kind: ShareKind,
        codec: u8,
    ) -> impl Future<Output = Result<Self, StartFailed>> + 'static {
        // La costura de las pruebas es por hilo: se elige aquí.
        let cancelled = Arc::new(AtomicBool::new(false));
        let launch = launcher(kind, codec, cancelled.clone());
        let source = match kind {
            ShareKind::Screen | ShareKind::Window => Source::Screen,
            ShareKind::Camera => Source::Camera,
        };
        let slot = slot(source);
        async move {
            // Dropped while waiting (turned off again): it never launches.
            let permit = slot
                .acquire()
                .await
                .map_err(|_| StartFailed::Failed(t!("El auxiliar sigue cerrándose.").into()))?;
            let _cancel = CancelOnDrop(cancelled.clone());
            // The permit goes with the launch: if this future is dropped
            // meanwhile, the helper it started is stopped first (the
            // tuple drops in order), and only then is the slot free.
            let job = move || {
                if cancelled.load(Ordering::Relaxed) {
                    return (Err(io::Error::other("cancelado")), permit);
                }
                (launch(), permit)
            };
            match tokio::task::spawn_blocking(job).await {
                Ok((Ok((manager, frames)), permit)) => Ok(Self {
                    manager: Some(manager),
                    frames,
                    frames_open: true,
                    compact: (source == Source::Camera).then_some(false),
                    slot: Some(permit),
                }),
                Ok((Err(e), _)) => {
                    eprintln!("vídeo: no arrancó el auxiliar ({e})");
                    Err(StartFailed::Failed(start_error(&e)))
                }
                Err(_) => Err(StartFailed::Failed(t!("falló el hilo de arranque").into())),
            }
        }
    }

    /// PLI o NACK del otro lado (limitado a uno cada 500 ms).
    pub fn request_keyframe(&self) {
        if let Some(m) = &self.manager {
            m.request_keyframe();
        }
    }

    pub fn camera_fps(&self) -> u32 {
        if self.compact == Some(true) { 15 } else { FPS }
    }

    pub fn queued(&self) -> bool {
        self.frames.len() >= 2
    }
    pub fn feedback(&self, bad: bool, stats: bool) {
        if let Some(m) = &self.manager {
            let cmd = if bad {
                ipc::Command::Congested
            } else {
                ipc::Command::Clear
            };
            let mut bytes = vec![cmd as u8];
            if stats {
                bytes.push(ipc::Command::Stats as u8);
            }
            let _ = m.orders.try_send(bytes);
        }
    }
    /// Cambia la fuente o la calidad en marcha.
    pub fn set_source(&self, order: &Order) -> bool {
        self.manager.as_ref().is_some_and(|m| m.set_source(order))
    }

    pub fn set_audio(&self, on: bool) -> bool {
        self.manager.as_ref().is_some_and(|m| m.set_audio(on))
    }

    pub fn set_paused(&self, on: bool) {
        if let Some(manager) = &self.manager {
            manager.set_paused(on);
        }
    }

    /// La próxima trama o el fin. Tras `Stopped` no vuelve a resolverse.
    pub async fn next(&mut self) -> ShareNext {
        let Some(manager) = &mut self.manager else {
            return std::future::pending().await;
        };
        // Con dos auxiliares limitamos la cámara a H.264 software, 360p/15 fps.
        // Consultar el permiso al recibir tramas cubre ambos órdenes de arranque.
        if let Some(compact) = &mut self.compact {
            let dual = slot(Source::Screen).available_permits() == 0;
            if dual != *compact {
                let cmd = if dual {
                    ipc::Command::Compact
                } else {
                    ipc::Command::Full
                };
                if manager.orders.try_send(vec![cmd as u8]).is_ok() {
                    *compact = dual;
                }
            }
        }
        loop {
            tokio::select! {
                frame = self.frames.recv(), if self.frames_open => match frame {
                    Some(frame) => return ShareNext::Frame(frame),
                    None => self.frames_open = false,
                },
                Some(extra) = manager.extra.recv() => return ShareNext::Extra(extra),
                event = manager.events.recv() => {
                    let reason = match event {
                        Some(ShareEvent::Stopped { reason }) => reason,
                        None => t!("el auxiliar de vídeo terminó").into(),
                    };
                    stop_elsewhere(self.manager.take(), self.slot.take());
                    return ShareNext::Stopped(reason);
                }
            }
        }
    }
}

impl Drop for Sharing {
    fn drop(&mut self) {
        stop_elsewhere(self.manager.take(), self.slot.take());
    }
}

/// Stops the helper off this thread, then frees its kind's slot.
fn stop_elsewhere(manager: Option<ShareManager>, slot: Option<Slot>) {
    if let Some(manager) = manager {
        let stop = move || {
            drop(manager);
            drop(slot);
        };
        if let Err(e) = thread::Builder::new()
            .name("parar vídeo".into())
            .spawn(stop)
        {
            // Sin hilo: el Job sigue matando al auxiliar al soltarse.
            eprintln!("vídeo: no se pudo parar en otro hilo ({e})");
        }
    }
}

/// Costuras: el ejemplo app_mock y las pruebas lanzan un auxiliar falso
/// (`examples/fake_helper.rs`), nunca la captura real.
#[cfg(any(test, feature = "mock"))]
pub mod seam {
    use super::{Receiver, ShareFrame, ShareKind, ShareManager};
    use std::cell::Cell;
    use std::process::Command;

    pub type Launch = fn(ShareKind) -> std::io::Result<(ShareManager, Receiver<ShareFrame>)>;

    thread_local! {
        pub static LAUNCH: Cell<Option<Launch>> = const { Cell::new(None) };
    }

    /// Para todo el proceso (app_mock), antes de arrancar el hilo de red.
    pub static MOCK: std::sync::OnceLock<Launch> = std::sync::OnceLock::new();

    /// Lanza `cmd` como si fuera el auxiliar.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn launch(
        cmd: Command,
        kind: ShareKind,
        kbps: u32,
        fps: u32,
    ) -> std::io::Result<(ShareManager, Receiver<ShareFrame>)> {
        ShareManager::launch(cmd, kind, kbps, fps, Default::default())
    }
}

type Launched = Result<(ShareManager, Receiver<ShareFrame>), ShareError>;

fn launcher(
    kind: ShareKind,
    codec: u8,
    cancelled: Arc<AtomicBool>,
) -> impl FnOnce() -> Launched + Send + 'static {
    #[cfg(any(test, feature = "mock"))]
    let seam = seam::LAUNCH.get().or_else(|| seam::MOCK.get().copied());
    #[cfg(not(any(test, feature = "mock")))]
    let seam: Option<fn(ShareKind) -> Launched> = None;
    // Lo elegido se lee aquí, en el mismo instante en que la sesión anota
    // qué se comparte: lo que cambie mientras arranca va después como orden.
    let quality = crate::video_quality::chosen();
    let q = quality.effective();
    let source = crate::video_quality::source();
    let audio = crate::video_quality::audio_on();
    move || match seam {
        Some(launch) => Ok(launch(kind)?),
        None => match kind {
            ShareKind::Camera => ShareManager::start_unless(kind, BITRATE_KBPS, FPS, cancelled),
            ShareKind::Screen | ShareKind::Window => {
                let kind = match source {
                    Some(Picked::Window { .. }) => ShareKind::Window,
                    _ => ShareKind::Screen,
                };
                eprintln!(
                    "vídeo: pantalla a {}x{} {} fps, {} kbit/s de media",
                    q.width, q.height, q.fps, q.kbps
                );
                ShareManager::start_sized(
                    kind,
                    q.kbps,
                    q.fps,
                    (q.width, q.height),
                    source,
                    audio,
                    cancelled,
                    (quality.mode, codec),
                )
            }
        },
    }
}

/// The launch error as the user reads it: the helper missing or not the
/// one built with the app are the usual ones after a bad install.
fn start_error(e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::NotFound => t!(
            "falta dl-video-helper.exe junto a DisCol.exe (reinstala con \
             tools\\instalar-discol.ps1)"
        )
        .into(),
        _ => e.to_string(),
    }
}

/// The helper's argument for the chosen screen or window.
fn picked_argument(
    kind: ShareKind,
    source: Option<Picked>,
) -> io::Result<Option<(&'static str, String)>> {
    match (kind, source) {
        (ShareKind::Camera, _) => Ok(None),
        (ShareKind::Screen, Some(Picked::Screen(x, y))) => {
            Ok(Some(("--monitor-at", format!("{x}:{y}"))))
        }
        (ShareKind::Window, Some(Picked::Window { hwnd, pid })) => {
            Ok(Some(("--window-id", format!("{hwnd}:{pid}"))))
        }
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            t!("no se eligió ninguna pantalla ni ventana"),
        )),
    }
}

fn check_cancelled(cancelled: &AtomicBool) -> io::Result<()> {
    if cancelled.load(Ordering::Relaxed) {
        Err(io::Error::new(io::ErrorKind::Interrupted, t!("cancelado")))
    } else {
        Ok(())
    }
}

fn new_job() -> io::Result<OwnedHandle> {
    // SAFETY: Job privado, sin nombre y sin herencia del handle.
    let handle = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: el handle recién creado se transfiere una sola vez.
    let job = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: Job vivo y estructura del tipo y tamaño que exige la clase.
    if unsafe {
        SetInformationJobObject(
            handle,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(job)
}

struct HelperProcess {
    process: OwnedHandle,
    pid: u32,
}

impl HelperProcess {
    fn wait_for(&self, timeout: u32) -> io::Result<Option<u32>> {
        let handle = self.process.as_raw_handle();
        // SAFETY: el handle del proceso sigue abierto durante ambas llamadas.
        match unsafe { WaitForSingleObject(handle, timeout) } {
            WAIT_TIMEOUT => Ok(None),
            WAIT_OBJECT_0 => {
                let mut code = 0;
                // SAFETY: code es una salida DWORD y el proceso ya terminó.
                if unsafe { GetExitCodeProcess(handle, &mut code) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(Some(code))
            }
            _ => Err(io::Error::last_os_error()),
        }
    }

    fn wait(&self) -> io::Result<u32> {
        self.wait_for(INFINITE)?
            .ok_or(io::ErrorKind::TimedOut.into())
    }

    fn kill(&self) -> bool {
        // SAFETY: handle privado del proceso creado por nosotros.
        unsafe { TerminateProcess(self.process.as_raw_handle(), 1) != 0 }
    }
}

/// Solo se construye después de inicializar la lista en su almacenamiento
/// alineado. Windows puede conservar punteros a los valores hasta Delete.
struct Attributes(Vec<usize>);

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: la lista inicializada sigue en el mismo búfer, aún vivo.
        unsafe { DeleteProcThreadAttributeList(self.0.as_mut_ptr().cast()) };
    }
}

/// El programa es una ruta absoluta. Los argumentos del protocolo y los del
/// arnés son palabras simples, sin comillas, espacios ni barras de escape.
fn command_line(cmd: &Command) -> io::Result<Vec<u16>> {
    let mut line = vec![u16::from(b'"')];
    line.extend(cmd.get_program().encode_wide());
    if line[1..].iter().any(|&c| c == 0 || c == u16::from(b'"')) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    line.push(u16::from(b'"'));
    for arg in cmd.get_args() {
        let arg = arg.to_str().ok_or(io::ErrorKind::InvalidInput)?;
        if arg.is_empty()
            || !arg
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_:".contains(&c))
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        line.push(u16::from(b' '));
        line.extend(arg.encode_utf16());
    }
    line.push(0);
    Ok(line)
}

/// I18: la creación falla si Windows no puede asociar el Job. No hay un
/// intervalo con el auxiliar suspendido fuera del Job, ni un segundo intento.
fn create_suspended(
    cmd: &Command,
    job: &OwnedHandle,
    cancelled: &AtomicBool,
) -> io::Result<(HelperProcess, OwnedHandle)> {
    let exe = std::path::Path::new(cmd.get_program());
    let dir = exe
        .parent()
        .filter(|_| exe.is_absolute())
        .ok_or(io::ErrorKind::InvalidInput)?;
    let wide = |s: &std::ffi::OsStr| s.encode_wide().chain([0]).collect::<Vec<_>>();
    let path = wide(exe.as_os_str());
    let cwd = wide(dir.as_os_str());
    let mut line = command_line(cmd)?;
    // La app hereda el entorno sin cambios. Solo el auxiliar de pruebas
    // recibe un bloque propio con su modo, sin tocar el entorno del padre.
    let env: Option<Vec<u16>> = match cmd.get_envs().next() {
        None => None,
        #[cfg(any(test, feature = "mock"))]
        Some((key, Some(mode))) if key == "DL_FAKE_HELPER" => {
            let mut block: Vec<u16> = "DL_FAKE_HELPER=".encode_utf16().collect();
            block.extend(mode.encode_wide());
            block.extend([0, 0]);
            Some(block)
        }
        _ => return Err(io::ErrorKind::InvalidInput.into()),
    };

    let jobs = [job.as_raw_handle()];
    let mut bytes = 0;
    // SAFETY: la consulta sin búfer devuelve el tamaño necesario en bytes.
    unsafe { InitializeProcThreadAttributeList(ptr::null_mut(), 1, 0, &mut bytes) };
    let error = io::Error::last_os_error();
    if error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) || bytes == 0 {
        return Err(error);
    }
    let mut storage = vec![0usize; bytes.div_ceil(size_of::<usize>())];
    let list = storage.as_mut_ptr().cast();
    // SAFETY: el búfer alineado tiene al menos los bytes que Windows pidió.
    if unsafe { InitializeProcThreadAttributeList(list, 1, 0, &mut bytes) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let _attributes = Attributes(storage);
    // SAFETY: hay lugar para un atributo. jobs y su Job viven hasta después
    // de destruir la lista, también en las salidas por error.
    if unsafe {
        UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_JOB_LIST as usize,
            jobs.as_ptr().cast(),
            size_of_val(&jobs),
            ptr::null_mut(),
            ptr::null(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let mut startup = STARTUPINFOEXW::default();
    startup.StartupInfo.cb = size_of_val(&startup) as u32;
    startup.lpAttributeList = list;
    let mut info = PROCESS_INFORMATION::default();
    check_cancelled(cancelled)?;
    // SAFETY: ruta y directorio terminados en NUL, línea mutable, entorno
    // UTF-16 o nulo y STARTUPINFOEXW vivo con la lista inicializada. No se
    // hereda ningún handle: el hijo abre por nombre el pipe con DACL.
    if unsafe {
        CreateProcessW(
            path.as_ptr(),
            line.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            0,
            EXTENDED_STARTUPINFO_PRESENT
                | CREATE_SUSPENDED
                | CREATE_NO_WINDOW
                | CREATE_UNICODE_ENVIRONMENT,
            env.as_ref().map_or(ptr::null(), |e| e.as_ptr().cast()),
            cwd.as_ptr(),
            (&raw const startup).cast(),
            &mut info,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: CreateProcessW entregó dos handles distintos y de propiedad
    // exclusiva. Cada uno pasa exactamente una vez a OwnedHandle.
    let (process, thread) = unsafe {
        (
            OwnedHandle::from_raw_handle(info.hProcess),
            OwnedHandle::from_raw_handle(info.hThread),
        )
    };
    Ok((
        HelperProcess {
            process,
            pid: info.dwProcessId,
        },
        thread,
    ))
}

fn spawn_in_job(cmd: Command, cancelled: &AtomicBool) -> io::Result<(OwnedHandle, HelperProcess)> {
    let job = new_job()?;
    let (child, thread) = create_suspended(&cmd, &job, cancelled)?;
    // Una cancelación durante CreateProcessW cierra el Job sin ejecutar al hijo.
    check_cancelled(cancelled)?;
    // SAFETY: el hilo principal pertenece al hijo suspendido, ya dentro del Job.
    if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
        return Err(io::Error::last_os_error());
    }
    crate::perfmon::watch_helper(&child.process);
    Ok((job, child))
}

fn process_token() -> io::Result<OwnedHandle> {
    let mut token = ptr::null_mut();
    // SAFETY: pseudohandle del proceso actual y salida para el token de consulta.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: el token recién abierto se cierra una sola vez al salir.
    Ok(unsafe { OwnedHandle::from_raw_handle(token) })
}

fn token_info(
    token: &OwnedHandle,
    class: TOKEN_INFORMATION_CLASS,
    storage: &mut [usize; 32],
) -> io::Result<usize> {
    let mut len = 0;
    // SAFETY: espacio alineado para TOKEN_GROUPS o TOKEN_USER y su SID.
    // Windows recibe el tamaño en bytes y no conserva el puntero.
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            class,
            storage.as_mut_ptr().cast(),
            size_of_val(storage) as u32,
            &mut len,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(len as usize)
}

fn pipe_sid(
    storage: &mut [usize; 32],
    mut query: impl FnMut(&OwnedHandle, TOKEN_INFORMATION_CLASS, &mut [usize; 32]) -> io::Result<usize>,
) -> io::Result<&SID_AND_ATTRIBUTES> {
    let token = process_token()?;
    // Preferir la sesión actual. Algunos tokens, como los de servicios,
    // no tienen grupo de inicio de sesión.
    if let Ok(len) = query(&token, TokenLogonSid, storage)
        && len >= size_of::<TOKEN_GROUPS>()
    {
        // SAFETY: TOKEN_GROUPS alineado con espacio para al menos un grupo.
        let groups = unsafe { &*storage.as_ptr().cast::<TOKEN_GROUPS>() };
        if groups.GroupCount == 1 && !groups.Groups[0].Sid.is_null() {
            return Ok(&groups.Groups[0]);
        }
    }
    if query(&token, TokenUser, storage)? < size_of::<TOKEN_USER>() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    // SAFETY: TOKEN_USER alineado y prestado mientras viva storage, incluido el SID.
    let user = unsafe { &*storage.as_ptr().cast::<TOKEN_USER>() };
    if user.User.Sid.is_null() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(&user.User)
}

fn create_pipe() -> io::Result<(String, NamedPipeServer)> {
    let mut id = GUID::default();
    // SAFETY: CoCreateGuid escribe un único GUID en id.
    if unsafe { CoCreateGuid(&mut id) } < 0 {
        return Err(io::Error::other("no se pudo generar el GUID del pipe"));
    }
    let name = format!(
        "dl-video-{:08x}{:04x}{:04x}{:016x}",
        id.data1,
        id.data2,
        id.data3,
        u64::from_be_bytes(id.data4)
    );
    let mut token = [0usize; 32];
    let user = pipe_sid(&mut token, token_info)?;
    let mut storage = [0u32; 32];
    let acl = storage.as_mut_ptr().cast::<ACL>();
    let mut descriptor = SECURITY_DESCRIPTOR::default();
    let sd = (&raw mut descriptor).cast();
    // SAFETY: ACL alineada para una ACE y su SID. AddAccessAllowedAce copia
    // el SID del token. El descriptor absoluto y la ACL viven hasta crear el pipe.
    let ok = unsafe {
        InitializeAcl(acl, size_of_val(&storage) as u32, ACL_REVISION) != 0
            && AddAccessAllowedAce(
                acl,
                ACL_REVISION,
                FILE_GENERIC_READ | FILE_GENERIC_WRITE,
                user.Sid,
            ) != 0
            && InitializeSecurityDescriptor(sd, SECURITY_DESCRIPTOR_REVISION) != 0
            && SetSecurityDescriptorDacl(sd, 1, acl, 0) != 0
            && SetSecurityDescriptorControl(sd, SE_DACL_PROTECTED, SE_DACL_PROTECTED) != 0
    };
    if !ok {
        return Err(io::Error::last_os_error());
    }
    let mut attrs = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd,
        bInheritHandle: 0,
    };
    // SAFETY: attrs y su descriptor siguen vivos hasta el retorno de CreateNamedPipeW.
    let pipe = unsafe {
        ServerOptions::new()
            .first_pipe_instance(true)
            .max_instances(1)
            .reject_remote_clients(true)
            .out_buffer_size(4096)
            .create_with_security_attributes_raw(
                format!(r"\\.\pipe\{name}"),
                (&raw mut attrs).cast(),
            )?
    };
    Ok((name, pipe))
}

async fn read_frame<'a>(
    reader: &mut (impl AsyncRead + Unpin),
    wire: &'a mut Vec<u8>,
) -> io::Result<ipc::Frame<'a>> {
    let mut prefix = [0; 4];
    reader.read_exact(&mut prefix).await?;
    let len = ipc::body_len(prefix)?;
    wire.clear();
    wire.reserve_exact(4 + len);
    wire.extend_from_slice(&prefix);
    wire.resize(4 + len, 0);
    reader.read_exact(&mut wire[4..]).await?;
    ipc::Frame::decode(wire)
}

/// Adónde va lo que lee el hilo del auxiliar.
struct Outputs {
    frames: Sender<ShareFrame>,
    extra: Sender<Extra>,
}

/// Lo que ese hilo escribe al auxiliar.
struct Inputs<'a> {
    effects: Option<watch::Receiver<crate::video_quality::effects::Effects>>,
    control: watch::Receiver<bool>,
    orders: &'a mut Receiver<Vec<u8>>,
    idr: &'a Notify,
}

async fn read_frames(
    mut reader: impl AsyncRead + Unpin,
    out: Outputs,
    idr: &Notify,
) -> io::Result<()> {
    let tx = out.frames;
    let mut wire = Vec::new();
    let mut need_key = false;
    loop {
        let frame = tokio::select! {
            biased;
            () = tx.closed() => return Ok(()),
            frame = read_frame(&mut reader, &mut wire) => frame?,
        };
        if frame.flags == ipc::END {
            return Ok(());
        }
        // El audio y los avisos no tocan la referencia del vídeo. Llenos,
        // se descarta: nunca se deja de leer el vídeo por ellos.
        if frame.flags == ipc::AUDIO {
            if out.extra.capacity() > NOTE_ROOM {
                let _ = out.extra.try_send(Extra::Audio {
                    ts: frame.ts,
                    data: frame.data.to_vec(),
                });
            }
            continue;
        }
        if frame.flags == ipc::PREVIEW {
            if frame.ts == 1 {
                if let Ok(mut slot) = crate::video_quality::PROTECTED_PREVIEW.lock() {
                    let rgb = slot.get_or_insert_with(Vec::new);
                    rgb.clear();
                    rgb.extend_from_slice(frame.data);
                }
                continue;
            }
            // Solo la última: si la app va atrasada, esta se pierde.
            if out.extra.capacity() == EXTRA_QUEUE {
                let _ = out.extra.try_send(Extra::Preview(frame.data.to_vec()));
            }
            continue;
        }
        if frame.flags == ipc::STATS {
            if let Ok(info) = frame.data.try_into() {
                let _ = out.extra.try_send(Extra::Stats(frame.ts, info));
            }
            continue;
        }
        if frame.flags == ipc::NOTE {
            let _ = out
                .extra
                .try_send(Extra::Note(Note::try_from(frame.data[0])?));
            continue;
        }
        let keyframe = frame.flags == ipc::KEYFRAME;
        if need_key && !keyframe {
            continue;
        }
        // Copiar la unidad de acceso solo si cabe en la cola.
        match tx.try_reserve() {
            Ok(slot) => {
                slot.send(ShareFrame {
                    keyframe,
                    ts: frame.ts,
                    data: frame.data.to_vec(),
                });
                need_key = false;
            }
            Err(TrySendError::Full(_)) => {
                // Solo un IDR que llegue a la cola restablece la referencia.
                need_key = true;
                idr.notify_one();
            }
            Err(TrySendError::Closed(_)) => return Ok(()),
        }
    }
}

async fn commands(
    mut writer: impl AsyncWrite + Unpin,
    Inputs {
        mut effects,
        mut control,
        orders,
        idr,
    }: Inputs<'_>,
) -> io::Result<()> {
    if let Some(settings) = &mut effects {
        let initial = settings.borrow_and_update().encode()?;
        writer.write_all(&initial).await?;
    }
    let mut paused = false;
    let mut next_idr = Instant::now();
    loop {
        // No consumir el permiso durante los 500 ms. Notify agrupa toda la
        // ráfaga y el plazo empieza al escribir, incluso si el pipe se atasca.
        let cmd = tokio::select! {
            biased;
            () = async {
                if let Some(settings)=&mut effects {
                    let _=settings.changed().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                if let Some(settings)=&mut effects {
                    let cmd={
                        let s=settings.borrow_and_update();
                        [ipc::Command::Zoom as u8,s.zoom,u8::from(s.follow) | (u8::from(s.instant)<<1)]
                    };
                    writer.write_all(&cmd).await?;
                }
                continue;
            }
            changed = control.changed() => {
                if changed.is_err() { return Ok(()); }
                let wanted = *control.borrow_and_update();
                if paused == wanted { continue; }
                paused = wanted;
                ipc::Command::TogglePause
            }
            Some(order) = orders.recv() => {
                writer.write_all(&order).await?;
                continue;
            }
            () = async {
                if Instant::now() < next_idr {
                    time::sleep_until(next_idr).await;
                }
                idr.notified().await;
            } => ipc::Command::Keyframe,
        };
        writer.write_all(&[cmd as u8]).await?;
        if cmd == ipc::Command::Keyframe {
            next_idr = Instant::now() + IDR_INTERVAL;
        }
    }
}

async fn transfer(
    pipe: &mut NamedPipeServer,
    pid: u32,
    out: Outputs,
    input: Inputs<'_>,
) -> io::Result<()> {
    pipe.connect().await?;
    let mut client = 0;
    // SAFETY: servidor conectado y u32 de salida válido durante la consulta.
    if unsafe { GetNamedPipeClientProcessId(pipe.as_raw_handle(), &mut client) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if client != pid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            t!("cliente de vídeo inesperado"),
        ));
    }
    let (reader, writer) = tokio::io::split(&mut *pipe);
    let desktop = input.effects.is_some();
    let result = tokio::select! {
        result = read_frames(reader, out, input.idr) => result,
        result = commands(writer, input) => result,
    };
    if desktop && let Ok(mut slot) = crate::video_quality::PROTECTED_PREVIEW.lock() {
        *slot = None;
    }
    // Solo al cliente autenticado. Si no lee órdenes, desconectar igualmente
    // sin perder el error original ni bloquear la supervisión.
    let _ = time::timeout(
        Duration::from_millis(100),
        pipe.write_all(&[ipc::Command::Stop as u8]),
    )
    .await;
    result
}

async fn wait_exit(child: &HelperProcess) -> io::Result<u32> {
    loop {
        if let Some(status) = child.wait_for(0)? {
            return Ok(status);
        }
        time::sleep(Duration::from_millis(50)).await;
    }
}

const SOURCE_GONE: &str = "se cerró la ventana o se desconectó la pantalla o la cámara";

async fn supervise(
    child: HelperProcess,
    mut pipe: NamedPipeServer,
    out: Outputs,
    input: Inputs<'_>,
    killed: &AtomicBool,
) -> String {
    let control = input.control.clone();
    // Vigilar también antes de ConnectNamedPipe, o si alguien conserva el pipe
    // tras la muerte del hijo. Un EOF puede preceder al código de salida.
    let pid = child.pid;
    let (status, result) = tokio::select! {
        biased;
        result = transfer(&mut pipe, pid, out, input) => {
            let _ = pipe.disconnect();
            let status = if control.is_closed() {
                // stop() cierra el Job al vencer el plazo, incluso si el hijo
                // ignora la orden. Solo espera el hilo dedicado.
                child.wait()
            } else {
                match time::timeout(STOP_TIMEOUT, wait_exit(&child)).await {
                    Ok(status) => status,
                    Err(_) => {
                        if child.kill() {
                            killed.store(true, Ordering::Relaxed);
                        }
                        child.wait()
                    }
                }
            };
            (status, result)
        }
        status = wait_exit(&child) => (status, Ok(())),
    };
    let code = status.ok().filter(|_| !killed.load(Ordering::Relaxed));
    if let Err(error) = result {
        // Solo el cierre del pipe puede ser consecuencia de la salida del hijo.
        // En ese caso conservar el código real (ventana cerrada, fallo del proceso).
        let eof = matches!(
            error.kind(),
            io::ErrorKind::UnexpectedEof
                | io::ErrorKind::BrokenPipe
                | io::ErrorKind::ConnectionReset
                | io::ErrorKind::NotConnected
        );
        if error.kind() == io::ErrorKind::InvalidData
            || (eof && code == Some(0) && !control.is_closed())
        {
            return t!("trama de vídeo incompleta o inválida").into();
        }
        if !eof {
            return error.to_string();
        }
    }
    match code {
        Some(4) => t!("Windows no permite capturar esa ventana").into(),
        Some(6) => t!("la ventana elegida ya se cerró").into(),
        Some(5) => t!("la pantalla elegida ya no está conectada").into(),
        Some(7) => t!("la cámara elegida no está conectada").into(),
        Some(0) if control.is_closed() => t!("detenido").into(),
        // The helper only ends by itself when its source goes away.
        Some(0) => t!(SOURCE_GONE).into(),
        Some(code) => tf!("el auxiliar de vídeo terminó con código {}", code),
        None => t!("se perdió el auxiliar de vídeo").into(),
    }
}

#[cfg(test)]
#[path = "../examples/fake_helper.rs"]
mod fake_helper;

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn cancelled_while_preparing_pipe_skips_creation() {
        let cmd = Command::new(
            std::env::current_exe()
                .unwrap()
                .with_file_name("absent.exe"),
        );
        let error = spawn_in_job(cmd, &AtomicBool::new(true)).err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    }

    /// I18: incluso si el padre cae antes de reanudar el hilo, el hijo
    /// recién creado ya pertenece a su Job privado.
    #[test]
    fn suspended_helper_is_born_in_its_job() {
        let job = new_job().unwrap();
        let cmd = Command::new(std::env::current_exe().unwrap());
        let (child, _thread) = create_suspended(&cmd, &job, &AtomicBool::new(false)).unwrap();
        let mut member = 0;
        // SAFETY: ambos handles siguen vivos y member es una salida BOOL.
        let ok = unsafe {
            IsProcessInJob(
                child.process.as_raw_handle(),
                job.as_raw_handle(),
                &mut member,
            )
        };
        // Limpiar también al detectar una regresión, antes de las aserciones.
        drop(job);
        let stopped = child.wait_for(2000).unwrap().is_some();
        if !stopped {
            assert!(child.kill());
            child.wait().unwrap();
        }
        assert_ne!(ok, 0);
        assert_ne!(member, 0, "hijo suspendido fuera del Job");
        assert!(stopped, "el cierre del Job no terminó al hijo suspendido");
    }

    /// E11: only the helper whose hash was recorded starts, and while it
    /// is pinned nobody can overwrite or rename it.
    #[test]
    fn helper_is_pinned_and_checked() {
        let dir = std::env::temp_dir().join(format!("dl-pin-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("dl-video-helper.exe");
        std::fs::write(&path, b"helper v1").unwrap();
        let good: [u8; 32] = ring::digest::digest(&ring::digest::SHA256, b"helper v1")
            .as_ref()
            .try_into()
            .unwrap();
        let pin = pin_helper(&path, Some(good)).expect("the recorded helper");
        assert!(
            std::fs::write(&path, b"evil").is_err(),
            "written while pinned"
        );
        assert!(
            std::fs::rename(&path, dir.join("moved.exe")).is_err(),
            "renamed while pinned"
        );
        drop(pin);
        std::fs::write(&path, b"evil").unwrap();
        let err = pin_helper(&path, Some(good)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert!(helper_hash_parses());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn helper_hash_parses() -> bool {
        // Without the build script's value there is no hash at all.
        option_env!("DL_HELPER_SHA256").is_none() == helper_hash().is_none()
    }
    use tokio::time::timeout;
    use windows_sys::Win32::{
        Foundation::{CloseHandle, WAIT_OBJECT_0},
        System::{
            SystemServices::ACCESS_ALLOWED_ACE_TYPE,
            Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
        },
    };

    fn fake(mode: &str) -> (ShareManager, Receiver<ShareFrame>) {
        // Reutilizar el binario de pruebas también al filtrar con --bin app,
        // sin suponer la ruta de target ni que Cargo compiló los ejemplos.
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args([
            "--exact",
            "share::tests::helper_crash_stops_share",
            "--nocapture",
            "--",
        ]);
        cmd.stdout(std::process::Stdio::null());
        cmd.env("DL_FAKE_HELPER", mode);
        ShareManager::launch(cmd, ShareKind::Window, 1250, 24, Arc::default()).unwrap()
    }

    async fn receive<T>(rx: &mut Receiver<T>) -> T {
        timeout(Duration::from_secs(4), rx.recv())
            .await
            .unwrap()
            .unwrap()
    }

    async fn stopped(manager: &mut ShareManager) -> String {
        let ShareEvent::Stopped { reason } = receive(&mut manager.events).await;
        reason
    }

    /// M2: launching the helper (pipe, Job, process) never stalls the
    /// network runtime, which carries the call's audio.
    #[tokio::test]
    async fn start_does_not_block_the_runtime() {
        seam::LAUNCH.set(Some(|_| {
            thread::sleep(Duration::from_millis(300));
            Err(io::Error::other("lento"))
        }));
        let ticks = std::cell::Cell::new(0);
        let ticker = async {
            loop {
                tokio::time::sleep(Duration::from_millis(10)).await;
                ticks.set(ticks.get() + 1);
            }
        };
        tokio::select! {
            started = Sharing::start(ShareKind::Camera) => assert!(started.is_err()),
            () = ticker => unreachable!(),
        }
        // Blocked, it would tick once at most; Windows timers and a busy
        // machine (parallel tests) make 10 ms ticks slower than 10 ms.
        assert!(ticks.get() >= 5, "{} ticks", ticks.get());
        seam::LAUNCH.set(None);
    }

    /// E04 (review): one helper per kind at a time in the whole process.
    /// A launch dropped while it waits never runs, and the next one waits
    /// until the previous launch is over.
    #[tokio::test]
    async fn one_helper_per_kind_and_dropped_launch_never_runs() {
        use std::sync::atomic::AtomicUsize;
        static STARTED: AtomicUsize = AtomicUsize::new(0);
        static ENDED: AtomicUsize = AtomicUsize::new(0);
        static OVERLAP: AtomicBool = AtomicBool::new(false);
        seam::LAUNCH.set(Some(|_| {
            if STARTED.fetch_add(1, Ordering::SeqCst) != ENDED.load(Ordering::SeqCst) {
                OVERLAP.store(true, Ordering::SeqCst);
            }
            thread::sleep(Duration::from_millis(300));
            ENDED.fetch_add(1, Ordering::SeqCst);
            Err(io::Error::other("falso"))
        }));
        let poll_for = |ms| tokio::time::sleep(Duration::from_millis(ms));
        // A starts its launch and is dropped (the user turned it off).
        tokio::select! {
            _ = Sharing::start(ShareKind::Camera) => unreachable!("too fast"),
            () = poll_for(50) => {}
        }
        // C is turned on and off again while A's launch still runs.
        tokio::select! {
            _ = Sharing::start(ShareKind::Camera) => unreachable!("too fast"),
            () = poll_for(50) => {}
        }
        // B runs to the end.
        assert!(Sharing::start(ShareKind::Camera).await.is_err());
        assert_eq!(STARTED.load(Ordering::SeqCst), 2, "C ran");
        assert!(!OVERLAP.load(Ordering::SeqCst), "two launches at once");
        seam::LAUNCH.set(None);
    }

    #[tokio::test]
    async fn two_sources_but_one_launch_per_connection() {
        let _camera = slot(Source::Camera).try_acquire().unwrap();
        let _screen = slot(Source::Screen).try_acquire().unwrap();
        assert!(slot(Source::Camera).try_acquire().is_err());
        assert!(slot(Source::Screen).try_acquire().is_err());
    }

    #[tokio::test]
    async fn helper_crash_stops_share() {
        if std::env::var_os("DL_FAKE_HELPER").is_some() {
            return fake_helper::main();
        }
        let (mut manager, mut frames) = fake("crash");
        let frame = receive(&mut frames).await;
        assert!(frame.keyframe);
        assert_eq!(frame.ts, 90_000);
        assert_eq!(frame.data, [0, 0, 0, 1, 0x65, 0xb8]);
        manager.request_keyframe();
        assert!(stopped(&mut manager).await.contains("42"));
        assert!(frames.recv().await.is_none());
        assert!(manager.events.recv().await.is_none());
    }

    #[tokio::test]
    async fn keyframe_requests_rate_limited() {
        let (mut manager, mut frames) = fake("commands");
        let start = Instant::now();
        manager.request_keyframe();
        assert_eq!(receive(&mut frames).await.ts, 1);
        for _ in 0..1000 {
            manager.request_keyframe();
        }
        manager.set_paused(true);
        assert_eq!(receive(&mut frames).await.ts, 3);
        manager.set_paused(false);
        assert_eq!(receive(&mut frames).await.ts, 3);
        assert_eq!(receive(&mut frames).await.ts, 1);
        assert!(start.elapsed() >= Duration::from_millis(500));
        manager.stop();
        assert_eq!(stopped(&mut manager).await, "detenido");
        assert!(frames.recv().await.is_none());
    }

    #[tokio::test]
    async fn full_queue_requests_idr_and_keeps_four_frames() {
        let (mut manager, mut frames) = fake("flood");
        assert_eq!(stopped(&mut manager).await, SOURCE_GONE);
        for ts in 0..4 {
            assert_eq!(receive(&mut frames).await.ts, ts);
        }
        assert!(frames.recv().await.is_none());
    }

    #[tokio::test]
    async fn dropped_frame_skips_until_keyframe() {
        let (mut input, reader) = tokio::io::duplex(256);
        let (out, mut frames, mut extra) = outputs(2);
        let idr = Notify::new();
        let frame = |ts, flags| {
            ipc::Frame {
                ts,
                flags,
                data: &[1],
            }
            .encode()
            .unwrap()
        };
        let feed = async {
            input.write_all(&frame(0, ipc::KEYFRAME)).await.unwrap();
            input.write_all(&frame(1, 0)).await.unwrap();
            // El primer IDR también se pierde. Esperar cada descarte antes de
            // liberar huecos para que las tramas P siguientes sí quepan.
            for (ts, flags) in [(2, 0), (3, ipc::KEYFRAME)] {
                input.write_all(&frame(ts, flags)).await.unwrap();
                timeout(Duration::from_secs(4), idr.notified())
                    .await
                    .unwrap();
            }
            assert_eq!(receive(&mut frames).await.ts, 0);
            assert_eq!(receive(&mut frames).await.ts, 1);
            for (ts, flags) in [(4, 0), (5, 0), (6, ipc::KEYFRAME), (7, 0)] {
                input.write_all(&frame(ts, flags)).await.unwrap();
            }
            input
                .write_all(&ipc::Frame::end(8).encode().unwrap())
                .await
                .unwrap();
            let key = receive(&mut frames).await;
            assert!(key.keyframe);
            assert_eq!(key.ts, 6);
            assert_eq!(receive(&mut frames).await.ts, 7);
        };
        let (result, ()) = tokio::join!(read_frames(reader, out, &idr), feed);
        result.unwrap();
        assert!(extra.recv().await.is_none());
    }

    fn outputs(frames: usize) -> (Outputs, Receiver<ShareFrame>, Receiver<Extra>) {
        let (tx, rx) = mpsc::channel(frames);
        let (extra, notes) = mpsc::channel(EXTRA_QUEUE);
        (Outputs { frames: tx, extra }, rx, notes)
    }

    /// Audio y avisos van por su cola: llena, se pierde audio pero nunca un
    /// aviso, y el vídeo sigue sin pedir otro IDR.
    #[tokio::test]
    async fn audio_never_blocks_video_or_notes() {
        let (mut input, reader) = tokio::io::duplex(8192);
        let (out, mut frames, mut extra) = outputs(4);
        let idr = Notify::new();
        let feed = async move {
            let mut send = async |flags, ts, data: &[u8]| {
                let wire = ipc::Frame { flags, ts, data }.encode().unwrap();
                input.write_all(&wire).await.unwrap();
            };
            send(ipc::KEYFRAME, 0, &[1]).await;
            for n in 0..20 {
                send(ipc::AUDIO, n * 960, &[7; ipc::AUDIO_LEN]).await;
            }
            send(ipc::NOTE, 0, &[Note::Black as u8]).await;
            send(0, 1, &[1]).await;
            send(ipc::END, 2, &[]).await;
        };
        let (result, ()) = tokio::join!(read_frames(reader, out, &idr), feed);
        result.unwrap();
        assert_eq!(receive(&mut frames).await.ts, 0);
        assert_eq!(receive(&mut frames).await.ts, 1);
        let mut audio = 0;
        while let Some(x) = extra.recv().await {
            match x {
                Extra::Audio { ts, data } => {
                    assert_eq!((ts, data.len()), (audio * 960, ipc::AUDIO_LEN));
                    audio += 1;
                }
                Extra::Note(note) => assert_eq!(note, Note::Black),
                Extra::Preview(_) | Extra::Stats(..) => panic!("sin cámara"),
            }
        }
        assert_eq!(audio as usize, EXTRA_QUEUE - NOTE_ROOM);
        assert!(
            timeout(Duration::from_millis(20), idr.notified())
                .await
                .is_err()
        );
    }

    /// Las órdenes con datos salen enteras y en orden.
    #[tokio::test]
    async fn privacy_precedes_live_zoom_and_control() {
        let (writer, mut reader) = tokio::io::duplex(256);
        let (_paused, control) = watch::channel(false);
        let (_tx, mut orders) = mpsc::channel(8);
        let idr = Notify::new();
        let rules = crate::video_quality::effects::Effects {
            apps: vec!["privada.exe".into()],
            ..Default::default()
        };
        let (settings, effects) = watch::channel(rules.clone());
        let input = Inputs {
            control,
            effects: Some(effects),
            orders: &mut orders,
            idr: &idr,
        };
        let check = async {
            let size = reader.read_u16_le().await.unwrap();
            let mut buf = vec![0; size as usize];
            reader.read_exact(&mut buf).await.unwrap();
            assert_eq!(
                crate::video_quality::effects::Effects::decode(&buf).unwrap(),
                rules
            );
            settings.send_modify(|s| {
                s.zoom = 35;
                s.instant = true;
            });
            let mut zoom = [0; 3];
            reader.read_exact(&mut zoom).await.unwrap();
            assert_eq!(zoom, [13, 35, 3]);
        };
        tokio::select! {
            _=commands(writer,input)=>unreachable!(),
            result=time::timeout(Duration::from_secs(2),check)=>result.unwrap(),
        }
    }

    #[tokio::test]
    async fn live_orders_reach_the_helper_whole() {
        let (writer, mut output) = tokio::io::duplex(256);
        let (_paused, control) = watch::channel(false);
        let (tx, mut orders) = mpsc::channel(8);
        let idr = Notify::new();
        let order = Order {
            mode: 0,
            window: true,
            a: 0x1234,
            b: 77,
            size: (2560, 1440),
            fps: 90,
            kbps: 16_000,
        };
        let mut bytes = vec![ipc::Command::Source as u8];
        bytes.extend(order.encode());
        tx.send(bytes).await.unwrap();
        tx.send(vec![ipc::Command::AudioOff as u8]).await.unwrap();
        let input = Inputs {
            effects: None,
            control,
            orders: &mut orders,
            idr: &idr,
        };
        let mut got = [0; Order::LEN + 2];
        tokio::select! {
            _ = commands(writer, input) => unreachable!(),
            r = output.read_exact(&mut got) => { r.unwrap(); }
        }
        assert_eq!(got[0], 4);
        let body = got[1..=Order::LEN].try_into().unwrap();
        assert_eq!(Order::decode(body), order);
        assert_eq!(got[Order::LEN + 1], 6);
    }

    #[tokio::test]
    async fn dropping_receiver_stops_idle_helper_and_disconnects() {
        let (mut manager, mut frames) = fake("idle");
        assert_eq!(receive(&mut frames).await.ts, 1);
        drop(frames);
        assert_eq!(stopped(&mut manager).await, SOURCE_GONE);
    }

    #[tokio::test]
    async fn rejects_foreign_client_before_helper_connects() {
        let (mut manager, mut frames) = fake("wrong-pid");
        assert_eq!(stopped(&mut manager).await, "cliente de vídeo inesperado");
        assert!(frames.recv().await.is_none());
    }

    #[tokio::test]
    async fn forced_exit_preserves_transfer_error() {
        let (mut invalid, _frames) = fake("invalid-hang");
        let (mut ended, _other) = fake("end-hang");
        assert_eq!(
            stopped(&mut invalid).await,
            "trama de vídeo incompleta o inválida"
        );
        assert_eq!(stopped(&mut ended).await, "se perdió el auxiliar de vídeo");
    }

    #[tokio::test]
    async fn stop_timeout_does_not_report_job_exit_code() {
        let (mut manager, mut frames) = fake("hang");
        receive(&mut frames).await;
        manager.stop();
        assert_eq!(
            stopped(&mut manager).await,
            "se perdió el auxiliar de vídeo"
        );
    }

    /// The monitor chosen in the dialog reaches the helper as one plain
    /// word (negative coordinates included), and a missing helper says so.
    #[test]
    fn monitor_argument_and_missing_helper() {
        let mut cmd = Command::new(r"C:\DisCol\dl-video-helper.exe");
        cmd.args(["--monitor-at", "-1920:540", "--fps", "120"]);
        let line = String::from_utf16(&command_line(&cmd).unwrap()).unwrap();
        assert!(
            line.ends_with(" --monitor-at -1920:540 --fps 120\0"),
            "{line}"
        );
        let window = Some(Picked::Window {
            hwnd: 1234,
            pid: 56,
        });
        assert_eq!(
            picked_argument(ShareKind::Window, window).unwrap(),
            Some(("--window-id", "1234:56".into()))
        );
        assert_eq!(picked_argument(ShareKind::Camera, window).unwrap(), None);
        for (kind, source) in [
            (ShareKind::Screen, None),
            (ShareKind::Screen, window),
            (ShareKind::Window, Some(Picked::Screen(0, 0))),
        ] {
            assert!(picked_argument(kind, source).is_err());
        }
        let missing = start_error(&io::ErrorKind::NotFound.into());
        assert!(missing.contains("dl-video-helper.exe"));
        assert!(check_limits(20_000, 120).is_ok());
        assert!(check_limits(20_001, 60).is_err());
        assert!(check_limits(8_000, 121).is_err());
    }

    #[tokio::test]
    async fn helper_runs_in_executable_directory() {
        let (mut manager, _frames) = fake("cwd");
        assert_eq!(stopped(&mut manager).await, SOURCE_GONE);
    }

    #[tokio::test]
    async fn exit_codes_even_before_connect() {
        for (mode, expected) in [
            ("cancel", "la ventana elegida ya se cerró"),
            ("early", "Windows no permite capturar esa ventana"),
        ] {
            let (mut manager, _frames) = fake(mode);
            assert_eq!(stopped(&mut manager).await, expected);
        }
    }

    #[tokio::test]
    async fn drop_kills_unresponsive_helper() {
        let (manager, mut frames) = fake("hang");
        let pid = receive(&mut frames).await.ts;
        // SAFETY: solo se pide esperar al hijo cuyo PID envió por el pipe.
        let process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        assert!(!process.is_null());
        let start = Instant::now();
        drop(manager);
        let elapsed = start.elapsed();
        // SAFETY: handle privado abierto arriba, se cierra una vez tras la espera.
        let result = unsafe {
            let result = WaitForSingleObject(process, 1000);
            CloseHandle(process);
            result
        };
        assert_eq!(result, WAIT_OBJECT_0);
        assert!(elapsed < Duration::from_millis(1400), "{elapsed:?}");
    }

    #[tokio::test]
    async fn pipe_name_random_and_acl_user_only() {
        let (name, pipe) = create_pipe().unwrap();
        assert_ne!(name, create_pipe().unwrap().0);
        let guid = name.strip_prefix("dl-video-").unwrap();
        assert_eq!(guid.len(), 32);
        assert_ne!(u128::from_str_radix(guid, 16).unwrap(), 0);
        assert_eq!(pipe.info().unwrap().max_instances, 1);

        let mut storage = [0usize; 128];
        let descriptor = storage.as_mut_ptr().cast();
        let mut needed = 0;
        let mut acl = ptr::null_mut();
        let (mut present, mut defaulted) = (0, 0);
        let mut ace = ptr::null_mut();
        let mut token = [0usize; 32];
        let user = pipe_sid(&mut token, token_info).unwrap();
        // SAFETY: el descriptor que devuelve Windows y su única ACE siguen
        // respaldados por storage. El SID del usuario sigue en token.
        unsafe {
            assert_ne!(
                GetKernelObjectSecurity(
                    pipe.as_raw_handle(),
                    DACL_SECURITY_INFORMATION,
                    descriptor,
                    size_of_val(&storage) as u32,
                    &mut needed
                ),
                0
            );
            assert_ne!(
                GetSecurityDescriptorDacl(descriptor, &mut present, &mut acl, &mut defaulted),
                0
            );
            assert!(present != 0 && !acl.is_null());
            assert_eq!((*acl).AceCount, 1);
            assert_ne!(GetAce(acl, 0, &mut ace), 0);
            let allow = ace.cast::<ACCESS_ALLOWED_ACE>();
            assert_eq!(u32::from((*allow).Header.AceType), ACCESS_ALLOWED_ACE_TYPE);
            assert_eq!((*allow).Mask, FILE_GENERIC_READ | FILE_GENERIC_WRITE);
            assert_ne!(EqualSid((&raw mut (*allow).SidStart).cast(), user.Sid), 0);
        }
    }

    #[test]
    fn missing_logon_sid_falls_back_to_token_user() {
        let mut storage = [0usize; 32];
        let mut queried = Vec::new();
        let sid = pipe_sid(&mut storage, |token, class, buf| {
            queried.push(class);
            if class == TokenLogonSid {
                return Err(io::ErrorKind::NotFound.into());
            }
            token_info(token, class, buf)
        })
        .unwrap();
        assert_eq!(queried, [TokenLogonSid, TokenUser]);

        let mut expected = [0usize; 32];
        let len = token_info(&process_token().unwrap(), TokenUser, &mut expected).unwrap();
        assert!(len >= size_of::<TOKEN_USER>());
        // SAFETY: ambos SID proceden de Windows y conservan su almacenamiento alineado.
        unsafe {
            let user = &*expected.as_ptr().cast::<TOKEN_USER>();
            assert_ne!(EqualSid(sid.Sid, user.User.Sid), 0);
        }
    }

    #[tokio::test]
    async fn frame_over_cap_rejected() {
        let mut wire = Vec::new();
        for n in [0u32, 4, 1_048_577, u32::MAX] {
            let prefix = n.to_le_bytes();
            let error = read_frame(&mut &prefix[..], &mut wire).await.unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert_eq!(wire.capacity(), 0);
        }
        let mut input = 1_048_576u32.to_le_bytes().to_vec();
        input.resize(1_048_580, 0);
        let frame = read_frame(&mut &input[..], &mut wire).await.unwrap();
        assert_eq!(frame.data.len(), 1_048_571);
    }

    #[test]
    fn invalid_limits_rejected_before_spawn() {
        for (kind, kbps, fps) in [
            (ShareKind::Screen, 20_001, 30),
            (ShareKind::Camera, 0, 30),
            (ShareKind::Window, 2500, 121),
            (ShareKind::Camera, 2500, 0),
        ] {
            assert_eq!(
                ShareManager::start(kind, kbps, fps).err().unwrap().kind(),
                io::ErrorKind::InvalidInput
            );
        }
    }

    /// E04: a launch turned off while it waited never starts the helper
    /// (nothing is captured after the user already said no).
    #[test]
    fn cancelled_launch_never_spawns() {
        let cancelled = Arc::new(AtomicBool::new(true));
        let err = ShareManager::start_unless(ShareKind::Screen, 1250, 24, cancelled)
            .err()
            .unwrap();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    }
}
