use crate::{
    Result, Source,
    audio::{self, Heard},
    encoder::{Config, Retry},
    gpu::{Processor, Surface},
    ipc, mf,
    pipe::{Change, Control, Pipe},
    scale::{convert_bgra, scale_to},
    wgc::{self, Gpu, Session, Sink, Target},
};
use std::{
    sync::{
        Arc, Mutex,
        mpsc::{Receiver, Sender},
    },
    time::{Duration, Instant},
};
use windows::Win32::{
    Graphics::{Direct3D11::*, Dxgi::Common::DXGI_SAMPLE_DESC},
    Media::MediaFoundation::*,
};
use windows::core::{AgileReference, IUnknown, Interface};

#[cfg(test)]
mod desktop_tests;

#[derive(Default)]
pub struct Image {
    pub width: usize,
    pub height: usize,
    pub data: Vec<u8>,
    pub native: Option<Native>,
}

#[derive(Clone)]
pub enum Native {
    Desktop(Arc<Surface>),
    Camera(AgileReference<IUnknown>, usize),
}

impl Native {
    pub fn camera(sample: &IMFSample, pitch: usize) -> Result<Self> {
        // IMFSample no registra su propio proxy. Se resuelve IUnknown en el
        // apartamento MTA del codificador y allí se consulta IMFSample.
        Ok(Self::Camera(AgileReference::new(&sample.cast()?)?, pitch))
    }

    fn size(&self) -> (usize, usize) {
        match self {
            Self::Desktop(s) => s.size,
            Self::Camera(..) => (1280, 720),
        }
    }

    pub fn device(&self) -> Option<&windows::Win32::Graphics::Direct3D11::ID3D11Device> {
        match self {
            Self::Desktop(s) => Some(&s.device),
            Self::Camera(..) => None,
        }
    }

    pub fn buffer(&self) -> Result<IMFMediaBuffer> {
        match self {
            Self::Desktop(s) => s.buffer(),
            Self::Camera(reference, pitch) => {
                let sample: IMFSample = reference.resolve()?.cast()?;
                // SAFETY: muestra de cámara resuelta en este hilo MTA.
                if *pitch != 1280 || unsafe { sample.GetBufferCount()? } != 1 {
                    return Err("la cámara requiere compactar NV12 por software".into());
                }
                // SAFETY: se comprobó que la muestra tiene exactamente un búfer.
                let buf = unsafe { sample.GetBufferByIndex(0)? };
                // SAFETY: búfer de la muestra viva, antes de prestarlo al MFT.
                if unsafe { buf.GetCurrentLength()? } != 1280 * 1080 {
                    return Err("la cámara no entregó NV12 compacto".into());
                }
                Ok(buf)
            }
        }
    }

    pub fn download(&self, data: &mut Vec<u8>) -> Result<()> {
        match self {
            Self::Desktop(s) => s.download(data),
            Self::Camera(reference, pitch) => {
                let sample: IMFSample = reference.resolve()?.cast()?;
                // SAFETY: muestra de la cámara viva durante la compactación por software.
                let buffer = unsafe { sample.ConvertToContiguousBuffer()? };
                copy_camera_frame(&buffer, *pitch, data)
            }
        }
    }
}

pub enum Event {
    Closed,
    Failure(crate::Error),
    /// Otra fuente u otra calidad desde ya: fps y bits por segundo.
    Changed {
        replacement: Option<(Picked, Latest)>,
        mode: u8,
        fps: u32,
        bitrate: u32,
    },
}

#[derive(Clone)]
pub struct Feed {
    pub tx: Sender<Event>,
    pub latest: Latest,
    pub fps: u32,
    /// Tamaño máximo de salida (calidad elegida).
    pub max: (u32, u32),
    pub control: Arc<Control>,
}

// Solo se conserva la última imagen pendiente. La vía GPU intercambia referencias,
// la cámara presta la muestra MF y la conversión por CPU reutiliza los vectores.
#[derive(Default)]
struct Slot {
    image: Image,
    changed: bool,
}

#[derive(Default, Clone)]
pub struct Latest(Arc<Mutex<Slot>>);

impl Latest {
    pub fn publish(&self, width: usize, height: usize, data: &mut Vec<u8>) -> Result<()> {
        let mut slot = self
            .0
            .lock()
            .map_err(|_| "intercambio de vídeo interrumpido")?;
        slot.image.native = None;
        slot.image.width = width;
        slot.image.height = height;
        std::mem::swap(&mut slot.image.data, data);
        slot.changed = true;
        Ok(())
    }

    fn publish_native(&self, native: Native) -> Result<()> {
        let mut slot = self
            .0
            .lock()
            .map_err(|_| "intercambio de vídeo interrumpido")?;
        (slot.image.width, slot.image.height) = native.size();
        slot.image.native = Some(native);
        slot.image.data.clear();
        slot.changed = true;
        Ok(())
    }

    pub fn update(&self, current: &mut Image) -> Result<bool> {
        let mut slot = self
            .0
            .lock()
            .map_err(|_| "intercambio de vídeo interrumpido")?;
        let fresh = slot.changed;
        if fresh {
            std::mem::swap(&mut slot.image, current);
            slot.image.native = None;
            slot.changed = false;
        }
        Ok(fresh)
    }
}

#[derive(Debug)]
pub enum SelectionError {
    /// Windows no deja capturar esa ventana.
    Refused(windows::core::Error),
    /// La pantalla que eligió la app ya no está conectada.
    MonitorGone,
    /// La ventana elegida se cerró (o su HWND ya es de otro proceso).
    WindowGone,
    /// La cámara que eligió la app ya no está conectada.
    CameraGone,
}

impl std::fmt::Display for SelectionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(e) => write!(f, "Windows no permite capturar la ventana ({e})"),
            Self::WindowGone => write!(f, "la ventana elegida ya se cerró"),
            Self::MonitorGone => write!(f, "la pantalla elegida ya no está conectada"),
            Self::CameraGone => write!(f, "la cámara elegida no está conectada"),
        }
    }
}

impl std::error::Error for SelectionError {}

/// Lo que la app pide capturar. No se usa el selector de Windows: en
/// algunos equipos no se abre (CapturePicker sin registrar).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Picked {
    /// Un punto de la pantalla, en coordenadas virtuales.
    Monitor(i32, i32),
    /// HWND y el proceso al que pertenecía al elegirla.
    Window(isize, u32),
}

/// Lo que hace falta para cambiar la emisión en marcha y para su audio.
pub struct Live {
    pub changes: Receiver<Change>,
    pub pipe: Pipe,
    pub parent_pid: u32,
    pub audio: bool,
    /// La cámara elegida; 0: la primera.
    pub camera: u64,
}

/// Captura hasta que la fuente se cierre. Las órdenes de la app cambian de
/// fuente, de calidad o de audio sin cortar la emisión.
pub fn start(source: Source, picked: Option<Picked>, mut feed: Feed, live: Live) -> Result<()> {
    if source == Source::Camera {
        return camera(feed, live.camera);
    }
    crate::privacy::enable_dpi();
    let mut picked = picked.ok_or("falta la pantalla o la ventana")?;
    let Live {
        changes,
        pipe,
        parent_pid,
        audio: mut wanted,
        camera: _,
    } = live;
    // Primero la fuente: si ya no existe, no se crea nada más.
    let mut target = find(picked)?;
    let mut item = wgc::item(&target)?;
    let gpu = Gpu::new()?;
    if !wgc::allow_borderless() {
        let _ = pipe.note(ipc::Note::Border);
    }
    let listen = |on: bool, picked: Picked| -> Option<audio::Capture> {
        if !on {
            return None;
        }
        // El audio puede reactivarse mucho después de elegir la ventana.
        // Si Windows reutilizó el HWND, jamás abrimos el PID anterior.
        find(picked)
            .and_then(|_| audio::Capture::start(Heard::of(picked, parent_pid), pipe.clone()))
            .inspect_err(|e| {
                eprintln!("audio: {e}");
                let _ = pipe.note(ipc::Note::AudioFailed);
            })
            .ok()
    };
    let begin = |item, target: &Target, feed: &Feed, source: Picked| -> Result<Session> {
        if let Target::Window(hwnd) = target
            && hidden(*hwnd)
        {
            let _ = pipe.note(ipc::Note::Hidden);
        }
        let black = Black::new(pipe.clone(), matches!(target, Target::Window(_)));
        let mut effects = crate::privacy::Effects::default();
        if let Target::Monitor(m) = target {
            effects.bind_monitor(m.0 as isize);
        }
        Session::start(
            &gpu,
            item,
            feed.fps,
            Desktop {
                effects,
                source: Some(source),
                ..Desktop::new(gpu.clone(), feed.clone(), Some(black))
            },
        )
    };
    let mut session = begin(item, &target, &feed, picked)?;
    let mut sound = listen(wanted, picked);
    // El canal solo se cierra con el proceso.
    while let Ok(change) = changes.recv() {
        match change {
            Change::Audio(on) if on == wanted => {}
            Change::Audio(on) => {
                wanted = on;
                drop(sound.take());
                sound = listen(wanted, picked);
            }
            Change::Source(order) => {
                let next = if order.window {
                    Picked::Window(order.a as isize, order.b as u32)
                } else {
                    Picked::Monitor(order.a as i32, order.b as i32)
                };
                let found = crate::check_limits(order.fps, order.kbps, order.size)
                    .and_then(|()| find(next))
                    .and_then(|t| Ok((wgc::item(&t)?, t)));
                (item, target) = match found {
                    Ok(found) => found,
                    Err(e) => {
                        eprintln!("WGC: sigue la fuente anterior ({e})");
                        let _ = pipe.note(ipc::Note::Kept);
                        continue;
                    }
                };
                // La candidata publica en otro buzón. Si WGC no arranca,
                // la sesión anterior y su audio siguen intactos.
                let candidate = Feed {
                    latest: Latest::default(),
                    fps: order.fps,
                    max: order.size,
                    ..feed.clone()
                };
                let Ok(new_session) = begin(item, &target, &candidate, next) else {
                    let _ = pipe.note(ipc::Note::Kept);
                    continue;
                };
                if next != picked {
                    drop(sound.take());
                }
                drop(session);
                session = new_session;
                feed = candidate;
                feed.tx.send(Event::Changed {
                    replacement: Some((next, feed.latest.clone())),
                    mode: order.mode,
                    fps: order.fps,
                    bitrate: order.kbps * 1000,
                })?;

                if next != picked {
                    picked = next;
                    sound = listen(wanted, picked);
                }
                let _ = pipe.note(ipc::Note::Switched);
            }
        }
    }
    drop((session, sound));
    Ok(())
}

fn find(picked: Picked) -> Result<Target> {
    match picked {
        Picked::Monitor(x, y) => monitor_at((x, y)),
        Picked::Window(hwnd, pid) => window_item(hwnd, pid),
    }
}

/// La ventana pidió a Windows no aparecer en capturas (gestores de
/// contraseñas, reproductores protegidos): saldrá en negro o no saldrá.
fn hidden(hwnd: windows::Win32::Foundation::HWND) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::GetWindowDisplayAffinity;
    let mut affinity = 0;
    // SAFETY: consulta de solo lectura con salida u32.
    unsafe { GetWindowDisplayAffinity(hwnd, &mut affinity) }.is_ok() && affinity != 0
}

/// La ventana elegida, si aún existe y sigue siendo del mismo proceso:
/// Windows reutiliza los HWND.
fn window_item(hwnd: isize, pid: u32) -> Result<Target> {
    use windows::Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{GetWindowThreadProcessId, IsWindow},
    };
    let handle = HWND(hwnd as *mut _);
    let mut owner = 0;
    // SAFETY: consulta de solo lectura; un HWND caducado devuelve FALSE.
    let alive = unsafe { IsWindow(Some(handle)) }.as_bool();
    // SAFETY: salida u32 válida; con un HWND caducado queda en cero.
    unsafe { GetWindowThreadProcessId(handle, Some(&mut owner)) };
    if !alive || pid == 0 || owner != pid {
        return Err(SelectionError::WindowGone.into());
    }
    Ok(Target::Window(handle))
}

/// La pantalla que contiene el punto, o un error si ya no hay ninguna.
fn monitor_at((x, y): (i32, i32)) -> Result<Target> {
    use windows::Win32::{
        Foundation::POINT,
        Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromPoint},
    };
    // SAFETY: consulta sin punteros; devuelve un HMONITOR o nulo.
    let handle = unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL) };
    if handle.is_invalid() {
        return Err(SelectionError::MonitorGone.into());
    }
    Ok(Target::Monitor(handle))
}

/// Detecta una imagen casi toda en negro exacto durante varios segundos: el
/// vídeo protegido (DRM) llega así a cualquier captura. Mira una rejilla de
/// 8 × 8 puntos por segundo, sin descargar la imagen.
pub struct Black {
    pipe: Pipe,
    /// Puntos negros (de 64) para sospechar: en una ventana queda a la vista
    /// la barra del navegador.
    needed: usize,
    staging: Option<ID3D11Texture2D>,
    next: Option<Instant>,
    run: u32,
}

impl Black {
    const SIDE: u32 = 8;
    /// Segundos seguidos.
    const RUN: u32 = 4;

    fn new(pipe: Pipe, window: bool) -> Self {
        Self {
            pipe,
            needed: if window { 45 } else { 60 },
            staging: None,
            next: None,
            run: 0,
        }
    }

    /// `true` cuando ya avisó y no hace falta seguir mirando.
    fn look(&mut self, gpu: &Gpu, frame: &ID3D11Texture2D, size: (u32, u32)) -> Result<bool> {
        let now = Instant::now();
        if self.next.is_some_and(|t| now < t) {
            return Ok(false);
        }
        self.next = Some(now + Duration::from_secs(1));
        // Lo copiado hace un segundo ya está listo: leerlo no detiene la GPU.
        if let Some(staging) = &self.staging {
            let dark = dark_points(gpu, staging)?;
            self.run = if dark >= self.needed { self.run + 1 } else { 0 };
            if self.run >= Self::RUN {
                self.pipe.note(ipc::Note::Black)?;
                return Ok(true);
            }
        } else {
            self.staging = Some(staging(gpu, frame, (Self::SIDE, Self::SIDE))?);
        }
        let staging = self.staging.as_ref().ok_or("sin textura de lectura")?;
        for i in 0..Self::SIDE * Self::SIDE {
            let (col, row) = (i % Self::SIDE, i / Self::SIDE);
            let at = |n: u32, len: u32| ((2 * n + 1) * len / (2 * Self::SIDE)).min(len - 1);
            let (x, y) = (at(col, size.0), at(row, size.1));
            let point = D3D11_BOX {
                left: x,
                top: y,
                front: 0,
                right: x + 1,
                bottom: y + 1,
                back: 1,
            };
            // SAFETY: un píxel dentro de la imagen hacia otro dentro de la
            // rejilla, del mismo dispositivo y formato.
            unsafe {
                gpu.context
                    .CopySubresourceRegion(staging, 0, col, row, 0, frame, 0, Some(&point))
            };
        }
        Ok(false)
    }
}

fn dark_points(gpu: &Gpu, staging: &ID3D11Texture2D) -> Result<usize> {
    let side = Black::SIDE as usize;
    read(gpu, staging, Black::SIDE, |bytes, pitch| {
        Ok((0..side * side)
            .filter(|i| {
                let at = i / side * pitch + i % side * 4;
                bytes[at..at + 3] == [0, 0, 0]
            })
            .count())
    })
}

/// Textura legible por la CPU con el formato de `like`.
pub(crate) fn staging(
    gpu: &Gpu,
    like: &ID3D11Texture2D,
    (w, h): (u32, u32),
) -> Result<ID3D11Texture2D> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: textura viva y salida inicializada.
    unsafe { like.GetDesc(&mut desc) };
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: desc.Format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_STAGING,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        ..Default::default()
    };
    let mut texture = None;
    // SAFETY: textura sin datos iniciales y salida COM vacía.
    unsafe {
        gpu.device
            .CreateTexture2D(&desc, None, Some(&mut texture))?
    };
    texture.ok_or_else(|| "sin textura de lectura".into())
}

/// Las filas de una textura de lectura y su paso en bytes.
pub(crate) fn read<T>(
    gpu: &Gpu,
    texture: &ID3D11Texture2D,
    rows: u32,
    use_bytes: impl FnOnce(&[u8], usize) -> Result<T>,
) -> Result<T> {
    let mut map = D3D11_MAPPED_SUBRESOURCE::default();
    // SAFETY: textura de staging legible, subrecurso cero sin mapeo previo.
    unsafe {
        gpu.context
            .Map(texture, 0, D3D11_MAP_READ, 0, Some(&mut map))?
    };
    // SAFETY: Map garantiza `rows` filas de RowPitch bytes hasta Unmap.
    let bytes = unsafe {
        std::slice::from_raw_parts(map.pData.cast(), map.RowPitch as usize * rows as usize)
    };
    let result = use_bytes(bytes, map.RowPitch as usize);
    // SAFETY: el préstamo de los píxeles ya terminó y Map tuvo éxito.
    unsafe { gpu.context.Unmap(texture, 0) };
    result
}

// Un solo plazo para el procesador, su pool NV12 y la configuración del MFT.
// Se observa el tamaño BGRA, aunque dos entradas den la misma salida a 720p.
#[derive(Default)]
struct Resize {
    active: Option<(u32, u32)>,
    pending: Option<((u32, u32), Instant)>,
}

impl Resize {
    fn select(&mut self, input: (u32, u32), now: Instant) -> (u32, u32) {
        let active = self.active.get_or_insert(input);
        if *active == input {
            self.pending = None;
        } else if let Some((candidate, since)) = self.pending
            && candidate == input
        {
            if now.duration_since(since) >= Duration::from_millis(300) {
                *active = input;
                self.pending = None;
            }
        } else {
            self.pending = Some((input, now));
        }
        *active
    }
}

struct Desktop {
    source: Option<Picked>,
    effects: crate::privacy::Effects,
    gpu: Option<Gpu>,
    black: Option<Black>,
    feed: Feed,
    resize: Resize,
    reduced: bool,
    processor: Option<Processor>,
    retry: Retry,
    cpu_only: bool,
    staging: Option<(ID3D11Texture2D, (u32, u32))>,
    data: Vec<u8>,
}

impl Desktop {
    fn new(gpu: Gpu, feed: Feed, black: Option<Black>) -> Self {
        Self {
            gpu: Some(gpu),
            black,
            ..Self::from_feed(feed)
        }
    }

    fn from_feed(feed: Feed) -> Self {
        Self {
            source: None,
            effects: Default::default(),
            gpu: None,
            black: None,
            feed,
            resize: Resize::default(),
            reduced: false,
            processor: None,
            retry: Retry::default(),
            cpu_only: false,
            staging: None,
            data: Vec::new(),
        }
    }

    fn limit(&self) -> (u32, u32) {
        if self.reduced {
            (self.feed.max.0.min(960), self.feed.max.1.min(540))
        } else {
            self.feed.max
        }
    }

    fn processor(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        active: (u32, u32),
    ) -> Result<&mut Processor> {
        if self.processor.as_ref().is_none_or(|p| p.input != active) {
            eprintln!("WGC: entrada BGRA {}x{}", active.0, active.1);
            self.processor = Some(Processor::new(
                device,
                context,
                active,
                self.feed.fps,
                self.limit(),
            )?);
        }
        self.processor
            .as_mut()
            .ok_or_else(|| "sin procesador de vídeo".into())
    }

    fn convert_cpu(
        &mut self,
        gpu: &Gpu,
        frame: &ID3D11Texture2D,
        (w, h): (u32, u32),
        output: (usize, usize),
    ) -> Result<()> {
        if self.staging.as_ref().is_none_or(|s| s.1 != (w, h)) {
            self.staging = Some((staging(gpu, frame, (w, h))?, (w, h)));
        }
        let (texture, _) = self.staging.as_ref().ok_or("sin textura de lectura")?;
        // SAFETY: texturas distintas del mismo dispositivo, tamaño y formato idénticos.
        unsafe { gpu.context.CopyResource(texture, frame) };
        read(gpu, texture, h, |bytes, pitch| {
            Ok(convert_bgra(
                bytes,
                w,
                h,
                pitch as u32,
                output,
                &mut self.data,
            )?)
        })
    }

    fn process(
        &mut self,
        input: (u32, u32),
        now: Instant,
        mut gpu: impl FnMut(&mut Self, (u32, u32)) -> Result<Option<Arc<Surface>>>,
        cpu: impl FnOnce(&mut Self, (usize, usize)) -> Result<()>,
    ) -> Result<()> {
        if self.feed.control.paused() || input.0 < 2 || input.1 < 2 {
            return Ok(());
        }
        let reduced = self
            .feed
            .control
            .downscale
            .load(std::sync::atomic::Ordering::Relaxed);
        if reduced != self.reduced {
            self.reduced = reduced;
            self.processor = None;
        }
        let active = self.resize.select(input, now);
        while !self.cpu_only {
            match gpu(self, active) {
                Ok(Some(surface)) => {
                    self.staging = None;
                    if self.protected() {
                        let (w, h) = surface.size;
                        surface.download(&mut self.data)?;
                        return self.publish((w, h), input);
                    }
                    return self.feed.latest.publish_native(Native::Desktop(surface));
                }
                Ok(None) => return Ok(()),
                Err(e) => {
                    // Algunos controladores rechazan una entrada distinta del
                    // descriptor. Conservar el procesador hasta estabilizarse.
                    if input != active {
                        break;
                    }
                    self.processor = None;
                    if !self.retry.hardware(&e) {
                        eprintln!("Conversión D3D11 no disponible ({e}), conversión por CPU");
                        self.cpu_only = true;
                        break;
                    }
                    if self.feed.control.paused() {
                        return Ok(());
                    }
                }
            }
        }
        if self.feed.control.paused() {
            return Ok(());
        }
        let output = scale_to(active.0, active.1, self.limit()).ok_or("tamaño WGC inválido")?;
        cpu(self, output)?;
        self.publish(output, input)
    }

    fn protected(&self) -> bool {
        self.source.is_some() && self.feed.control.effects.private()
    }

    fn publish(&mut self, output: (usize, usize), input: (u32, u32)) -> Result<()> {
        if self.protected()
            && let Some(source) = self.source
        {
            self.effects.mask(
                &mut self.data,
                output,
                source,
                &self.feed.control.effects,
                input,
            );
        }
        self.feed.latest.publish(output.0, output.1, &mut self.data)
    }
}

// SAFETY: Desktop vive tras el Mutex de la sesión WGC: un solo hilo a la vez
// usa sus interfaces, creadas sobre el dispositivo D3D11 protegido.
unsafe impl Send for Desktop {}

impl Sink for Desktop {
    fn frame(&mut self, texture: &ID3D11Texture2D, input: (u32, u32)) -> Result<()> {
        let gpu = self.gpu.clone().ok_or("sin dispositivo D3D11")?;
        if !self.feed.control.paused()
            && let Some(black) = &mut self.black
            && black.look(&gpu, texture, input).unwrap_or(true)
        {
            self.black = None;
        }
        self.process(
            input,
            Instant::now(),
            |desktop, active| {
                desktop
                    .processor(&gpu.device, &gpu.context, active)?
                    .convert(texture, input)
            },
            |desktop, output| desktop.convert_cpu(&gpu, texture, input, output),
        )
    }

    fn closed(&mut self) {
        let _ = self.feed.tx.send(Event::Closed);
    }

    fn failed(&mut self, error: crate::Error) {
        let _ = self.feed.tx.send(Event::Failure(error));
    }
}

fn attributes() -> Result<IMFAttributes> {
    let mut attrs = None;
    // SAFETY: MF inicializado y salida COM vacía para los atributos.
    unsafe { MFCreateAttributes(&mut attrs, 1)? };
    attrs.ok_or_else(|| "no se crearon los atributos MF".into())
}

/// La huella de una cámara enumerada (ver `ipc::camera_id`).
fn camera_of(device: &IMFActivate) -> Option<u64> {
    const LINK: windows::core::GUID = MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK;
    // SAFETY: clave de texto definida por MF sobre una activación viva.
    let len = unsafe { device.GetStringLength(&LINK) }.ok()?;
    let mut link = vec![0u16; len as usize + 1];
    // SAFETY: el búfer tiene la longitud pedida más el cero final.
    unsafe { device.GetString(&LINK, &mut link, None) }.ok()?;
    Some(crate::ipc::camera_id(link))
}

fn camera(feed: Feed, chosen: u64) -> Result<()> {
    let _media = mf::Media::start()?;
    let devices = attributes()?;
    // SAFETY: clave y valor son GUID de dispositivo de vídeo definidos por MF.
    unsafe {
        devices.SetGUID(
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
        )?;
    }
    let list = mf::activations(Some(&devices))?;
    let device = if chosen == 0 {
        list.first().ok_or("no hay cámara disponible")?
    } else {
        list.iter()
            .find(|d| camera_of(d) == Some(chosen))
            .ok_or(SelectionError::CameraGone)?
    };
    // SAFETY: activación enumerada por MF en el mismo apartamento.
    let source: IMFMediaSource = unsafe { device.ActivateObject()? };
    let result = read_camera(&source, feed);
    // SAFETY: el lector ya se destruyó y la fuente no volverá a usarse.
    let _ = unsafe { source.Shutdown() };
    result
}

fn read_camera(source: &IMFMediaSource, feed: Feed) -> Result<()> {
    const STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    let attrs = attributes()?;
    // SAFETY: atributo booleano definido por MF para el lector de vídeo.
    unsafe { attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)? };
    // SAFETY: fuente activa y atributos válidos durante la creación síncrona.
    let reader = unsafe { MFCreateSourceReaderFromMediaSource(source, &attrs)? };
    // SAFETY: identificador especial de todos los flujos del lector activo.
    unsafe { reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)? };
    // SAFETY: STREAM identifica el primer flujo de vídeo del lector.
    unsafe { reader.SetStreamSelection(STREAM, true)? };
    let ty = mf::video_type(
        &MFVideoFormat_NV12,
        Config {
            text: false,
            codec: 0,
            width: 1280,
            height: 720,
            fps: 30,
            bitrate: 0,
        },
    )?;
    // SAFETY: tipo NV12 inicializado y puntero reservado nulo.
    unsafe { reader.SetCurrentMediaType(STREAM, None, &ty)? };
    let verify = || -> Result<usize> {
        // SAFETY: el flujo ya se seleccionó y negoció.
        let media = unsafe { reader.GetCurrentMediaType(STREAM)? };
        // SAFETY: la frecuencia MF es una razón empaquetada en un UINT64.
        let rate = unsafe { media.GetUINT64(&MF_MT_FRAME_RATE)? };
        // SAFETY: clave GUID del subtipo de vídeo negociado.
        let subtype = unsafe { media.GetGUID(&MF_MT_SUBTYPE)? };
        // SAFETY: el tamaño MF se almacena como dos UINT32 en un UINT64.
        let size = unsafe { media.GetUINT64(&MF_MT_FRAME_SIZE)? };
        let den = rate & 0xffff_ffff;
        if den == 0
            || (rate >> 32) != 30 * den
            || subtype != MFVideoFormat_NV12
            || size != ((1280u64 << 32) | 720)
        {
            return Err("la cámara no proporciona NV12 720p30".into());
        }
        // SAFETY: clave UINT32 opcional del tipo activo.
        Ok(unsafe { media.GetUINT32(&MF_MT_DEFAULT_STRIDE) }.unwrap_or(1280) as usize)
    };
    let mut pitch = verify()?;
    let mut data = Vec::new();
    loop {
        if feed.control.paused() {
            std::thread::sleep(Duration::from_millis(33));
            continue;
        }
        let (mut flags, mut sample) = (0, None);
        // SAFETY: lector síncrono, ambas salidas viven hasta que retorna ReadSample.
        unsafe { reader.ReadSample(STREAM, 0, None, Some(&mut flags), None, Some(&mut sample))? };
        if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
            return Err("error de lectura de cámara".into());
        }
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            return Ok(());
        }
        if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
            pitch = verify()?;
        }
        let Some(sample) = sample else { continue };
        if feed.control.paused() {
            continue;
        }
        if let Ok(native) = Native::camera(&sample, pitch) {
            feed.latest.publish_native(native)?;
            continue;
        }
        // Algunas cámaras no admiten referencias ágiles. En ese caso se fuerza
        // la reserva por software con una imagen compacta.
        // SAFETY: la muestra leída conserva todos sus búferes durante la llamada.
        let buffer = unsafe { sample.ConvertToContiguousBuffer()? };
        copy_camera_frame(&buffer, pitch, &mut data)?;
        feed.latest.publish(1280, 720, &mut data)?;
    }
}

fn copy_camera_frame(buffer: &IMFMediaBuffer, pitch: usize, data: &mut Vec<u8>) -> Result<()> {
    const ROWS: usize = 720 + 360;
    const SIZE: usize = 1280 * ROWS;
    data.resize(SIZE, 0);
    if let Ok(surface) = buffer.cast::<IMF2DBuffer>() {
        // SAFETY: superficie 2D viva, se consulta la longitud antes de copiar.
        if unsafe { surface.GetContiguousLength()? } as usize != SIZE {
            return Err("superficie NV12 inválida".into());
        }
        // SAFETY: el destino mutable tiene exactamente la longitud comprobada.
        unsafe { surface.ContiguousCopyTo(data)? };
        return Ok(());
    }
    if !(1280..=8192).contains(&pitch) {
        return Err("stride NV12 inválido".into());
    }
    mf::read_buffer(buffer, pitch * ROWS, |bytes| {
        if bytes.len() == SIZE {
            data.copy_from_slice(bytes);
        } else if bytes.len() == pitch * ROWS {
            for (src, dst) in bytes.chunks_exact(pitch).zip(data.chunks_mut(1280)) {
                dst.copy_from_slice(&src[..1280]);
            }
        } else {
            return Err("muestra NV12 truncada".into());
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ipc, pipe, stream};

    #[test]
    fn missing_source_fails_before_capture() {
        let code = |e: crate::Error| crate::exit_code(&e);
        // Sin HWND, y un HWND real que no es del proceso indicado.
        // SAFETY: consulta sin punteros.
        let shell = unsafe { windows::Win32::UI::WindowsAndMessaging::GetDesktopWindow() };
        for hwnd in [0, shell.0 as isize] {
            let error = window_item(hwnd, std::process::id()).err().unwrap();
            assert_eq!(code(error), std::process::ExitCode::from(6));
        }
        let error = monitor_at((i32::MIN, i32::MIN)).err().unwrap();
        assert_eq!(code(error), std::process::ExitCode::from(5));
        let refused = SelectionError::Refused(windows::core::Error::empty());
        assert_eq!(code(refused.into()), std::process::ExitCode::from(4));
    }

    #[test]
    fn captured_window_closed() -> Result<()> {
        let (tx, rx) = std::sync::mpsc::channel();
        let latest = Latest::default();
        let feed = Feed {
            tx,
            latest: latest.clone(),
            fps: 30,
            max: crate::scale::DEFAULT_MAX,
            control: Arc::default(),
        };
        let mut desktop = Desktop::from_feed(feed);
        desktop.closed();
        let mut frames = Vec::new();
        let opts = crate::Options::parse(
            [
                "--pipe",
                "a",
                "--source",
                "window",
                "--parent-pid",
                "1",
                "--window-id",
                "1:1",
            ]
            .into_iter()
            .map(std::ffi::OsString::from),
        )?;
        stream(&opts, &pipe::Control::default(), rx, latest, |wire| {
            frames.push(wire);
            Ok(())
        })?;
        assert_eq!(frames.len(), 1);
        assert_eq!(ipc::Frame::decode(&frames[0])?, ipc::Frame::end(0));
        Ok(())
    }

    #[test]
    fn camera_nv12_media_buffers() -> Result<()> {
        let _media = mf::Media::start()?;
        let mut data = Vec::new();
        let mut expected = vec![128; 1280 * 720 * 3 / 2];
        expected[..1280 * 720].fill(40);
        // SAFETY: MF activo y dimensiones NV12 pares dentro del límite de prueba.
        let buf = unsafe { MFCreate2DMediaBuffer(1280, 720, MFVideoFormat_NV12.data1, false)? };
        let planar = buf.cast::<IMF2DBuffer>()?;
        // SAFETY: expected contiene los dos planos completos.
        unsafe { planar.ContiguousCopyFrom(&expected)? };
        copy_camera_frame(&buf, 1280, &mut data)?;
        assert!(data == expected);
        let mut rows = vec![0; 1344 * 1080];
        for (dst, src) in rows.chunks_mut(1344).zip(expected.chunks(1280)) {
            dst[..1280].copy_from_slice(src);
        }
        let padded = mf::memory_buffer(&rows)?;
        copy_camera_frame(&padded, 1344, &mut data)?;
        assert!(data == expected);
        // SAFETY: se reduce la longitud sin exceder la capacidad de padded.
        unsafe { padded.SetCurrentLength(1344 * 720)? };
        assert!(copy_camera_frame(&padded, 1344, &mut data).is_err());
        Ok(())
    }

    #[test]
    fn last_wgc_update_survives_saturation() -> Result<()> {
        let latest = Latest::default();
        let mut data = Vec::new();
        for y in [88, 100, 180] {
            data.resize(6, 0);
            data.fill(y);
            latest.publish(2, 2, &mut data)?;
        }
        let mut last = Image::default();
        latest.update(&mut last)?;
        assert_eq!(last.data[0], 180);
        latest.update(&mut last)?;
        assert_eq!(last.data[0], 180);
        Ok(())
    }
}
