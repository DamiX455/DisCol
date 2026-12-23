//! Modo de decodificación (`--source decode`): la app manda unidades de
//! acceso H.264 ya descifradas y recibe imágenes RGB escaladas al panel.
//!
//! El decodificador es el MFT H.264 de Microsoft. Con un dispositivo D3D11
//! decodifica por hardware (DXVA) y el procesador de vídeo de la GPU escala y
//! convierte NV12 → BGRA; solo vuelve a la CPU la imagen del tamaño del panel.
//! Si D3D11 o DXVA no están disponibles, decodifica por software y escala en
//! la CPU. Las fuentes 2K o 4K nunca llegan enteras a la app.
use crate::{
    Result,
    dipc::{self, Header},
    mf,
    pipe::Pipe,
};
use std::{mem::ManuallyDrop, os::windows::io::OwnedHandle, ptr};
use windows::{
    Win32::{
        Foundation::{HMODULE, RECT},
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1},
            Direct3D11::*,
            Dxgi::Common::*,
        },
        Media::MediaFoundation::*,
        System::{Com::*, Variant::VARIANT},
    },
    core::Interface,
};

/// Bucle del modo de decodificación. Termina con el pipe o con el padre.
/// Hasta este tamaño (cámaras, Go Live sin Nitro) decodifica la CPU: el
/// controlador de la GPU cuesta ~60 MB de RAM en el auxiliar y el software
/// solo ~20 MB. Por encima (1080p, 2K, 4K a 60 fps) pasa a DXVA.
const SOFTWARE_MAX_PIXELS: u32 = 1280 * 720;

/// Bucle del modo de decodificación. Termina con el pipe o con el padre.
pub fn run(pipe: Pipe, parent: OwnedHandle) -> Result<()> {
    // `DL_VIDEO_SOFTWARE=1`: nunca la GPU (menos RAM, más CPU).
    let mut allow_gpu = std::env::var_os("DL_VIDEO_SOFTWARE").is_none();
    let mut decoder = Decoder::open(false)?;
    send_empty(&pipe, dipc::READY, 0)?;
    let mut au = Vec::new();
    let mut out = Vec::new();
    let mut turned = Vec::new();
    let mut failures = 0u32;
    loop {
        let mut head = [0u8; 4 + dipc::HEADER];
        pipe.read_exact(&parent, &mut head);
        let header = Header::parse(
            head[..4].try_into().expect("cuatro bytes"),
            head[4..].try_into().expect("cinco bytes"),
        )?;
        let turn = header.turn().ok_or("mensaje inesperado de la app")?;
        au.resize(header.len, 0);
        pipe.read_exact(&parent, &mut au);
        // La imagen se escala como viene y se gira al final, ya pequeña.
        let panel = if turn & 1 == 1 {
            (header.h, header.w)
        } else {
            (header.w, header.h)
        };
        decoder.panel = panel;
        let mut emit = |pic: &Picture| {
            render(pic, panel, &mut out)?;
            if turn == 0 {
                return pipe.send(&out);
            }
            turn_picture(&out, turn, &mut turned)?;
            pipe.send(&turned)
        };
        let mut result = decoder.decode(&au, &mut emit);
        // Un flujo grande (su SPS llega con el IDR) pasa a la GPU con esa
        // misma AU: no hace falta pedir otro IDR.
        if result.is_ok() && allow_gpu && decoder.gpu.is_none() && decoder.large() {
            match Decoder::open(true) {
                Ok(mut gpu) => {
                    gpu.panel = panel;
                    if gpu.decode(&au, &mut emit).is_ok() {
                        eprintln!("H.264: flujo grande, decodificación por hardware (DXVA)");
                        decoder = gpu;
                    }
                }
                Err(e) => {
                    eprintln!("decodificación por hardware no disponible ({e})");
                    allow_gpu = false;
                }
            }
            result = Ok(());
        }
        match result {
            Ok(()) => failures = 0,
            Err(e) => {
                failures += 1;
                eprintln!("H.264: error al decodificar ({e})");
                send_empty(&pipe, dipc::KEYFRAME, 0)?;
                // Un MFT que falla varias veces seguidas se abre de nuevo; si
                // era por hardware y sigue fallando, se pasa a software.
                if failures >= 3 {
                    let gpu = decoder.gpu.is_some() && failures < 6;
                    if failures >= 6 {
                        allow_gpu = false;
                    }
                    drop(decoder);
                    decoder = Decoder::open(gpu).or_else(|_| Decoder::open(false))?;
                } else {
                    decoder.flush()?;
                }
            }
        }
    }
}

fn send_empty(pipe: &Pipe, kind: u8, w: u16) -> Result<()> {
    let head = Header {
        kind,
        w,
        h: 0,
        len: 0,
    }
    .encode()?;
    pipe.send(&head)
}

/// Una imagen decodificada, aún en la memoria del decodificador.
enum Picture<'a> {
    /// BGRA ya escalado por la GPU: filas con `pitch`.
    Bgra {
        data: &'a [u8],
        pitch: usize,
        size: (u32, u32),
    },
    /// NV12 en memoria: plano Y de `stride` × `rows` y luego UV.
    Nv12 {
        data: &'a [u8],
        stride: usize,
        rows: usize,
        visible: Area,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Area {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// Escribe el mensaje PICTURE completo en `out` (cabecera + RGB24).
fn render(pic: &Picture, panel: (u16, u16), out: &mut Vec<u8>) -> Result<()> {
    let source = match pic {
        Picture::Bgra { size, .. } => *size,
        Picture::Nv12 { visible, .. } => (visible.w, visible.h),
    };
    // La GPU ya entregó el tamaño final; en software se ajusta aquí.
    let (tw, th) = match pic {
        Picture::Bgra { size, .. } => (size.0 as u16, size.1 as u16),
        Picture::Nv12 { .. } => dipc::fit(source, panel),
    };
    let len = usize::from(tw) * usize::from(th) * 3;
    let head = Header {
        kind: dipc::PICTURE,
        w: tw,
        h: th,
        len,
    }
    .encode()?;
    out.clear();
    out.extend_from_slice(&head);
    out.resize(head.len() + len, 0);
    let rgb = &mut out[head.len()..];
    match pic {
        Picture::Bgra { data, pitch, .. } => bgra_to_rgb(data, *pitch, (tw, th), rgb),
        Picture::Nv12 {
            data,
            stride,
            rows,
            visible,
        } => nv12_to_rgb(data, *stride, *rows, *visible, (tw, th), rgb),
    }
}

/// Gira un mensaje PICTURE entero.
fn turn_picture(picture: &[u8], turn: u8, out: &mut Vec<u8>) -> Result<()> {
    const HEAD: usize = 4 + dipc::HEADER;
    let (head, rgb) = picture
        .split_first_chunk::<HEAD>()
        .ok_or("imagen truncada")?;
    let size = (
        u16::from_le_bytes([head[5], head[6]]),
        u16::from_le_bytes([head[7], head[8]]),
    );
    out.resize(picture.len(), 0);
    let (w, h) = dipc::rotate(rgb, size, turn, &mut out[HEAD..]);
    let head = Header {
        kind: dipc::PICTURE,
        w,
        h,
        len: rgb.len(),
    }
    .encode()?;
    out[..HEAD].copy_from_slice(&head);
    Ok(())
}

fn bgra_to_rgb(src: &[u8], pitch: usize, (w, h): (u16, u16), rgb: &mut [u8]) -> Result<()> {
    let (w, h) = (usize::from(w), usize::from(h));
    if pitch < w * 4 || src.len() < pitch * (h - 1) + w * 4 {
        return Err("imagen BGRA truncada".into());
    }
    for (row, dst) in rgb.chunks_exact_mut(w * 3).enumerate().take(h) {
        let line = &src[row * pitch..row * pitch + w * 4];
        for (d, s) in dst
            .as_chunks_mut::<3>()
            .0
            .iter_mut()
            .zip(line.as_chunks::<4>().0)
        {
            d[0] = s[2];
            d[1] = s[1];
            d[2] = s[0];
        }
    }
    Ok(())
}

fn nv12_len(stride: usize, rows: usize, available: usize) -> Option<usize> {
    let len = stride.checked_mul(rows.checked_add(rows.div_ceil(2))?)?;
    (len > 0 && len <= available && len <= isize::MAX as usize).then_some(len)
}

/// Vecino más próximo NV12 → RGB (BT.601 de rango limitado), recortando la
/// zona visible. Igual que el escalado que tenía la app.
pub(crate) fn nv12_to_rgb(
    src: &[u8],
    stride: usize,
    rows: usize,
    area: Area,
    (tw, th): (u16, u16),
    rgb: &mut [u8],
) -> Result<()> {
    let (tw, th) = (usize::from(tw), usize::from(th));
    let (ax, ay, aw, ah) = (
        area.x as usize,
        area.y as usize,
        area.w as usize,
        area.h as usize,
    );
    if tw == 0
        || th == 0
        || tw > usize::from(dipc::MAX_W)
        || th > usize::from(dipc::MAX_H)
        || rgb.len() < tw * th * 3
        || aw == 0
        || ah == 0
        // Cada pareja UV ocupa dos bytes incluso si solo se ve la primera columna.
        || aw > (stride & !1).saturating_sub(ax)
        || ah > rows.saturating_sub(ay)
        || nv12_len(stride, rows, src.len()).is_none()
    {
        return Err("imagen NV12 truncada".into());
    }
    let (y, uv) = src.split_at(stride * rows);
    let mut columns = [0usize; dipc::MAX_W as usize];
    let xs = &mut columns[..tw];
    for (i, x) in xs.iter_mut().enumerate() {
        *x = ax + i * aw / tw;
    }
    for (row, dst) in rgb.chunks_exact_mut(tw * 3).enumerate().take(th) {
        let sy = ay + row * ah / th;
        let yl = &y[sy * stride..];
        let cl = &uv[sy / 2 * stride..];
        for (px, &x) in dst.as_chunks_mut::<3>().0.iter_mut().zip(xs.iter()) {
            let c = 298 * (i32::from(yl[x]) - 16) + 128;
            let d = i32::from(cl[x & !1]) - 128;
            let e = i32::from(cl[(x & !1) + 1]) - 128;
            let ch = |n: i32| (n >> 8).clamp(0, 255) as u8;
            px[0] = ch(c + 409 * e);
            px[1] = ch(c - 100 * d - 208 * e);
            px[2] = ch(c + 516 * d);
        }
    }
    Ok(())
}

/// Dispositivo D3D11 propio y el procesador que escala al panel.
struct Gpu {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    video: ID3D11VideoDevice,
    vcontext: ID3D11VideoContext,
    _manager: IMFDXGIDeviceManager,
    scaler: Option<Scaler>,
}

/// Procesador de vídeo para un tamaño de entrada y de salida concretos, con
/// su textura BGRA de destino y la copia de lectura.
struct Scaler {
    input: (u32, u32),
    source: Area,
    output: (u32, u32),
    processor: ID3D11VideoProcessor,
    formats: ID3D11VideoProcessorEnumerator,
    target: ID3D11Texture2D,
    view: ID3D11VideoProcessorOutputView,
    staging: ID3D11Texture2D,
}

impl Gpu {
    fn new() -> Result<(Self, IMFDXGIDeviceManager)> {
        let (mut device, mut context) = (None, None);
        // SAFETY: adaptador predeterminado, salidas COM vacías y niveles válidos.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?
        };
        let device = device.ok_or("sin dispositivo D3D11")?;
        let context = context.ok_or("sin contexto D3D11")?;
        let multithread: ID3D11Multithread = device.cast()?;
        // SAFETY: el MFT usa el dispositivo desde sus hilos; se protege el contexto.
        let _ = unsafe { multithread.SetMultithreadProtected(true) };
        let mut token = 0;
        let mut manager = None;
        // SAFETY: salidas independientes para el gestor y su token.
        unsafe { MFCreateDXGIDeviceManager(&mut token, &mut manager)? };
        let manager = manager.ok_or("falta el gestor DXGI")?;
        // SAFETY: dispositivo protegido y token del mismo gestor.
        unsafe { manager.ResetDevice(&device, token)? };
        let gpu = Self {
            video: device.cast()?,
            vcontext: context.cast()?,
            device,
            context,
            _manager: manager.clone(),
            scaler: None,
        };
        Ok((gpu, manager))
    }

    fn scaler(&mut self, input: (u32, u32), source: Area, output: (u32, u32)) -> Result<&Scaler> {
        let fits = self
            .scaler
            .as_ref()
            .is_some_and(|s| s.input == input && s.output == output && s.source == source);
        if !fits {
            self.scaler = None;
            self.scaler = Some(self.new_scaler(input, source, output)?);
        }
        Ok(self.scaler.as_ref().expect("recién creado"))
    }

    fn new_scaler(&self, input: (u32, u32), source: Area, output: (u32, u32)) -> Result<Scaler> {
        let rate = DXGI_RATIONAL {
            Numerator: 60,
            Denominator: 1,
        };
        let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: input.0,
            InputHeight: input.1,
            OutputFrameRate: rate,
            OutputWidth: output.0,
            OutputHeight: output.1,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        };
        // SAFETY: descriptor con las dimensiones reales de entrada y salida.
        let formats = unsafe { self.video.CreateVideoProcessorEnumerator(&desc)? };
        // SAFETY: enumerador del mismo dispositivo, primer modo.
        let processor = unsafe { self.video.CreateVideoProcessor(&formats, 0)? };
        let src = RECT {
            left: source.x as i32,
            top: source.y as i32,
            right: (source.x + source.w) as i32,
            bottom: (source.y + source.h) as i32,
        };
        let dst = RECT {
            right: output.0 as i32,
            bottom: output.1 as i32,
            ..Default::default()
        };
        // BT.709 a partir de 720 líneas, BT.601 por debajo (lo habitual en H.264).
        let matrix = D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
            _bitfield: if source.h >= 720 { 1 << 2 } else { 0 },
        };
        // SAFETY: flujo cero del procesador recién creado; los rectángulos y el
        // espacio de color solo se leen durante cada llamada.
        unsafe {
            self.vcontext.VideoProcessorSetStreamFrameFormat(
                &processor,
                0,
                D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            );
            self.vcontext
                .VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&src));
            self.vcontext
                .VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&dst));
            self.vcontext
                .VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            self.vcontext
                .VideoProcessorSetStreamColorSpace(&processor, 0, &matrix);
        }
        let texture = |usage, bind: u32, cpu: u32| -> Result<ID3D11Texture2D> {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: output.0,
                Height: output.1,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: usage,
                BindFlags: bind,
                CPUAccessFlags: cpu,
                ..Default::default()
            };
            let mut tex = None;
            // SAFETY: textura sin datos iniciales y salida COM válida.
            unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut tex))? };
            Ok(tex.ok_or("sin textura BGRA")?)
        };
        let target = texture(D3D11_USAGE_DEFAULT, D3D11_BIND_RENDER_TARGET.0 as u32, 0)?;
        let staging = texture(D3D11_USAGE_STAGING, 0, D3D11_CPU_ACCESS_READ.0 as u32)?;
        let vdesc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        let mut view = None;
        // SAFETY: vista del mip cero de una textura del mismo dispositivo.
        unsafe {
            self.video
                .CreateVideoProcessorOutputView(&target, &formats, &vdesc, Some(&mut view))?
        };
        Ok(Scaler {
            input,
            source,
            output,
            processor,
            formats,
            target,
            view: view.ok_or("sin vista BGRA")?,
            staging,
        })
    }

    /// Escala un subrecurso NV12 del decodificador y lo lee en la CPU.
    fn convert(
        &mut self,
        texture: &ID3D11Texture2D,
        index: u32,
        input: (u32, u32),
        source: Area,
        output: (u32, u32),
        read: &mut dyn FnMut(&Picture) -> Result<()>,
    ) -> Result<()> {
        let (vcontext, video, context) = (
            self.vcontext.clone(),
            self.video.clone(),
            self.context.clone(),
        );
        let scaler = self.scaler(input, source, output)?;
        let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPIV {
                    MipSlice: 0,
                    ArraySlice: index,
                },
            },
        };
        let mut view = None;
        // SAFETY: la textura del decodificador vive hasta terminar el blit.
        unsafe {
            video.CreateVideoProcessorInputView(texture, &scaler.formats, &desc, Some(&mut view))?
        };
        let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: ManuallyDrop::new(Some(view.ok_or("sin vista NV12")?)),
            ..Default::default()
        };
        // SAFETY: ambas vistas viven durante el blit; un solo flujo sin pasados.
        let blit = unsafe {
            vcontext.VideoProcessorBlt(
                &scaler.processor,
                &scaler.view,
                0,
                std::slice::from_ref(&stream),
            )
        };
        // SAFETY: se libera una sola vez la referencia de entrada del descriptor.
        unsafe { ManuallyDrop::drop(&mut stream.pInputSurface) };
        blit?;
        // SAFETY: mismas dimensiones y formato; ambas texturas son del dispositivo.
        unsafe { context.CopyResource(&scaler.staging, &scaler.target) };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: textura de lectura de un solo subrecurso; se desmapea abajo.
        unsafe { context.Map(&scaler.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))? };
        let pitch = mapped.RowPitch as usize;
        let len = pitch * output.1 as usize;
        let result = if mapped.pData.is_null() {
            Err("textura sin mapear".into())
        } else {
            // SAFETY: Map garantiza RowPitch × alto bytes legibles hasta Unmap.
            let data = unsafe { std::slice::from_raw_parts(mapped.pData.cast::<u8>(), len) };
            read(&Picture::Bgra {
                data,
                pitch,
                size: output,
            })
        };
        // SAFETY: el préstamo terminó.
        unsafe { context.Unmap(&scaler.staging, 0) };
        result
    }
}

/// Formato de salida negociado (NV12).
#[derive(Clone, Copy)]
struct Format {
    coded: (u32, u32),
    visible: Area,
    stride: u32,
}

struct Decoder {
    transform: IMFTransform,
    gpu: Option<Gpu>,
    provides: bool,
    sample: Option<IMFSample>,
    format: Option<Format>,
    time: i64,
    /// Panel de la AU en curso, en píxeles físicos (la GPU escala a él).
    panel: (u16, u16),
    /// Ya salió alguna imagen: el formato es el del flujo, no el inicial.
    shown: bool,
}

impl Decoder {
    fn open(hardware: bool) -> Result<Self> {
        // SAFETY: COM activo en este hilo y clase del decodificador del sistema.
        let transform: IMFTransform =
            unsafe { CoCreateInstance(&CMSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)? };
        // SAFETY: transform recién creado, todavía sin flujo.
        let attrs = unsafe { transform.GetAttributes()? };
        // SAFETY: opción booleana UINT32: sin retraso de reordenación.
        let _ = unsafe { attrs.SetUINT32(&MF_LOW_LATENCY, 1) };
        let mut gpu = None;
        if hardware {
            // SAFETY: clave de capacidad D3D11 de tipo UINT32.
            if unsafe { attrs.GetUINT32(&MF_SA_D3D11_AWARE) }.unwrap_or(0) == 0 {
                return Err("el decodificador no admite D3D11".into());
            }
            let (g, manager) = Gpu::new()?;
            // SAFETY: el gestor es un IUnknown vivo que el MFT retiene.
            unsafe {
                transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?
            };
            gpu = Some(g);
        } else if let Ok(codec) = transform.cast::<ICodecAPI>() {
            // Menos hilos, menos imágenes en vuelo: menos RAM en software.
            // SAFETY: la clave admite VT_UI4.
            let _ =
                unsafe { codec.SetValue(&CODECAPI_AVDecNumWorkerThreads, &VARIANT::from(2u32)) };
        }
        // SAFETY: MF activo.
        let input = unsafe { MFCreateMediaType()? };
        // SAFETY: GUID de tipo y subtipo definidos por MF.
        unsafe {
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            transform.SetInputType(0, &input, 0)?;
        }
        let mut decoder = Self {
            transform,
            gpu,
            provides: false,
            sample: None,
            format: None,
            time: 0,
            panel: (1280, 720),
            shown: false,
        };
        decoder.negotiate()?;
        // SAFETY: tipos negociados; mensajes sin parámetros.
        unsafe {
            decoder
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            decoder
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        }
        Ok(decoder)
    }

    /// Elige NV12 en la salida y prepara la muestra si el MFT no la aporta.
    fn negotiate(&mut self) -> Result<()> {
        let mut chosen = None;
        for i in 0.. {
            // SAFETY: índice del tipo propuesto para la salida cero.
            let Ok(ty) = (unsafe { self.transform.GetOutputAvailableType(0, i) }) else {
                break;
            };
            // SAFETY: lectura del GUID de subtipo de un tipo vivo.
            if unsafe { ty.GetGUID(&MF_MT_SUBTYPE) }.ok() == Some(MFVideoFormat_NV12) {
                chosen = Some(ty);
                break;
            }
        }
        let ty = chosen.ok_or("el decodificador no ofrece NV12")?;
        // SAFETY: tipo propuesto por el propio transform.
        unsafe { self.transform.SetOutputType(0, &ty, 0)? };
        self.format = format_of(&ty).ok();
        // SAFETY: salida negociada.
        let info = unsafe { self.transform.GetOutputStreamInfo(0)? };
        let provides =
            (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
        self.provides = info.dwFlags & provides != 0;
        self.sample = None;
        if !self.provides && info.cbSize > 0 {
            // 4096 × 2304 en NV12 como máximo.
            if info.cbSize > 4096 * 2304 * 3 / 2 {
                return Err("imagen demasiado grande".into());
            }
            // SAFETY: tamaño acotado por la comprobación anterior.
            let buf = unsafe { MFCreateMemoryBuffer(info.cbSize)? };
            // SAFETY: MF activo.
            let s = unsafe { MFCreateSample()? };
            // SAFETY: la muestra retiene su propio búfer.
            unsafe { s.AddBuffer(&buf)? };
            self.sample = Some(s);
        }
        Ok(())
    }

    /// El flujo supera [`SOFTWARE_MAX_PIXELS`] (se sabe tras su primer SPS).
    fn large(&self) -> bool {
        self.shown
            && self
                .format
                .is_some_and(|f| f.visible.w * f.visible.h > SOFTWARE_MAX_PIXELS)
    }

    fn flush(&mut self) -> Result<()> {
        // SAFETY: mensajes sin parámetros sobre el flujo activo.
        unsafe {
            self.transform
                .ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0)?;
            self.transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        }
        Ok(())
    }

    fn decode(&mut self, au: &[u8], mut emit: impl FnMut(&Picture) -> Result<()>) -> Result<()> {
        let buffer = mf::memory_buffer(au)?;
        // SAFETY: MF activo.
        let sample = unsafe { MFCreateSample()? };
        // SAFETY: búfer válido con longitud establecida; tiempo creciente.
        unsafe {
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(self.time)?;
            sample.SetSampleDuration(166_667)?;
        }
        self.time += 166_667;
        // SAFETY: muestra H.264 completa para la entrada cero.
        match unsafe { self.transform.ProcessInput(0, &sample, 0) } {
            Ok(()) => {}
            Err(e) if e.code() == MF_E_NOTACCEPTING => {
                // Vaciar la salida y reintentar una vez.
                self.drain(&mut emit)?;
                // SAFETY: igual que arriba.
                unsafe { self.transform.ProcessInput(0, &sample, 0)? };
            }
            Err(e) => return Err(e.into()),
        }
        self.drain(&mut emit)
    }

    fn drain(&mut self, emit: &mut impl FnMut(&Picture) -> Result<()>) -> Result<()> {
        // Con baja latencia sale como mucho una imagen por AU; el límite
        // evita un bucle infinito con un MFT que renegocia sin parar.
        for _ in 0..8 {
            if let Some(s) = &self.sample {
                // El MFT solo escribe en un búfer vacío: se reutiliza el mismo.
                // SAFETY: la muestra propia tiene un búfer y nadie lo está leyendo.
                unsafe { s.GetBufferByIndex(0)?.SetCurrentLength(0)? };
            }
            let mut db = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(self.sample.clone()),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }];
            let mut status = 0;
            // SAFETY: un descriptor para la salida cero con muestra según sus flags.
            let result = unsafe { self.transform.ProcessOutput(0, &mut db, &mut status) };
            // SAFETY: se recupera una sola vez cada referencia del descriptor.
            let sample = unsafe { ManuallyDrop::take(&mut db[0].pSample) };
            // SAFETY: igual que arriba.
            drop(unsafe { ManuallyDrop::take(&mut db[0].pEvents) });
            match result {
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    self.negotiate()?;
                    continue;
                }
                Err(e) => return Err(e.into()),
                Ok(()) => {}
            }
            let sample = sample.ok_or("MFT sin muestra de salida")?;
            self.shown = true;
            self.picture(&sample, emit)?;
        }
        Ok(())
    }

    fn picture(
        &mut self,
        sample: &IMFSample,
        emit: &mut impl FnMut(&Picture) -> Result<()>,
    ) -> Result<()> {
        let format = match self.format {
            Some(f) => f,
            None => {
                // SAFETY: salida negociada.
                let ty = unsafe { self.transform.GetOutputCurrentType(0)? };
                let f = format_of(&ty)?;
                self.format = Some(f);
                f
            }
        };
        // SAFETY: la muestra completada tiene al menos un búfer.
        let buffer = unsafe { sample.GetBufferByIndex(0)? };
        if let Some(gpu) = &mut self.gpu {
            let dxgi: IMFDXGIBuffer = buffer.cast()?;
            let mut raw = ptr::null_mut();
            // SAFETY: se pide la textura del búfer DXGI; se adopta la referencia.
            unsafe { dxgi.GetResource(&ID3D11Texture2D::IID, &mut raw)? };
            if raw.is_null() {
                return Err("búfer DXGI sin textura".into());
            }
            // SAFETY: GetResource transfirió una referencia propia de esta interfaz.
            let texture = unsafe { ID3D11Texture2D::from_raw(raw) };
            // SAFETY: búfer DXGI vivo.
            let index = unsafe { dxgi.GetSubresourceIndex()? };
            let (w, h) = dipc::fit((format.visible.w, format.visible.h), self.panel);
            return gpu.convert(
                &texture,
                index,
                format.coded,
                format.visible,
                (u32::from(w), u32::from(h)),
                emit,
            );
        }
        // Lock2DSize da tanto el paso real como los límites del búfer bloqueado.
        if let Ok(planar) = buffer.cast::<IMF2DBuffer2>() {
            let mut scan = ptr::null_mut();
            let mut start = ptr::null_mut();
            let mut len = 0;
            let mut pitch = 0;
            // SAFETY: salidas válidas; se desbloquea abajo.
            unsafe {
                planar.Lock2DSize(
                    MF2DBuffer_LockFlags_Read,
                    &mut scan,
                    &mut pitch,
                    &mut start,
                    &mut len,
                )?
            };
            let rows = format.coded.1 as usize;
            let stride = pitch.unsigned_abs() as usize;
            let offset = (scan as usize).wrapping_sub(start as usize);
            let available = (len as usize).saturating_sub(offset);
            let result = if start.is_null() || pitch <= 0 {
                Err("NV12 sin memoria lineal".into())
            } else if let Some(len) = nv12_len(stride, rows, available) {
                // SAFETY: scan está dentro del bloque vivo de Lock2DSize.
                // Ambos planos caben desde scan hasta el fin del bloque.
                let data = unsafe { std::slice::from_raw_parts(scan, len) };
                emit(&Picture::Nv12 {
                    data,
                    stride,
                    rows,
                    visible: format.visible,
                })
            } else {
                Err("imagen NV12 truncada".into())
            };
            // SAFETY: el préstamo terminó.
            unsafe { planar.Unlock2D()? };
            return result;
        }
        let rows = format.coded.1 as usize;
        let stride = format.stride as usize;
        mf::read_buffer(&buffer, 64 * 1024 * 1024, |data| {
            emit(&Picture::Nv12 {
                data,
                stride,
                rows,
                visible: format.visible,
            })
        })
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: última operación de streaming antes de soltar el transform.
        let _ = unsafe {
            self.transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0)
        };
    }
}

fn format_of(ty: &IMFMediaType) -> Result<Format> {
    // SAFETY: atributo UINT64 que empaqueta ancho y alto.
    let size = unsafe { ty.GetUINT64(&MF_MT_FRAME_SIZE)? };
    let coded = ((size >> 32) as u32, size as u32);
    if coded.0 == 0 || coded.1 == 0 || coded.0 > 4096 || coded.1 > 2304 {
        return Err("tamaño de imagen fuera de rango".into());
    }
    let mut area = MFVideoArea::default();
    let mut visible = Area {
        x: 0,
        y: 0,
        w: coded.0,
        h: coded.1,
    };
    for key in [&MF_MT_MINIMUM_DISPLAY_APERTURE, &MF_MT_GEOMETRIC_APERTURE] {
        // SAFETY: el blob tiene exactamente el tamaño de MFVideoArea.
        let got = unsafe {
            ty.GetBlob(
                key,
                std::slice::from_raw_parts_mut(
                    (&raw mut area).cast::<u8>(),
                    size_of::<MFVideoArea>(),
                ),
                None,
            )
        };
        if got.is_ok() {
            let (x, y) = (
                area.OffsetX.value.max(0) as u32,
                area.OffsetY.value.max(0) as u32,
            );
            let (w, h) = (area.Area.cx.max(0) as u32, area.Area.cy.max(0) as u32);
            if w > 0 && h > 0 && x + w <= coded.0 && y + h <= coded.1 {
                visible = Area { x, y, w, h };
                break;
            }
        }
    }
    // SAFETY: atributo UINT32 opcional; sin él, el paso es el ancho.
    let stride = unsafe { ty.GetUINT32(&MF_MT_DEFAULT_STRIDE) }
        .map(|s| (s as i32).unsigned_abs())
        .unwrap_or(coded.0)
        .max(coded.0);
    Ok(Format {
        coded,
        visible,
        stride,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nv12_bounds_both_planes_before_borrowing_locked_memory() {
        assert_eq!(nv12_len(8, 3, 41), Some(40));
        assert_eq!(nv12_len(8, 3, 39), None);
        assert_eq!(nv12_len(usize::MAX, 3, usize::MAX), None);
        assert_eq!(nv12_len(8, usize::MAX, usize::MAX), None);
    }

    #[test]
    fn nv12_rejects_missing_chroma_and_invalid_sizes() {
        let area = Area {
            x: 0,
            y: 0,
            w: 3,
            h: 2,
        };
        let mut out = [0; 18];
        assert!(nv12_to_rgb(&[0; 9], 3, 2, area, (3, 2), &mut out).is_err());
        assert!(nv12_to_rgb(&[0; 12], 4, 2, area, (3, 2), &mut out).is_ok());
        assert!(nv12_to_rgb(&[0; 12], 4, 2, area, (0, 2), &mut out).is_err());
        assert!(nv12_to_rgb(&[0; 12], 4, 2, area, (3, 2), &mut out[..17]).is_err());
        assert!(nv12_to_rgb(&[0; 12], 4, usize::MAX, area, (3, 2), &mut out).is_err());
    }

    #[test]
    fn nv12_crops_and_scales() {
        // 4 × 2 visible dentro de 4 × 4 codificado: Y = 235 (blanco) arriba.
        let stride = 4;
        let rows = 4;
        let mut src = vec![16u8; stride * rows];
        src[..8].fill(235);
        src.extend(std::iter::repeat_n(128u8, stride * 2));
        let area = Area {
            x: 0,
            y: 0,
            w: 4,
            h: 2,
        };
        let mut rgb = vec![0; 2 * 3];
        nv12_to_rgb(&src, stride, rows, area, (2, 1), &mut rgb).unwrap();
        assert!(rgb.iter().all(|&c| c >= 250), "{rgb:?}");
        // Recorte: la mitad inferior es negra.
        let low = Area { y: 2, ..area };
        nv12_to_rgb(&src, stride, rows, low, (2, 1), &mut rgb).unwrap();
        assert!(rgb.iter().all(|&c| c <= 5), "{rgb:?}");
        // Un búfer truncado no se lee fuera de rango.
        assert!(nv12_to_rgb(&src[..10], stride, rows, area, (2, 1), &mut rgb).is_err());
    }

    /// Parte un flujo Annex B en unidades de acceso: una nueva empieza con
    /// SPS/PPS/AUD tras un slice o con un slice cuyo first_mb es 0.
    pub(crate) fn access_units(stream: &[u8]) -> Vec<Vec<u8>> {
        let mut starts = Vec::new();
        let mut i = 0;
        while i + 3 < stream.len() {
            if stream[i..i + 3] == [0, 0, 1] {
                starts.push(i + 3);
                i += 3;
            } else {
                i += 1;
            }
        }
        let mut aus: Vec<Vec<u8>> = Vec::new();
        let mut cur = Vec::new();
        let mut seen_slice = false;
        for (n, &st) in starts.iter().enumerate() {
            let end = starts.get(n + 1).map_or(stream.len(), |&e| {
                let mut e = e - 3;
                while e > st && stream[e - 1] == 0 {
                    e -= 1;
                }
                e
            });
            let nal = &stream[st..end];
            let ty = nal[0] & 0x1f;
            let vcl = ty == 1 || ty == 5;
            let first = vcl && nal.get(1).is_some_and(|b| b & 0x80 != 0);
            if seen_slice && (first || matches!(ty, 6..=9)) {
                aus.push(std::mem::take(&mut cur));
                seen_slice = false;
            }
            cur.extend_from_slice(&[0, 0, 0, 1]);
            cur.extend_from_slice(nal);
            seen_slice |= vcl;
        }
        if !cur.is_empty() {
            aus.push(cur);
        }
        aus
    }

    fn decode_fixture(name: &str, hardware: bool) -> Result<(usize, (u16, u16))> {
        let path = format!(
            "{}/../../spikes/video/fixtures/{name}",
            env!("CARGO_MANIFEST_DIR")
        );
        let stream = std::fs::read(path)?;
        let _media = mf::Media::start()?;
        let mut decoder = Decoder::open(hardware)?;
        assert_eq!(decoder.gpu.is_some(), hardware);
        // Antes de la primera imagen el formato es el inicial del MFT.
        assert!(!decoder.large());
        decoder.panel = (640, 640);
        let mut count = 0;
        let mut size = (0, 0);
        let mut out = Vec::new();
        for au in access_units(&stream) {
            decoder.decode(&au, |pic| {
                render(pic, (640, 640), &mut out)?;
                let h = Header::parse(out[..4].try_into().unwrap(), out[4..9].try_into().unwrap())?;
                assert_eq!(out.len(), 9 + h.len);
                // El centro no es negro: hay imagen.
                let mid = 9 + (usize::from(h.h) / 2 * usize::from(h.w) + usize::from(h.w) / 2) * 3;
                assert!(out[mid..mid + 3].iter().any(|&c| c > 8));
                size = (h.w, h.h);
                count += 1;
                Ok(())
            })?;
        }
        // 720p no es «grande»: se queda en software (menos RAM).
        assert!(!decoder.large());
        Ok((count, size))
    }

    #[test]
    fn software_decodes_fixtures_scaled_to_panel() -> Result<()> {
        for name in [
            "chigh-720p30-1s.h264",
            "cb-720p30-1s.h264",
            "high-bframes-720p30-1s.h264",
        ] {
            let (count, size) = decode_fixture(name, false)?;
            assert!(count >= 25, "{name}: {count} imágenes");
            assert_eq!(size, (640, 360), "{name}");
        }
        Ok(())
    }

    #[test]
    fn hardware_decodes_fixture_when_available() -> Result<()> {
        match decode_fixture("chigh-720p30-1s.h264", true) {
            Ok((count, size)) => {
                assert!(count >= 25, "{count} imágenes");
                assert_eq!(size, (640, 360));
            }
            // Equipos sin DXVA (máquinas virtuales): la app usa software.
            Err(e) => eprintln!("sin decodificación por hardware: {e}"),
        }
        Ok(())
    }

    /// Ida y vuelta a 2K60: el codificador de la pantalla compartida (MFT de
    /// hardware si lo hay) y este decodificador, que devuelve el panel.
    #[test]
    fn two_k_sixty_roundtrip() -> Result<()> {
        use crate::{
            capture::Image,
            encoder::{Config, Encoder},
            pipe::Control,
        };
        let _media = mf::Media::start()?;
        let (w, h) = (2560usize, 1440usize);
        let config = Config {
            text: false,
            codec: 0,
            width: w,
            height: h,
            fps: 60,
            bitrate: 10_000_000,
        };
        let mut encoder = Encoder::new(config, None)?;
        eprintln!("2K60: hardware = {}", encoder.uses_hardware());
        let mut image = Image {
            width: w,
            height: h,
            data: vec![128; w * h * 3 / 2],
            native: None,
        };
        let ctl = Control::default();
        let mut aus = Vec::new();
        for i in 0..24usize {
            for (x, y) in image.data[..w * h].iter_mut().enumerate() {
                *y = 16 + ((x % w / 8 + x / w / 8 + i * 4) % 200) as u8;
            }
            aus.extend(encoder.push(&mut image, i as u64 * 1500, false, &ctl)?);
        }
        aus.extend(encoder.finish()?);
        assert!(aus.len() >= 20, "{} AU", aus.len());
        assert!(aus[0].keyframe);
        assert!(aus.iter().all(|p| p.data.len() <= dipc::MAX_AU));
        for hardware in [true, false] {
            let mut decoder = match Decoder::open(hardware) {
                Ok(d) => d,
                Err(e) if hardware => {
                    eprintln!("sin DXVA: {e}");
                    continue;
                }
                Err(e) => return Err(e),
            };
            decoder.panel = (1280, 720);
            let mut sizes = Vec::new();
            let mut out = Vec::new();
            for au in &aus {
                decoder.decode(&au.data, |pic| {
                    render(pic, (1280, 720), &mut out)?;
                    let h =
                        Header::parse(out[..4].try_into().unwrap(), out[4..9].try_into().unwrap())?;
                    sizes.push((h.w, h.h));
                    Ok(())
                })?;
            }
            assert!(
                sizes.len() >= 20,
                "hardware={hardware}: {} imágenes",
                sizes.len()
            );
            // La app recibe 1280 × 720, nunca los 2560 × 1440 de la fuente.
            assert!(sizes.iter().all(|&s| s == (1280, 720)), "{sizes:?}");
            // 2K es «grande»: el bucle pasaría del software a la GPU.
            assert!(decoder.large());
        }
        Ok(())
    }

    #[test]
    fn phone_picture_is_turned_upright() {
        // 2 × 1 (rojo, azul) tumbada: girada a la derecha, rojo arriba.
        let bgra = [0, 0, 255, 0, 255, 0, 0, 0];
        let pic = Picture::Bgra {
            data: &bgra,
            pitch: 8,
            size: (2, 1),
        };
        let (mut out, mut turned) = (Vec::new(), Vec::new());
        render(&pic, (2, 1), &mut out).unwrap();
        turn_picture(&out, 1, &mut turned).unwrap();
        let h = Header::parse(
            turned[..4].try_into().unwrap(),
            turned[4..9].try_into().unwrap(),
        )
        .unwrap();
        assert_eq!((h.w, h.h), (1, 2));
        assert_eq!(turned[9..], [255, 0, 0, 0, 0, 255]);
    }

    #[test]
    fn bgra_rows_with_pitch() {
        let src = [1, 2, 3, 0, 9, 9, 9, 9, 4, 5, 6, 0, 9, 9, 9, 9];
        let mut rgb = [0; 6];
        bgra_to_rgb(&src, 8, (1, 2), &mut rgb).unwrap();
        assert_eq!(rgb, [3, 2, 1, 6, 5, 4]);
    }
}
