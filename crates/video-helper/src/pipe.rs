//! Un evento OVERLAPPED por operación. La lectura no queda detrás de una
//! escritura bloqueada y sigue viva durante ReadSample.
use crate::{
    Result,
    ipc::{self, Command, Order},
};
use std::{
    fs::{File, OpenOptions},
    io,
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Receiver},
    },
    thread,
};
use windows::Win32::{
    Foundation::{ERROR_IO_PENDING, HANDLE, WAIT_OBJECT_0},
    Storage::FileSystem::{FILE_FLAG_OVERLAPPED, ReadFile, SECURITY_IDENTIFICATION, WriteFile},
    System::{
        IO::{GetOverlappedResult, OVERLAPPED},
        Pipes::GetNamedPipeServerProcessId,
        Threading::{
            CreateEventW, GetCurrentProcess, INFINITE, OpenProcess, PROCESS_SYNCHRONIZE,
            TerminateProcess, WaitForMultipleObjects,
        },
    },
};

fn terminate(code: u32) -> ! {
    // SAFETY: el pseudohandle pertenece a este proceso y no se cierra.
    let current = unsafe { GetCurrentProcess() };
    // SAFETY: solo terminamos este auxiliar desechable, incluso con E/S pendiente.
    let _ = unsafe { TerminateProcess(current, code) };
    std::process::abort()
}

#[derive(Default)]
pub struct Control {
    pub effects: crate::effects::Effects,
    pub zoom: AtomicUsize,
    pub downscale: AtomicBool,
    pub compact: AtomicBool,
    pub stats: AtomicBool,
    pub feedback: AtomicUsize,
    epoch: AtomicUsize,
    keyframe: AtomicBool,
}

impl Control {
    pub fn epoch(&self) -> usize {
        self.epoch.load(Ordering::Acquire)
    }

    pub fn paused(&self) -> bool {
        self.epoch() & 1 != 0
    }

    pub fn take_request(&self) -> bool {
        self.keyframe.swap(false, Ordering::AcqRel)
    }

    pub(crate) fn command(&self, cmd: Command) {
        match cmd {
            Command::Compact | Command::Full => self
                .compact
                .store(cmd == Command::Compact, Ordering::Release),
            Command::Stats => self.stats.store(true, Ordering::Release),
            Command::Congested => self.feedback.store(2, Ordering::Release),
            Command::Clear => self.feedback.store(1, Ordering::Release),
            Command::Keyframe => self.keyframe.store(true, Ordering::Release),
            Command::TogglePause => {
                let resume = self.paused();
                if resume {
                    self.keyframe.store(true, Ordering::Release);
                }
                self.epoch.fetch_add(1, Ordering::AcqRel);
            }
            Command::Stop => terminate(0),
            // Van por el canal de órdenes (`Pipe::connect`).
            Command::Zoom | Command::Source | Command::AudioOn | Command::AudioOff => {}
        }
    }
}

/// Lo que la app cambia con la emisión en marcha.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Source(Order),
    Audio(bool),
}

/// El pipe y el cerrojo de escritura: vídeo y audio salen de dos hilos y
/// cada trama tiene que llegar entera.
#[derive(Clone)]
pub struct Pipe(Arc<File>, Arc<Mutex<()>>);

impl Pipe {
    #[cfg(test)]
    pub fn connect(name: &str, parent_pid: u32) -> Result<(Self, Arc<Control>, Receiver<Change>)> {
        Self::configured(false, name, parent_pid)
    }

    pub fn configured(
        configured: bool,
        name: &str,
        parent_pid: u32,
    ) -> Result<(Self, Arc<Control>, Receiver<Change>)> {
        let (pipe, parent) = Self::open(name, parent_pid)?;
        let reader = pipe.clone();
        let (changes, received) = mpsc::channel();
        let mut state = Control::default();
        if configured {
            let mut len = [0; 2];
            reader.read_exact(&parent, &mut len);
            let mut data = vec![0; u16::from_le_bytes(len) as usize];
            reader.read_exact(&parent, &mut data);
            state.effects = crate::effects::Effects::decode(&data)?;
            state.zoom.store(
                usize::from(state.effects.zoom)
                    | ((state.effects.follow as usize) << 8)
                    | ((state.effects.instant as usize) << 9),
                Ordering::Release,
            );
        }
        let control = Arc::new(state);
        let state = control.clone();
        thread::Builder::new()
            .name("órdenes".into())
            .spawn(move || {
                let mut byte = [0];
                loop {
                    let read = reader.transfer(Some(&parent), |handle, op| {
                        // SAFETY: transfer mantiene op y el préstamo exclusivo de byte hasta completar.
                        unsafe { ReadFile(handle, Some(&mut byte), None, Some(op)) }
                    });
                    if !matches!(read, Ok(1)) {
                        // El auxiliar es desechable. Ni la captura ni una cámara
                        // bloqueada deben impedir salir al desaparecer el servidor.
                        terminate(0);
                    }
                    match Command::try_from(byte[0]) {
                        Ok(Command::Zoom) => {
                            let mut zoom = [0; 2];
                            reader.read_exact(&parent, &mut zoom);
                            if !matches!(zoom[0], 10 | 15..=40) || zoom[1] > 3 {
                                terminate(2);
                            }
                            state
                                .zoom
                                .store(u16::from_le_bytes(zoom).into(), Ordering::Release);
                        }
                        Ok(Command::Source) => {
                            let mut order = [0; Order::LEN];
                            reader.read_exact(&parent, &mut order);
                            let _ = changes.send(Change::Source(Order::decode(&order)));
                        }
                        Ok(cmd @ (Command::AudioOn | Command::AudioOff)) => {
                            let _ = changes.send(Change::Audio(cmd == Command::AudioOn));
                        }
                        Ok(cmd) => state.command(cmd),
                        Err(_) => terminate(2),
                    }
                }
            })?;
        Ok((pipe, control, received))
    }

    /// Abre el pipe y comprueba que el servidor es el padre. Devuelve también
    /// el handle del padre para vigilarlo durante las lecturas.
    pub fn open(name: &str, parent_pid: u32) -> Result<(Self, OwnedHandle)> {
        // SAFETY: solo se solicita esperar al proceso indicado, sin heredar el handle.
        let parent = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, parent_pid)? };
        // SAFETY: OpenProcess devuelve un handle propio que se transfiere una sola vez.
        let parent = unsafe { OwnedHandle::from_raw_handle(parent.0) };
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(FILE_FLAG_OVERLAPPED.0)
            .security_qos_flags(SECURITY_IDENTIFICATION.0)
            .open(format!(r"\\.\pipe\{name}"))?;
        let pipe = Self(Arc::new(file), Arc::default());
        let mut server_pid = 0;
        // SAFETY: el cliente del pipe sigue abierto y el PID cabe en el u32 de salida.
        unsafe { GetNamedPipeServerProcessId(pipe.handle(), &mut server_pid)? };
        if server_pid != parent_pid {
            return Err("el PID del servidor del pipe no coincide con --parent-pid".into());
        }
        Ok((pipe, parent))
    }

    /// Llena `buf` entero. El fin del pipe o del padre termina el auxiliar
    /// con 0, como el lector de órdenes.
    pub fn read_exact(&self, parent: &OwnedHandle, mut buf: &mut [u8]) {
        while !buf.is_empty() {
            let chunk = &mut *buf;
            let read = self.transfer(Some(parent), |handle, op| {
                // SAFETY: transfer mantiene op y el préstamo exclusivo de chunk hasta completar.
                unsafe { ReadFile(handle, Some(chunk), None, Some(op)) }
            });
            match read {
                Ok(n) if n > 0 => buf = &mut buf[n..],
                _ => terminate(0),
            }
        }
    }

    fn handle(&self) -> HANDLE {
        HANDLE(self.0.as_raw_handle())
    }

    fn transfer(
        &self,
        parent: Option<&OwnedHandle>,
        begin: impl FnOnce(HANDLE, *mut OVERLAPPED) -> windows::core::Result<()>,
    ) -> Result<usize> {
        // SAFETY: evento privado, sin nombre, de reinicio manual para una única operación.
        let ev = unsafe { CreateEventW(None, true, false, None)? };
        // SAFETY: único dueño del handle devuelto por CreateEventW.
        let _guard = unsafe { OwnedHandle::from_raw_handle(ev.0) };
        let mut op = OVERLAPPED {
            hEvent: ev,
            ..Default::default()
        };
        let pending = match begin(self.handle(), &mut op) {
            Ok(()) => false,
            Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => true,
            Err(e) => return Err(e.into()),
        };
        if let Some(parent) = parent {
            let handles = [HANDLE(parent.as_raw_handle()), ev];
            // El padre tiene prioridad incluso ante un flujo continuo de órdenes.
            let timeout = if pending { INFINITE } else { 0 };
            // SAFETY: ambos handles permanecen abiertos durante toda la espera.
            let result = unsafe { WaitForMultipleObjects(&handles, false, timeout) };
            if result == WAIT_OBJECT_0 {
                terminate(0);
            }
            if result.0 != WAIT_OBJECT_0.0 + 1
                && (pending || result != windows::Win32::Foundation::WAIT_TIMEOUT)
            {
                terminate(2);
            }
        }
        let mut n = 0;
        // SAFETY: mismo pipe y OVERLAPPED sin mover. La espera conserva vivos el
        // evento y el búfer prestado hasta que Windows deja de utilizarlos.
        unsafe { GetOverlappedResult(self.handle(), &op, &mut n, true)? };
        Ok(n as usize)
    }

    /// Un aviso para la app, sin dejar de emitir.
    pub fn note(&self, note: ipc::Note) -> Result<()> {
        let frame = ipc::Frame {
            flags: ipc::NOTE,
            ts: 0,
            data: &[note as u8],
        };
        self.send(&frame.encode()?)
    }

    /// Una trama entera; espera a la que esté saliendo.
    pub fn send(&self, mut bytes: &[u8]) -> Result<()> {
        let _turn = self.1.lock().map_err(|_| "escritura interrumpida")?;
        while !bytes.is_empty() {
            let n = self.transfer(None, |handle, op| {
                // SAFETY: bytes es inmutable y transfer espera la finalización de op.
                unsafe { WriteFile(handle, Some(bytes), None, Some(op)) }
            })?;
            if n == 0 {
                return Err(io::Error::from(io::ErrorKind::WriteZero).into());
            }
            bytes = &bytes[n..];
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parent_pid_mismatch_rejected() -> Result<()> {
        if std::env::var_os("DL_WAIT_FOR_PID_CHECK").is_some() {
            thread::sleep(std::time::Duration::from_secs(5));
            return Ok(());
        }
        let server = crate::support::Server::new()?;
        // Un proceso real que existe pero no es el servidor.
        let mut other = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", "pipe::tests::parent_pid_mismatch_rejected"])
            .env("DL_WAIT_FOR_PID_CHECK", "1")
            .spawn()?;
        let result = Pipe::connect(&server.name, other.id());
        let _ = other.kill();
        other.wait()?;
        assert!(
            result
                .err()
                .is_some_and(|e| e.to_string().contains("no coincide"))
        );
        Ok(())
    }

    #[test]
    fn parent_exit_with_inherited_pipe() -> Result<()> {
        use std::{
            env,
            io::Read,
            process,
            time::{Duration, Instant},
        };
        const ROLE: &str = "DL_PIPE_ORPHAN_TEST";
        let spawn = || -> Result<process::Command> {
            let mut command = process::Command::new(env::current_exe()?);
            command.args([
                "--exact",
                "pipe::tests::parent_exit_with_inherited_pipe",
                "--nocapture",
            ]);
            Ok(command)
        };
        match env::var(ROLE).as_deref() {
            Ok("server") => {
                let server = crate::support::Server::new()?;
                // Mantener deliberadamente el servidor abierto en el propio hijo
                // impide el EOF al salir este proceso.
                let mut child = spawn()?
                    .env(ROLE, "client")
                    .env("DL_TEST_PIPE", &server.name)
                    .env("DL_PARENT_PID", process::id().to_string())
                    .stdin(server.duplicate()?)
                    .spawn()?;
                let mut file = server.accept(&mut child)?;
                let mut ready = [0];
                file.read_exact(&mut ready)?;
                assert_eq!(ready, [42]);
                println!("cliente listo");
                // El supervisor espera el cierre de stdout de ambos procesos.
                drop(child);
            }
            Ok("client") => {
                let (pipe, _, _) = Pipe::connect(
                    &env::var("DL_TEST_PIPE")?,
                    env::var("DL_PARENT_PID")?.parse()?,
                )?;
                pipe.send(&[42])?;
                thread::sleep(Duration::from_secs(4));
                panic!("el auxiliar sobrevivió al servidor");
            }
            _ => {
                let start = Instant::now();
                let output = spawn()?.env(ROLE, "server").output()?;
                assert!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
                assert!(String::from_utf8_lossy(&output.stdout).contains("cliente listo"));
                assert!(start.elapsed() < Duration::from_secs(3));
            }
        }
        Ok(())
    }

    #[test]
    fn pipe_lifecycle() -> Result<()> {
        use crate::support::{Server, wait_exit};
        use std::{
            env,
            io::{Read, Write},
            process,
        };
        const NAME: &str = "DL_TEST_PIPE";
        if let Ok(name) = env::var(NAME) {
            let (pipe, _, _) = Pipe::connect(&name, env::var("DL_PARENT_PID")?.parse()?)?;
            pipe.send(&[42])?;
            // El servidor no consume este bloque. Stop y EOF deben funcionar
            // mientras hay una escritura en curso, sin abrir cámara ni pantalla.
            let _ = pipe.send(&vec![0; 2 * 1024 * 1024]);
            thread::sleep(std::time::Duration::from_secs(3));
            return Err("no se atendió el pipe".into());
        }
        for stop in [true, false] {
            let server = Server::new()?;
            let mut child = process::Command::new(env::current_exe()?)
                .args(["--exact", "pipe::tests::pipe_lifecycle", "--nocapture"])
                .env(NAME, &server.name)
                .env("DL_PARENT_PID", process::id().to_string())
                .stdout(process::Stdio::null())
                .spawn()?;
            let mut file = server.accept(&mut child)?;
            let mut ready = [0];
            file.read_exact(&mut ready)?;
            assert_eq!(ready, [42]);
            if stop {
                file.write_all(&[Command::Stop as u8])?;
            } else {
                drop(file);
            }
            let elapsed = wait_exit(&mut child)?;
            eprintln!("stop={stop}: {elapsed:.1?}");
        }
        Ok(())
    }

    #[test]
    fn camera_profile_is_reversible() {
        let ctl = Control::default();
        assert!(!ctl.compact.load(Ordering::Acquire));
        ctl.command(Command::Compact);
        assert!(ctl.compact.load(Ordering::Acquire));
        ctl.command(Command::Full);
        assert!(!ctl.compact.load(Ordering::Acquire));
    }
    #[test]
    fn resume_requires_idr() {
        let ctl = Control::default();
        ctl.command(Command::TogglePause);
        assert!(ctl.paused());
        ctl.command(Command::TogglePause);
        assert!(!ctl.paused());
        assert!(ctl.take_request());
        assert!(!ctl.take_request());
        ctl.command(Command::Keyframe);
        assert!(ctl.take_request());
    }
}
