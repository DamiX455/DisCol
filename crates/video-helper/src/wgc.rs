//! Windows Graphics Capture directo, sin crates intermedios: un solo
//! dispositivo D3D11 para todo el proceso (captura, conversión y
//! codificador), que sobrevive al cambiar de ventana o de pantalla, y
//! ningún borde alrededor de lo capturado.
use crate::{Result, capture::SelectionError};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use windows::{
    Foundation::TypedEventHandler,
    Graphics::{
        Capture::{
            Direct3D11CaptureFramePool, GraphicsCaptureAccess, GraphicsCaptureAccessKind,
            GraphicsCaptureItem, GraphicsCaptureSession,
        },
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
        SizeInt32,
    },
    Security::Authorization::AppCapabilityAccess::AppCapabilityAccessStatus,
    Win32::{
        Foundation::{HMODULE, HWND},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_HARDWARE,
            Direct3D11::{
                D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice,
                ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
            },
            Dxgi::IDXGIDevice,
            Gdi::HMONITOR,
        },
        System::WinRT::{
            Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
            Graphics::Capture::IGraphicsCaptureItemInterop,
        },
    },
    core::{Interface, factory},
};

const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;

#[derive(Clone)]
pub struct Gpu {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
}

// SAFETY: el contexto inmediato se protege en `new` (ID3D11Multithread) y el
// dispositivo D3D11 admite llamadas desde cualquier hilo.
unsafe impl Send for Gpu {}

impl Gpu {
    pub fn new() -> Result<Self> {
        let (mut device, mut context) = (None, None);
        // SAFETY: adaptador predeterminado y salidas COM vacías e independientes.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?
        };
        let (device, context) = (
            device.ok_or("sin dispositivo D3D11")?,
            context.ok_or("sin contexto D3D11")?,
        );
        // WGC, el conversor y el MFT comparten el dispositivo desde hilos
        // distintos: el contexto inmediato se protege antes del primer uso.
        let lock = context.cast::<ID3D11Multithread>()?;
        // SAFETY: contexto recién creado, aún sin otros hilos.
        let _ = unsafe { lock.SetMultithreadProtected(true) };
        Ok(Self { device, context })
    }

    fn winrt(&self) -> Result<IDirect3DDevice> {
        let dxgi: IDXGIDevice = self.device.cast()?;
        // SAFETY: dispositivo DXGI vivo; la envoltura toma su propia referencia.
        Ok(unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? }.cast()?)
    }
}

/// Permiso para capturar sin el borde amarillo. Una app de escritorio lo
/// recibe sin preguntar al usuario, salvo que lo haya negado en
/// Configuración › Privacidad. Sin él, Windows pinta el borde.
pub fn allow_borderless() -> bool {
    let status = GraphicsCaptureAccess::RequestAccessAsync(GraphicsCaptureAccessKind::Borderless)
        .and_then(|request| request.join());
    matches!(status, Ok(AppCapabilityAccessStatus::Allowed))
}

/// Qué capturar, ya comprobado.
pub enum Target {
    Window(HWND),
    Monitor(HMONITOR),
}

pub fn item(target: &Target) -> Result<GraphicsCaptureItem> {
    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    match target {
        Target::Window(hwnd) => {
            // SAFETY: HWND comprobado; uno caducado devuelve un error.
            let item = unsafe { interop.CreateForWindow(*hwnd) };
            item.map_err(|e| SelectionError::Refused(e).into())
        }
        // SAFETY: HMONITOR de una consulta reciente; uno caducado devuelve un error.
        Target::Monitor(monitor) => Ok(unsafe { interop.CreateForMonitor(*monitor)? }),
    }
}

/// Lo que recibe cada imagen. La textura solo vale durante la llamada.
pub trait Sink: Send + 'static {
    fn frame(&mut self, texture: &ID3D11Texture2D, size: (u32, u32)) -> Result<()>;
    fn closed(&mut self);
    fn failed(&mut self, error: crate::Error);
}

/// Los objetos que usa el aviso de imagen nueva.
struct Pool {
    device: IDirect3DDevice,
    size: Mutex<SizeInt32>,
}

// SAFETY: IDirect3DDevice de CreateDirect3D11DeviceFromDXGIDevice es ágil
// (WinRT) y solo se pasa a Recreate, sobre el dispositivo protegido.
unsafe impl Send for Pool {}
// SAFETY: igual que arriba; el tamaño va tras su propio Mutex.
unsafe impl Sync for Pool {}

/// Una captura en curso. Al soltarla no llega ninguna imagen más.
pub struct Session {
    item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    tokens: (i64, i64),
    halted: Arc<AtomicBool>,
    /// Compartido con los avisos: cerrojo para esperar al que esté en curso.
    running: Arc<Mutex<()>>,
}

impl Session {
    pub fn start(gpu: &Gpu, item: GraphicsCaptureItem, fps: u32, sink: impl Sink) -> Result<Self> {
        let size = item.Size()?;
        let device = gpu.winrt()?;
        // Una sola superficie: se convierte dentro del propio aviso.
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&device, FORMAT, 1, size)?;
        let session = pool.CreateCaptureSession(&item)?;
        // Windows 10 antiguo no conoce estas dos opciones: se sigue sin ellas.
        if let Err(e) = session.SetIsBorderRequired(false) {
            eprintln!("WGC: no se puede quitar el borde ({e})");
        }
        let interval = Duration::from_secs_f64(1.0 / f64::from(fps));
        let _ = session.SetMinUpdateInterval(interval.into());

        let halted = Arc::new(AtomicBool::new(false));
        let running = Arc::new(Mutex::new(()));
        let sink = Arc::new(Mutex::new(sink));
        let shared = Pool {
            device,
            size: Mutex::new(size),
        };
        let closed = item.Closed(&TypedEventHandler::new({
            let (halted, sink) = (halted.clone(), sink.clone());
            move |_, _| {
                if !halted.swap(true, Ordering::AcqRel)
                    && let Ok(mut sink) = sink.lock()
                {
                    sink.closed();
                }
                Ok(())
            }
        }))?;
        let arrived = pool.FrameArrived(&TypedEventHandler::new({
            let (halted, running) = (halted.clone(), running.clone());
            move |pool: windows::core::Ref<'_, Direct3D11CaptureFramePool>, _| {
                let Ok(_running) = running.lock() else {
                    return Ok(());
                };
                let Some(pool) = pool.as_ref().filter(|_| !halted.load(Ordering::Acquire)) else {
                    return Ok(());
                };
                if let Err(e) = arrived(pool, &shared, &sink)
                    && !halted.swap(true, Ordering::AcqRel)
                    && let Ok(mut sink) = sink.lock()
                {
                    sink.failed(format!("captura WGC: {e}").into());
                }
                Ok(())
            }
        }))?;
        let capture = Self {
            item,
            pool,
            session,
            tokens: (closed, arrived),
            halted,
            running,
        };
        capture.session.StartCapture()?;
        Ok(capture)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.halted.store(true, Ordering::Release);
        let _ = self.pool.RemoveFrameArrived(self.tokens.1);
        let _ = self.item.RemoveClosed(self.tokens.0);
        // Esperar al aviso en curso: no publica nada más después.
        drop(self.running.lock());
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

fn arrived(
    pool: &Direct3D11CaptureFramePool,
    shared: &Pool,
    sink: &Mutex<impl Sink>,
) -> Result<()> {
    // Un aviso puede llegar cuando otro ya recogió la imagen.
    let Ok(frame) = pool.TryGetNextFrame() else {
        return Ok(());
    };
    let content = frame.ContentSize()?;
    {
        let mut size = shared.size.lock().map_err(|_| "captura interrumpida")?;
        if *size != content {
            // La superficie aún tiene el tamaño anterior: se suelta y se
            // espera a una del tamaño nuevo.
            drop(frame);
            if content.Width > 0 && content.Height > 0 {
                pool.Recreate(&shared.device, FORMAT, 1, content)?;
                *size = content;
            }
            return Ok(());
        }
    }
    let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
    // SAFETY: superficie del pool D3D11, viva mientras viva `frame`.
    let texture: ID3D11Texture2D = unsafe { access.GetInterface()? };
    sink.lock()
        .map_err(|_| "captura interrumpida")?
        .frame(&texture, (content.Width as u32, content.Height as u32))
}
