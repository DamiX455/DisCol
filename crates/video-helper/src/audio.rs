//! Audio de lo compartido: WASAPI en bucle por proceso. De una ventana, solo
//! su programa con todos sus procesos hijos (los navegadores suenan desde
//! uno de ellos); de una pantalla, todo el equipo menos DisCol, para que la
//! llamada no vuelva como eco. Sale en tramas de 20 ms por el mismo pipe
//! que el vídeo; la app las codifica en Opus y las cifra.
//!
//! Nada de esto existe mientras el audio está apagado: se abre al
//! encenderlo y se suelta al apagarlo o al cambiar de fuente.
use crate::{Result, capture::Picked, ipc, pipe::Pipe};
use std::{
    mem::ManuallyDrop,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{HANDLE, HWND, WAIT_OBJECT_0},
        Media::Audio::*,
        System::{
            Com::{
                BLOB, COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize,
                StructuredStorage::{
                    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
                },
            },
            Threading::{CreateEventW, WaitForSingleObject},
            Variant::VT_BLOB,
        },
        UI::WindowsAndMessaging::{FindWindowExW, GetWindowThreadProcessId},
    },
    core::{IUnknown, Interface, Ref, implement, w},
};

const RATE: u32 = 48_000;
/// Estéreo de 16 bits: cuatro bytes por instante.
const BLOCK: usize = 4;
const FRAME_SAMPLES: u32 = RATE / 50;
pub const FRAME_BYTES: usize = FRAME_SAMPLES as usize * BLOCK;
/// Un salto del reloj mayor que este vuelve a fijar la marca de tiempo.
const JUMP: i64 = RATE as i64 * 60 / 1000;
/// Tras medio segundo de silencio exacto no se manda nada.
const QUIET: u32 = 25;

/// Qué se oye.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Heard {
    /// Este proceso y sus hijos.
    Only(u32),
    /// Todo menos este proceso y sus hijos.
    AllBut(u32),
}

impl Heard {
    pub fn of(picked: Picked, parent_pid: u32) -> Self {
        match picked {
            Picked::Monitor(..) => Self::AllBut(parent_pid),
            Picked::Window(hwnd, pid) => Self::Only(content_pid(hwnd).unwrap_or(pid)),
        }
    }
}

/// Las apps de la tienda viven en un marco de otro proceso
/// (ApplicationFrameHost): el que suena es el de la ventana interior.
fn content_pid(hwnd: isize) -> Option<u32> {
    // Con un padre nulo se buscaría en todo el escritorio.
    if hwnd == 0 {
        return None;
    }
    let frame = HWND(hwnd as *mut _);
    // SAFETY: consulta de solo lectura; sin ventana interior devuelve error.
    let inner =
        unsafe { FindWindowExW(Some(frame), None, w!("Windows.UI.Core.CoreWindow"), None) }.ok()?;
    let mut pid = 0;
    // SAFETY: salida u32 válida; con un HWND caducado queda en cero.
    unsafe { GetWindowThreadProcessId(inner, Some(&mut pid)) };
    (pid != 0).then_some(pid)
}

/// Origen común de las marcas de tiempo: siguen creciendo aunque el audio
/// se apague, se encienda o cambie de fuente.
fn epoch() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

/// Junta lo que llega de WASAPI en tramas de 20 ms con su marca.
#[derive(Default)]
struct Framer {
    data: Vec<u8>,
    /// Marca de la primera muestra de `data`.
    at: i64,
    started: bool,
    quiet: u32,
}

impl Framer {
    /// `now`: muestras desde el origen al terminar este bloque. `None` en
    /// `bytes`: silencio de `samples` muestras.
    fn push(
        &mut self,
        bytes: Option<&[u8]>,
        samples: usize,
        now: i64,
        mut send: impl FnMut(u32, &[u8]),
    ) {
        let begin = now - samples as i64;
        let expected = self.at + (self.data.len() / BLOCK) as i64;
        if !self.started || begin - expected > JUMP {
            // Nunca hacia atrás: el receptor descartaría lo repetido.
            self.data.clear();
            self.at = if self.started {
                begin.max(expected)
            } else {
                begin
            };
            self.started = true;
        }
        match bytes {
            Some(b) => self.data.extend_from_slice(b),
            None => self.data.resize(self.data.len() + samples * BLOCK, 0),
        }
        let whole = self.data.len() / FRAME_BYTES * FRAME_BYTES;
        for frame in self.data[..whole].as_chunks::<FRAME_BYTES>().0 {
            self.quiet = if frame.iter().all(|&b| b == 0) {
                self.quiet.saturating_add(1)
            } else {
                0
            };
            if self.quiet <= QUIET {
                send(self.at as u32, frame);
            }
            self.at += i64::from(FRAME_SAMPLES);
        }
        self.data.drain(..whole);
    }
}

pub struct Capture {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Capture {
    /// No espera: si el audio no se puede abrir, llega un aviso a la app y
    /// el vídeo sigue.
    pub fn start(heard: Heard, pipe: Pipe) -> Result<Self> {
        epoch();
        let stop = Arc::new(AtomicBool::new(false));
        let halted = stop.clone();
        let thread = thread::Builder::new().name("audio".into()).spawn(move || {
            if let Err(e) = listen(heard, &pipe, &halted) {
                eprintln!("audio: {e}");
                let _ = pipe.note(ipc::Note::AudioFailed);
            }
        })?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Como mucho lo que dura una espera (100 ms).
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Com;

impl Com {
    fn new() -> Result<Self> {
        // SAFETY: hilo propio, sin apartamento previo.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok()?;
        Ok(Self)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: equilibra el CoInitializeEx de este hilo.
        unsafe { CoUninitialize() };
    }
}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Activated(mpsc::SyncSender<()>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Activated_Impl {
    fn ActivateCompleted(
        &self,
        _: Ref<IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        let _ = self.0.try_send(());
        Ok(())
    }
}

fn activate(heard: Heard) -> Result<IAudioClient> {
    let (pid, mode) = match heard {
        Heard::Only(pid) => (pid, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE),
        Heard::AllBut(pid) => (pid, PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE),
    };
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: mode,
            },
        },
    };
    // ManuallyDrop: el BLOB apunta a la pila y PROPVARIANT intentaría
    // liberarlo con CoTaskMemFree.
    let variant = ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB {
                        cbSize: size_of_val(&params) as u32,
                        pBlobData: (&raw mut params).cast(),
                    },
                },
            }),
        },
    });
    let (tx, rx) = mpsc::sync_channel(1);
    let handler: IActivateAudioInterfaceCompletionHandler = Activated(tx).into();
    // SAFETY: `variant` y `params` viven hasta el final de la función, después
    // de que la activación haya terminado o vencido su plazo.
    let operation = unsafe {
        ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&raw const *variant),
            &handler,
        )?
    };
    rx.recv_timeout(Duration::from_secs(5))
        .map_err(|_| "Windows no abrió el audio a tiempo")?;
    let mut status = windows::core::HRESULT(0);
    let mut unknown: Option<IUnknown> = None;
    // SAFETY: operación terminada y dos salidas independientes.
    unsafe { operation.GetActivateResult(&mut status, &mut unknown)? };
    status.ok()?;
    Ok(unknown.ok_or("sin cliente de audio")?.cast()?)
}

fn listen(heard: Heard, pipe: &Pipe, stop: &AtomicBool) -> Result<()> {
    let _com = Com::new()?;
    let client = activate(heard)?;
    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: 2,
        nSamplesPerSec: RATE,
        nAvgBytesPerSec: RATE * BLOCK as u32,
        nBlockAlign: BLOCK as u16,
        wBitsPerSample: 16,
        cbSize: 0,
    };
    // SAFETY: cliente recién activado y formato PCM completo. Windows
    // convierte lo que suene a 48 kHz estéreo.
    unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK
                | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
            // 200 ms en unidades de 100 ns: margen ante un hilo ocupado.
            2_000_000,
            0,
            &format,
            None,
        )?
    };
    // SAFETY: evento privado de reinicio automático.
    let event = unsafe { CreateEventW(None, false, false, None)? };
    // SAFETY: único dueño del handle recién creado.
    let event = unsafe { OwnedHandle::from_raw_handle(event.0) };
    // SAFETY: cliente iniciado con EVENTCALLBACK y evento vivo hasta Stop.
    unsafe { client.SetEventHandle(HANDLE(event.as_raw_handle()))? };
    // SAFETY: servicio de captura del cliente inicializado.
    let capture: IAudioCaptureClient = unsafe { client.GetService()? };
    // SAFETY: cliente inicializado y parado.
    unsafe { client.Start()? };
    eprintln!("audio: {heard:?}");
    let result = pump(&capture, &event, pipe, stop);
    // SAFETY: cliente en marcha; tras Stop no se usa el evento.
    let _ = unsafe { client.Stop() };
    result
}

fn now() -> i64 {
    (epoch().elapsed().as_secs_f64() * f64::from(RATE)) as i64
}

fn pump(
    capture: &IAudioCaptureClient,
    event: &OwnedHandle,
    pipe: &Pipe,
    stop: &AtomicBool,
) -> Result<()> {
    let mut framer = Framer::default();
    let mut failed = None;
    while !stop.load(Ordering::Acquire) {
        // SAFETY: evento vivo durante la espera.
        let woke = unsafe { WaitForSingleObject(HANDLE(event.as_raw_handle()), 100) };
        let mut any = false;
        let mut send = |ts: u32, data: &[u8]| {
            let frame = ipc::Frame {
                flags: ipc::AUDIO,
                ts,
                data,
            };
            if let Err(e) = frame
                .encode()
                .map_err(Into::into)
                .and_then(|w| pipe.send(&w))
            {
                failed = Some(e);
            }
        };
        loop {
            // SAFETY: cliente de captura en marcha.
            if unsafe { capture.GetNextPacketSize()? } == 0 {
                break;
            }
            let (mut data, mut samples, mut flags) = (std::ptr::null_mut(), 0, 0);
            // SAFETY: salidas independientes; el búfer se devuelve abajo.
            unsafe { capture.GetBuffer(&mut data, &mut samples, &mut flags, None, None)? };
            any = true;
            let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null();
            let bytes = (!silent).then(|| {
                // SAFETY: WASAPI garantiza `samples` bloques hasta ReleaseBuffer.
                unsafe { std::slice::from_raw_parts(data.cast_const(), samples as usize * BLOCK) }
            });
            framer.push(bytes, samples as usize, now(), &mut send);
            // SAFETY: se devuelve entero el búfer recién leído.
            unsafe { capture.ReleaseBuffer(samples)? };
        }
        if !any && woke != WAIT_OBJECT_0 && framer.started {
            // Nadie suena: se rellena con silencio para cerrar la ráfaga.
            framer.push(None, RATE as usize / 10, now(), &mut send);
        }
        if let Some(e) = failed.take() {
            return Err(e);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_are_whole_and_time_never_goes_back() {
        let mut f = Framer::default();
        let mut out = Vec::new();
        let loud = vec![1u8; 480 * BLOCK];
        for i in 1..=4 {
            f.push(Some(&loud), 480, i * 480, |ts, d| out.push((ts, d.len())));
        }
        assert_eq!(out, [(0, FRAME_BYTES), (960, FRAME_BYTES)]);
        // Un hueco de un segundo adelanta la marca; un retraso, no la atrasa.
        out.clear();
        f.push(Some(&loud), 480, 50_000, |ts, d| out.push((ts, d.len())));
        f.push(Some(&loud), 480, 50_100, |ts, d| out.push((ts, d.len())));
        assert_eq!(out, [(49_520, FRAME_BYTES)]);
    }

    #[test]
    fn long_silence_is_not_sent() {
        let mut f = Framer::default();
        let mut n = 0;
        for i in 1..=100 {
            f.push(None, 960, i * 960, |_, _| n += 1);
        }
        assert_eq!(n, QUIET);
        f.push(Some(&[7; FRAME_BYTES]), 960, 101 * 960, |_, _| n += 1);
        assert_eq!(n, QUIET + 1);
    }

    #[test]
    fn window_hears_its_program_and_screen_skips_discol() {
        assert_eq!(Heard::of(Picked::Window(0, 7), 9), Heard::Only(7));
        assert_eq!(Heard::of(Picked::Monitor(0, 0), 9), Heard::AllBut(9));
    }
}
