//! Media Foundation. Cada transform y sus muestras permanecen en el hilo que los crea.
use crate::{
    Result,
    capture::{Image, Native},
    encoder::{Config, Headers, Packet},
    ipc::{MAX_LEN, MAX_PAYLOAD},
    pipe::Control,
};
use std::{
    mem::ManuallyDrop,
    ptr, thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::E_NOTIMPL,
        Graphics::Direct3D11::ID3D11Device,
        Media::MediaFoundation::*,
        System::{Com::*, Variant::VARIANT},
    },
    core::{GUID, Interface, Ref, implement},
};

const PUMP_TIMEOUT: Duration = Duration::from_millis(700);
const MAX_PENDING: usize = 8;

// El plazo de espera del MFT asíncrono no limita los bytes que puede
// entregar de golpe. Aplicar el mismo presupuesto en los dos modos.
fn check_output(packets: &mut Vec<Packet>) -> Result<()> {
    if packets.len() > MAX_PENDING
        || packets.iter().map(|p| p.data.len()).sum::<usize>() > 4 * 1024 * 1024
    {
        packets.clear();
        return Err("exceso de salida del codificador".into());
    }
    Ok(())
}

// Un MFT puede pedir cambios de formato sin entregar nunca una muestra.
// El plazo limita el tiempo sin progreso. Una llamada nativa que no regresa
// requiere supervisión externa.
fn pump_sync(
    packets: &mut Vec<Packet>,
    mut output: impl FnMut(&mut Vec<Packet>) -> Result<bool>,
) -> Result<()> {
    let mut last_progress = Instant::now();
    for _ in 0..32 {
        let before = packets.len();
        let more = output(packets)?;
        check_output(packets)?;
        if !more {
            return Ok(());
        }
        if packets.len() > before {
            last_progress = Instant::now();
        } else if last_progress.elapsed() >= PUMP_TIMEOUT {
            break;
        }
    }
    Err(std::io::Error::from(std::io::ErrorKind::TimedOut).into())
}

pub struct Media(std::marker::PhantomData<*const ()>);

impl Media {
    pub fn start() -> Result<Self> {
        // SAFETY: apartamento MTA del hilo actual, con puntero reservado nulo.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok()?;
        // SAFETY: COM inicializado, versión y parámetros de MF válidos.
        if let Err(e) = unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) } {
            // SAFETY: se equilibra el CoInitializeEx exitoso de este hilo.
            unsafe { CoUninitialize() };
            return Err(e.into());
        }
        Ok(Self(std::marker::PhantomData))
    }
}

impl Drop for Media {
    fn drop(&mut self) {
        // SAFETY: cada guardia corresponde a un MFStartup exitoso.
        let _ = unsafe { MFShutdown() };
        // SAFETY: Media no es Send y equilibra COM en su hilo de origen.
        unsafe { CoUninitialize() };
    }
}

pub fn activations(devices: Option<&IMFAttributes>) -> Result<Vec<IMFActivate>> {
    enumerate(devices, 0)
}

fn subtype(codec: u8) -> GUID {
    match codec {
        1 => MFVideoFormat_HEVC,
        2 => MFVideoFormat_AV1,
        _ => MFVideoFormat_H264,
    }
}

fn enumerate(devices: Option<&IMFAttributes>, codec: u8) -> Result<Vec<IMFActivate>> {
    let mut base = ptr::null_mut();
    let mut count = 0;
    if let Some(devices) = devices {
        // SAFETY: atributos de captura válidos y salidas propias para el vector y su longitud.
        unsafe { MFEnumDeviceSources(devices, &mut base, &mut count)? };
    } else {
        let ty = |subtype| MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: subtype,
        };
        // SAFETY: filtros válidos durante la llamada y salidas del vector COM inicializadas.
        unsafe {
            MFTEnumEx(
                MFT_CATEGORY_VIDEO_ENCODER,
                MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
                Some(&ty(MFVideoFormat_NV12)),
                Some(&ty(subtype(codec))),
                &mut base,
                &mut count,
            )?
        };
    }
    if base.is_null() {
        return Ok(Vec::new());
    }
    // SAFETY: ambas API entregan count punteros IMFActivate propios y contiguos.
    let entries = unsafe { std::slice::from_raw_parts_mut(base, count as usize) };
    let result = entries.iter_mut().filter_map(Option::take).collect();
    // SAFETY: las referencias ya se movieron y MF asignó el vector con CoTaskMemAlloc.
    unsafe { CoTaskMemFree(Some(base.cast())) };
    Ok(result)
}

pub fn video_type(format: &GUID, c: Config) -> Result<IMFMediaType> {
    // SAFETY: MF inicializado en este apartamento.
    let t = unsafe { MFCreateMediaType()? };
    // SAFETY: los GUID de tipo de medio están definidos por MF.
    unsafe { t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)? };
    // SAFETY: format apunta al GUID del subtipo durante la llamada.
    unsafe { t.SetGUID(&MF_MT_SUBTYPE, format)? };
    for (key, value) in [
        (MF_MT_FRAME_SIZE, ((c.width as u64) << 32) | c.height as u64),
        (MF_MT_FRAME_RATE, (u64::from(c.fps) << 32) | 1),
        (MF_MT_PIXEL_ASPECT_RATIO, (1 << 32) | 1),
    ] {
        // SAFETY: los tres atributos empaquetan un par de UINT32 en un UINT64.
        unsafe { t.SetUINT64(&key, value)? };
    }
    // SAFETY: valor de entrelazado definido por MF y atributo de tipo UINT32.
    unsafe { t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)? };
    Ok(t)
}

pub fn read_buffer<T>(
    buffer: &IMFMediaBuffer,
    limit: usize,
    read: impl FnOnce(&[u8]) -> Result<T>,
) -> Result<T> {
    let mut p = ptr::null_mut();
    let (mut len, mut capacity) = (0, 0);
    // SAFETY: se solicitan tres salidas independientes de un búfer MF vivo.
    unsafe { buffer.Lock(&mut p, Some(&mut capacity), Some(&mut len))? };
    let result = if p.is_null() || len == 0 || len > capacity || len as usize > limit {
        Err("longitud de búfer MF inválida".into())
    } else {
        // SAFETY: Lock garantiza len bytes inicializados, acotados por capacidad y
        // límite. El préstamo de solo lectura no puede escapar de read.
        read(unsafe { std::slice::from_raw_parts(p, len as usize) })
    };
    // SAFETY: el préstamo terminó, incluso si read devolvió un error.
    unsafe { buffer.Unlock()? };
    result
}

pub fn memory_buffer(bytes: &[u8]) -> Result<IMFMediaBuffer> {
    let len = u32::try_from(bytes.len())?;
    if len == 0 {
        return Err("búfer NV12 vacío".into());
    }
    // SAFETY: se solicita un búfer de exactamente len bytes con MF activo.
    let buf = unsafe { MFCreateMemoryBuffer(len)? };
    let mut p = ptr::null_mut();
    // SAFETY: búfer nuevo de uso exclusivo, con salida de puntero válida.
    unsafe { buf.Lock(&mut p, None, None)? };
    // SAFETY: el bloque nuevo tiene bytes.len() bytes escribibles y no solapa el origen.
    unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len()) };
    // SAFETY: terminó la copia y no se vuelve a acceder al puntero.
    unsafe { buf.Unlock()? };
    // SAFETY: se inicializaron exactamente len bytes antes de desbloquear.
    unsafe { buf.SetCurrentLength(len)? };
    Ok(buf)
}

fn attach(mft: &IMFTransform, device: &ID3D11Device) -> Result<IMFDXGIDeviceManager> {
    let mut token = 0;
    let mut manager = None;
    // SAFETY: salidas independientes para el gestor y su token de reinicio.
    unsafe { MFCreateDXGIDeviceManager(&mut token, &mut manager)? };
    let manager = manager.ok_or("falta el gestor DXGI")?;
    // SAFETY: dispositivo WGC protegido para múltiples hilos y token del mismo gestor.
    unsafe { manager.ResetDevice(device, token)? };
    // SAFETY: el mensaje recibe un IUnknown vivo, retenido con el MFT.
    unsafe { mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)? };
    Ok(manager)
}

// El MFT asíncrono puede conservar la entrada tras ProcessInput. El callback
// retiene la textura o la muestra de cámara hasta que MF devuelve la referencia.
#[implement(IMFAsyncCallback)]
struct Lease {
    _frame: Native,
}

impl IMFAsyncCallback_Impl for Lease_Impl {
    fn GetParameters(&self, _: *mut u32, _: *mut u32) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into()) // Cola predeterminada de MF.
    }

    fn Invoke(&self, _: Ref<IMFAsyncResult>) -> windows::core::Result<()> {
        Ok(())
    }
}

fn tracked_sample(frame: &Native) -> Result<IMFSample> {
    let buffer = frame.buffer()?;
    // SAFETY: MF está inicializado en el hilo del codificador.
    let tracked = unsafe { MFCreateTrackedSample()? };
    let sample: IMFSample = tracked.cast()?;
    // SAFETY: la muestra recién creada toma su propia referencia al búfer NV12.
    unsafe { sample.AddBuffer(&buffer)? };
    let lease: IMFAsyncCallback = Lease {
        _frame: frame.clone(),
    }
    .into();
    // SAFETY: MF retiene el callback COM de uso único y no se pasa estado externo.
    unsafe { tracked.SetAllocator(&lease, None)? };
    Ok(sample)
}

pub struct Mft {
    config: Config,
    transform: IMFTransform,
    codec: ICodecAPI,
    events: Option<IMFMediaEventGenerator>,
    manager: Option<IMFDXGIDeviceManager>,
    upload: Option<IMFVideoSampleAllocatorEx>,
    output_sample: Option<IMFSample>,
    input: u32,
    output: u32,
    credits: u32,
    pending: u32,
    headers: Headers,
}

impl Mft {
    /// No basta con que Windows enumere el MFT. Comprobar también que
    /// da una imagen de sincronización con el formato de la sesión.
    pub fn probe(c: Config) -> Result<bool> {
        let mut mft = Self::hardware(c, None)?;
        let frame = Image {
            width: c.width,
            height: c.height,
            data: vec![128; c.width * c.height * 3 / 2],
            native: None,
        };
        let mut packets = mft.push(&frame, 0, true, &Control::default())?;
        packets.extend(mft.finish()?);
        Ok(packets.iter().any(|p| {
            p.keyframe
                && match c.codec {
                    1 => p.data.starts_with(&[0, 0, 0, 1]),
                    2 => p
                        .data
                        .first()
                        .is_some_and(|h| h & 0x81 == 0 && matches!((h >> 3) & 15, 1 | 2)),
                    _ => false,
                }
        }))
    }

    pub fn hardware(c: Config, device: Option<&ID3D11Device>) -> Result<Self> {
        for activate in enumerate(None, c.codec)? {
            // SAFETY: activación enumerada para un MFT de codificación en este apartamento.
            let Ok(transform) = (unsafe { activate.ActivateObject::<IMFTransform>() }) else {
                continue;
            };
            match Self::configure(c, transform, true, device) {
                Ok(encoder) => return Ok(encoder),
                Err(e) => {
                    eprintln!("MFT de hardware incompatible ({e})");
                    // SAFETY: el intento falló y ya no se usa el transform activado.
                    let _ = unsafe { activate.ShutdownObject() };
                }
            }
        }
        Err("sin MFT NV12 compatible".into())
    }

    pub fn software(c: Config) -> Result<Self> {
        // SAFETY: COM activo y clase del codificador H.264 del sistema, sin agregación.
        let transform =
            unsafe { CoCreateInstance(&CMSH264EncoderMFT, None, CLSCTX_INPROC_SERVER)? };
        Self::configure(c, transform, false, None)
    }

    fn configure(
        c: Config,
        t: IMFTransform,
        hardware: bool,
        device: Option<&ID3D11Device>,
    ) -> Result<Self> {
        let mut manager = None;
        let events = if hardware {
            // SAFETY: transform activado, todavía sin iniciar el flujo.
            let attrs = unsafe { t.GetAttributes()? };
            // SAFETY: desbloqueo requerido por el contrato de MFT asíncrono.
            unsafe { attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)? };
            if let Some(device) = device {
                // SAFETY: clave de capacidad D3D11 de tipo UINT32.
                if unsafe { attrs.GetUINT32(&MF_SA_D3D11_AWARE) }.unwrap_or(0) == 0 {
                    return Err("el MFT no admite entrada D3D11".into());
                }
                manager = Some(attach(&t, device)?);
            }
            Some(t.cast::<IMFMediaEventGenerator>()?)
        } else {
            None
        };
        // SAFETY: transform vivo, el MFT síncrono puede carecer de atributos.
        if let Ok(attrs) = unsafe { t.GetAttributes() } {
            // SAFETY: MF_LOW_LATENCY es una opción booleana UINT32.
            let _ = unsafe { attrs.SetUINT32(&MF_LOW_LATENCY, 1) };
        }
        let (mut ins, mut outs) = ([0], [0]);
        // SAFETY: los slices de salida indican capacidad para un flujo de cada tipo.
        if let Err(e) = unsafe { t.GetStreamIDs(&mut ins, &mut outs) }
            && e.code() != E_NOTIMPL
        {
            return Err(e.into());
        }
        let (input, output) = (ins[0], outs[0]);
        let codec: ICodecAPI = t.cast()?;
        let set = |key: &GUID, v: u32| {
            // SAFETY: todas las claves que se pasan aquí admiten VT_UI4.
            unsafe { codec.SetValue(key, &VARIANT::from(v)) }
        };
        // SAFETY: la opción de latencia recibe un VARIANT de tipo booleano.
        let _ = unsafe { codec.SetValue(&CODECAPI_AVLowLatencyMode, &true.into()) };
        if c.text {
            let _ = set(
                &CODECAPI_AVScenarioInfo,
                eAVScenarioInfo_DisplayRemoting.0 as u32,
            );
        }
        let mode = &CODECAPI_AVEncCommonRateControlMode;
        if set(
            mode,
            eAVEncCommonRateControlMode_PeakConstrainedVBR.0 as u32,
        )
        .and_then(|()| {
            set(
                &CODECAPI_AVEncCommonMaxBitRate,
                crate::rate::peak(c.bitrate),
            )
        })
        .is_err()
        {
            set(mode, eAVEncCommonRateControlMode_CBR.0 as u32)?;
        }
        let _ = set(&CODECAPI_AVEncMPVDefaultBPictureCount, 0);
        let gop = set(&CODECAPI_AVEncMPVGOPSize, c.fps * 2);
        if c.codec == 0 {
            gop?;
        }
        // El MFT de Microsoft requiere negociar primero la salida.
        let out = video_type(&subtype(c.codec), c)?;
        // SAFETY: tasa UINT32 en bits por segundo validada en Options.
        unsafe { out.SetUINT32(&MF_MT_AVG_BITRATE, c.bitrate)? };
        if c.codec == 0 {
            // SAFETY: el perfil es un UINT32 válido para H.264.
            unsafe { out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)? };
        }
        // SAFETY: tipo de salida completo y flujo identificado arriba.
        unsafe { t.SetOutputType(output, &out, 0)? };
        let raw = video_type(&MFVideoFormat_NV12, c)?;
        // SAFETY: una fila de luminancia compacta tiene width bytes.
        unsafe { raw.SetUINT32(&MF_MT_DEFAULT_STRIDE, c.width as u32)? };
        // SAFETY: tipo de entrada completo y flujo identificado arriba.
        unsafe { t.SetInputType(input, &raw, 0)? };
        set(&CODECAPI_AVEncCommonMeanBitRate, c.bitrate)?;
        // SAFETY: ambos tipos se negociaron y el mensaje no lleva puntero.
        unsafe { t.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)? };
        // SAFETY: el inicio sigue a BEGIN_STREAMING y no lleva parámetros.
        unsafe { t.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)? };
        let mut enc = Self {
            config: c,
            transform: t,
            codec,
            events,
            manager,
            upload: None,
            input,
            output,
            output_sample: None,
            credits: 0,
            pending: 0,
            headers: Headers::default(),
        };
        enc.sequence_header()?;
        Ok(enc)
    }

    fn sequence_header(&mut self) -> Result<()> {
        // SAFETY: flujo de salida ya negociado.
        let ty = unsafe { self.transform.GetOutputCurrentType(self.output)? };
        // SAFETY: la clave identifica un blob opcional del tipo H.264.
        if let Ok(len) = unsafe { ty.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) }
            && len as usize <= MAX_LEN
        {
            let mut bytes = vec![0; len as usize];
            // SAFETY: el slice mide exactamente lo indicado por GetBlobSize.
            unsafe { ty.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut bytes, None)? };
            if self.config.codec == 0 {
                self.headers.remember(&bytes);
            } else if self.config.codec == 1 {
                self.headers.hevc_headers(&bytes);
            }
        }
        self.output_sample = self.allocate_output()?;
        Ok(())
    }

    fn allocate_output(&self) -> Result<Option<IMFSample>> {
        // SAFETY: salida activa del transform configurado.
        let info = unsafe { self.transform.GetOutputStreamInfo(self.output)? };
        let provides =
            (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
        if info.dwFlags & provides != 0 {
            return Ok(None);
        }
        // El espacio de trabajo del MFT puede exceder el límite del transporte.
        // Así puede entregar una AU grande para descartarla sin romper el flujo.
        let size = info.cbSize.max(MAX_LEN as u32);
        if size > 4 * 1024 * 1024 {
            return Err("requisito de memoria del MFT excesivo".into());
        }
        // SAFETY: MF activo y tamaño acotado con la máscara de alineación requerida.
        let buf = unsafe { MFCreateAlignedMemoryBuffer(size, info.cbAlignment.saturating_sub(1))? };
        // SAFETY: MF activo y tipo de salida negociado.
        let s = unsafe { MFCreateSample()? };
        // SAFETY: muestra vacía que conserva su propia referencia al búfer alineado.
        unsafe { s.AddBuffer(&buf)? };
        Ok(Some(s))
    }

    // Si deja de funcionar el procesador de vídeo, el MFT ya negociado con
    // DXGI puede seguir recibiendo texturas del mismo dispositivo. MF solo
    // recicla cada muestra cuando el codificador asíncrono la libera.
    fn upload_nv12(&mut self, data: &[u8]) -> Result<IMFSample> {
        if self.upload.is_none() {
            let manager = self.manager.as_ref().ok_or("sin gestor DXGI")?;
            let mut raw = ptr::null_mut();
            // SAFETY: salida COM vacía para la interfaz solicitada, con MF activo.
            unsafe { MFCreateVideoSampleAllocatorEx(&IMFVideoSampleAllocatorEx::IID, &mut raw)? };
            if raw.is_null() {
                return Err("sin asignador de muestras DXGI".into());
            }
            // SAFETY: la función transfirió una referencia propia de esta interfaz.
            let pool = unsafe { IMFVideoSampleAllocatorEx::from_raw(raw) };
            // SAFETY: el gestor retiene el dispositivo compartido con el MFT.
            unsafe { pool.SetDirectXManager(manager)? };
            // SAFETY: identificador de entrada negociado en configure.
            let ty = unsafe { self.transform.GetInputCurrentType(self.input)? };
            // SAFETY: tipo NV12 del MFT, una muestra inicial y hasta ocho pendientes.
            unsafe { pool.InitializeSampleAllocatorEx(1, 8, None, &ty)? };
            self.upload = Some(pool);
        }
        let pool = self
            .upload
            .as_ref()
            .ok_or("sin asignador de muestras DXGI")?;
        // SAFETY: asignador inicializado y muestra devuelta con uso exclusivo.
        let sample = unsafe { pool.AllocateSample()? };
        // SAFETY: la muestra recién asignada contiene un búfer de vídeo DXGI.
        let buffer = unsafe { sample.GetBufferByIndex(0)? };
        let surface: IMF2DBuffer = buffer.cast()?;
        // SAFETY: el slice contiene los dos planos NV12 compactos del tamaño validado.
        unsafe { surface.ContiguousCopyFrom(data)? };
        // SAFETY: se copiaron exactamente esos bytes en la superficie.
        unsafe { buffer.SetCurrentLength(data.len() as u32)? };
        Ok(sample)
    }

    pub fn set_rate(&mut self, rate: u32) -> bool {
        // SAFETY: el mismo VT_UI4 y rango que al negociar el transform.
        let ok = unsafe {
            self.codec
                .SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(rate))
        }
        .is_ok();
        if ok {
            self.config.bitrate = rate;
        }
        ok
    }

    pub fn uses_dxgi(&self) -> bool {
        self.manager.is_some()
    }

    pub fn native_input<'a>(&self, image: &'a Image) -> Option<&'a Native> {
        image.native.as_ref().filter(|native| {
            self.events.is_some() && (native.device().is_none() || self.uses_dxgi())
        })
    }

    fn sample(&mut self, image: &Image, ts: u64) -> Result<IMFSample> {
        let sample = if let Some(native) = self.native_input(image) {
            tracked_sample(native)?
        } else if self.manager.is_some() {
            self.upload_nv12(&image.data)?
        } else {
            let buf = memory_buffer(&image.data)?;
            // SAFETY: MF activo y muestra nueva sin referencias externas.
            let sample = unsafe { MFCreateSample()? };
            // SAFETY: búfer NV12 válido con longitud establecida.
            unsafe { sample.AddBuffer(&buf)? };
            sample
        };
        // SAFETY: tiempo en unidades de 100 ns para esta muestra aún no enviada.
        unsafe { sample.SetSampleTime((ts * 1000 / 9) as i64)? };
        // SAFETY: duración positiva calculada con fps validado.
        unsafe { sample.SetSampleDuration(10_000_000 / i64::from(self.config.fps))? };
        Ok(sample)
    }

    fn output(&mut self, packets: &mut Vec<Packet>) -> Result<bool> {
        if let Some(s) = &self.output_sample {
            // SAFETY: la muestra propia contiene exactamente el búfer de allocate_output.
            let buf = unsafe { s.GetBufferByIndex(0)? };
            // SAFETY: el lector anterior terminó y cero no supera la capacidad.
            unsafe { buf.SetCurrentLength(0)? };
            // SAFETY: se limpian atributos de la salida anterior, sin quitar sus búferes.
            unsafe { s.DeleteAllItems()? };
        }
        let mut db = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: self.output,
            pSample: ManuallyDrop::new(self.output_sample.clone()),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        }];
        let mut status = 0;
        // SAFETY: un descriptor para el flujo negociado y muestra según sus flags.
        let result = unsafe { self.transform.ProcessOutput(0, &mut db, &mut status) };
        // SAFETY: se recupera una sola vez la referencia del descriptor, aun en error.
        let sample = unsafe { ManuallyDrop::take(&mut db[0].pSample) };
        // SAFETY: pEvents se inicializó a None y MF transfiere la colección si existe.
        drop(unsafe { ManuallyDrop::take(&mut db[0].pEvents) });
        match result {
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(false),
            Err(e) if e.code() == MF_E_BUFFERTOOSMALL => {
                // La AU no cabe ni en el espacio de trabajo. El MFT puede
                // conservarla pendiente, así que se descarta antes de pedir IDR.
                // SAFETY: se vacía el transform activo mediante un mensaje sin parámetros.
                unsafe {
                    self.transform
                        .ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0)?
                };
                self.pending = 0;
                self.credits = 0;
                self.headers.oversized();
                // SAFETY: se reanuda el mismo flujo negociado después de FLUSH.
                unsafe {
                    self.transform
                        .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?
                };
                return Ok(false);
            }
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                // SAFETY: primer tipo del flujo que pidió renegociación.
                let ty = unsafe { self.transform.GetOutputAvailableType(self.output, 0)? };
                // SAFETY: se lee el GUID de subtipo del tipo propuesto.
                if unsafe { ty.GetGUID(&MF_MT_SUBTYPE)? } != subtype(self.config.codec) {
                    return Err(e.into());
                }
                // SAFETY: tipo H.264 propuesto por el propio transform para esa salida.
                unsafe { self.transform.SetOutputType(self.output, &ty, 0)? };
                self.sequence_header()?;
                return Ok(true);
            }
            Err(e) => return Err(e.into()),
            Ok(()) => {}
        }
        self.pending = self.pending.saturating_sub(1);
        let s = sample.ok_or("MFT sin muestra de salida")?;
        // SAFETY: muestra completada por ProcessOutput, aún sin reciclar.
        if unsafe { s.GetTotalLength()? } as usize > MAX_PAYLOAD {
            self.headers.oversized();
            return Ok(true);
        }
        // SAFETY: la muestra de salida sigue viva hasta terminar la lectura.
        let time = u128::try_from(unsafe { s.GetSampleTime()? })?;
        let ts = ((time * 9 + 500) / 1000) as u32;
        // SAFETY: todos los búferes pertenecen a esta muestra completada y acotada.
        let buf = unsafe { s.ConvertToContiguousBuffer()? };
        // SAFETY: atributo booleano de la muestra codificada.
        let clean = self.config.codec == 2
            && unsafe { s.GetUINT32(&MFSampleExtension_CleanPoint) }.unwrap_or(0) != 0;
        if let Some(packet) = read_buffer(&buf, MAX_PAYLOAD, |bytes| match self.config.codec {
            1 => self.headers.hevc(bytes, ts),
            2 => Ok(Some(Packet {
                data: bytes.to_vec(),
                ts,
                keyframe: clean,
            })),
            _ => self.headers.packet(bytes, ts),
        })? {
            packets.push(packet);
        }
        Ok(true)
    }

    // Cada NeedInput autoriza exactamente un ProcessInput. Solo se llama a
    // ProcessOutput tras HaveOutput, aunque se reciban varios eventos seguidos.
    fn pump(&mut self, packets: &mut Vec<Packet>, draining: bool) -> Result<()> {
        let Some(events) = self.events.clone() else {
            return pump_sync(packets, |packets| self.output(packets));
        };
        let start = Instant::now();
        loop {
            if start.elapsed() >= PUMP_TIMEOUT {
                return Err(std::io::Error::from(std::io::ErrorKind::TimedOut).into());
            }
            // SAFETY: cola del MFT asíncrono activo en modo no bloqueante.
            let event = match unsafe { events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => {
                    if !draining && self.credits != 0 {
                        return Ok(());
                    }
                    thread::sleep(Duration::from_millis(1));
                    continue;
                }
                other => other?,
            };
            // SAFETY: evento propio obtenido de la cola del transform.
            unsafe { event.GetStatus()? }.ok()?;
            // SAFETY: el evento se mantiene vivo mientras se lee su tipo.
            let kind = unsafe { event.GetType()? } as i32;
            if kind == METransformNeedInput.0 {
                self.credits += 1;
            } else if kind == METransformHaveOutput.0 {
                self.output(packets)?;
                check_output(packets)?;
            } else if kind == METransformDrainComplete.0 {
                return Ok(());
            }
        }
    }

    pub fn push(
        &mut self,
        image: &Image,
        ts: u64,
        force: bool,
        ctl: &Control,
    ) -> Result<Vec<Packet>> {
        let mut packets = Vec::new();
        if self.events.is_some() {
            self.pump(&mut packets, false)?;
            self.credits -= 1;
        }
        if self.pending as usize >= MAX_PENDING {
            return Err(std::io::Error::from(std::io::ErrorKind::TimedOut).into());
        }
        if ctl.paused() {
            return Ok(Vec::new());
        }
        let sample = self.sample(image, ts)?;
        if self.headers.take_request() || force {
            // SAFETY: la clave de IDR admite un VARIANT UI4 y se aplica antes de la entrada.
            unsafe {
                self.codec
                    .SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &1u32.into())?
            };
        }
        // SAFETY: muestra NV12 de la configuración activa, con crédito si es asíncrono.
        unsafe { self.transform.ProcessInput(self.input, &sample, 0)? };
        self.pending += 1;
        if self.events.is_none() {
            self.pump(&mut packets, false)?;
        }
        Ok(packets)
    }

    pub fn finish(&mut self) -> Result<Vec<Packet>> {
        // SAFETY: se cierra el flujo de entrada identificado, sin nuevas muestras.
        unsafe {
            self.transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, self.input as usize)?
        };
        // SAFETY: fin de entrada ya notificado, comando sin parámetros.
        unsafe {
            self.transform
                .ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)?
        };
        let mut packets = Vec::new();
        self.pump(&mut packets, true)?;
        Ok(packets)
    }
}

impl Drop for Mft {
    fn drop(&mut self) {
        // SAFETY: última operación de streaming antes de liberar el transform.
        let _ = unsafe {
            self.transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0)
        };
        if self.events.is_some() {
            // SAFETY: último uso del MFT asíncrono, todavía se retiene su gestor.
            let _ = unsafe { MFShutdownObject(&self.transform) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_pump_stops_repeated_format_changes() {
        let mut calls = 0;
        let result = pump_sync(&mut Vec::new(), |_| {
            calls += 1;
            Ok(calls < 1000)
        });
        assert!(result.is_err());
        assert!(calls <= 32);
    }

    #[test]
    fn output_burst_releases_packets_above_the_budget() {
        let mut packets = Vec::new();
        for _ in 0..=MAX_PENDING {
            check_output(&mut packets).unwrap();
            packets.push(Packet {
                data: vec![1],
                ts: 0,
                keyframe: false,
            });
        }
        assert!(check_output(&mut packets).is_err());
        assert!(packets.is_empty());
    }

    #[test]
    fn sync_pump_bounds_accumulated_output() {
        for (size, limit) in [(1, 8), (MAX_PAYLOAD, 4)] {
            let mut packets = Vec::new();
            let result = pump_sync(&mut packets, |out| {
                out.push(Packet {
                    data: vec![0; size],
                    ts: 0,
                    keyframe: false,
                });
                Ok(out.len() <= limit)
            });
            assert!(result.is_err());
            assert!(packets.len() <= 8);
            assert!(packets.len() * size <= 4 * 1024 * 1024);
        }
    }

    #[test]
    fn sync_pump_accepts_slow_need_more_input() {
        pump_sync(&mut Vec::new(), |_| {
            thread::sleep(Duration::from_millis(710));
            Ok(false)
        })
        .unwrap();
    }

    #[test]
    fn sync_pump_keeps_slow_sample_and_finishes_draining() {
        let mut packets = Vec::new();
        pump_sync(&mut packets, |out| {
            if !out.is_empty() {
                return Ok(false);
            }
            thread::sleep(Duration::from_millis(710));
            out.push(Packet {
                data: vec![42],
                ts: 7,
                keyframe: true,
            });
            Ok(true)
        })
        .unwrap();
        assert_eq!(packets[0].data, [42]);
    }

    #[test]
    fn sync_pump_times_out_without_progress_and_propagates_native_errors() {
        let mut calls = 0;
        let error = pump_sync(&mut Vec::new(), |_| {
            calls += 1;
            if calls == 1 {
                thread::sleep(Duration::from_millis(710));
            }
            Ok(true)
        })
        .unwrap_err();
        assert_eq!(
            error.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::TimedOut
        );
        assert_eq!(calls, 1);
        let error = pump_sync(&mut Vec::new(), |_| Err("fallo del MFT".into())).unwrap_err();
        assert_eq!(error.to_string(), "fallo del MFT");
    }

    #[test]
    fn dxgi_encoder_accepts_cpu_nv12() -> Result<()> {
        let _media = Media::start()?;
        let config = Config {
            text: false,
            codec: 0,
            width: 640,
            height: 360,
            fps: 30,
            bitrate: 900_000,
        };
        let Ok(crate::wgc::Gpu { device, context }) = crate::wgc::Gpu::new() else {
            return Ok(());
        };
        let lock = context.cast::<windows::Win32::Graphics::Direct3D11::ID3D11Multithread>()?;
        // SAFETY: el contexto aún no se comparte con Media Foundation.
        let _ = unsafe { lock.SetMultithreadProtected(true) };
        let Ok(mut mft) = Mft::hardware(config, Some(&device)) else {
            return Ok(());
        };
        let frame = Image {
            width: 640,
            height: 360,
            data: vec![128; 640 * 360 * 3 / 2],
            native: None,
        };
        let sample = mft.sample(&frame, 0)?;
        // SAFETY: la muestra NV12 recién preparada conserva su único búfer.
        let buffer = unsafe { sample.GetBufferByIndex(0)? };
        buffer.cast::<IMFDXGIBuffer>()?;
        let ctl = Control::default();
        let mut packets = Vec::new();
        for i in 0..12 {
            packets.extend(mft.push(&frame, i * 3000, false, &ctl)?);
        }
        packets.extend(mft.finish()?);
        assert_eq!(packets.len(), 12);
        assert!(packets[0].keyframe);
        Ok(())
    }

    #[test]
    fn synchronous_output_sample_reused() -> Result<()> {
        let _media = Media::start()?;
        let config = Config {
            text: false,
            codec: 0,
            width: 640,
            height: 360,
            fps: 30,
            bitrate: 900_000,
        };
        let mut mft = Mft::software(config)?;
        let sample = mft
            .output_sample
            .clone()
            .ok_or("sin muestra reutilizable")?;
        let frame = Image {
            data: vec![128; 640 * 360 * 3 / 2],
            ..Default::default()
        };
        let ctl = Control::default();
        for ts in [0, 3000, 6000] {
            mft.push(&frame, ts, false, &ctl)?;
            assert_eq!(mft.output_sample.as_ref(), Some(&sample));
        }
        Ok(())
    }

    #[test]
    fn camera_sample_crosses_mta_threads() -> Result<()> {
        let _media = Media::start()?;
        // SAFETY: MF inicializado en este hilo de prueba.
        let sample = unsafe { MFCreateSample()? };
        let buf = memory_buffer(&vec![128; 1280 * 1080])?;
        // SAFETY: el búfer de prueba queda retenido por la muestra nueva.
        unsafe { sample.AddBuffer(&buf)? };
        let native = Native::camera(&sample, 1280)?;
        drop(sample);
        std::thread::spawn(move || -> Result<()> {
            let _media = Media::start()?;
            let sample = tracked_sample(&native)?;
            // SAFETY: la muestra resuelta en este apartamento conserva su búfer.
            assert_eq!(unsafe { sample.GetTotalLength()? }, 1280 * 1080);
            Ok(())
        })
        .join()
        .unwrap()
    }
}
