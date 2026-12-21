//! Una unidad de acceso Annex B por fotograma, sin contenedor.
use crate::{Error, Result, capture::Image, ipc, mf::Mft, pipe::Control};
#[cfg(feature = "openh264")]
use openh264::{OpenH264API, Timestamp, encoder as oh, formats::YUVSlices};
use windows::Win32::Graphics::Direct3D11::ID3D11Device;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Config {
    pub text: bool,
    pub codec: u8,
    pub width: usize,
    pub height: usize,
    pub fps: u32,
    pub bitrate: u32,
}

pub struct Packet {
    pub data: Vec<u8>,
    pub ts: u32,
    pub keyframe: bool,
}

#[derive(Default)]
pub struct Headers {
    vps: Vec<u8>,
    sps: Vec<u8>,
    pps: Vec<u8>,
    request_idr: bool,
    waiting_idr: bool,
}

// Annex B admite prefijos de tres y cuatro bytes. Los ceros de relleno
// anteriores al siguiente prefijo no forman parte de la NAL.
fn units(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let prefix = |b: &[u8]| b.windows(3).position(|p| p == [0, 0, 1]);
    let mut rest = prefix(data).map_or(&[][..], |i| &data[i + 3..]);
    std::iter::from_fn(move || {
        while !rest.is_empty() {
            let end = prefix(rest).unwrap_or(rest.len());
            let nal = &rest[..end];
            rest = rest.get(end + 3..).unwrap_or_default();
            if let Some(last) = nal.iter().rposition(|&b| b != 0) {
                return Some(&nal[..=last]);
            }
        }
        None
    })
}

// Primeros dos ue(v) del RBSP. Basta con un prefijo acotado para first_mb y slice_type.
fn slice_type(nal: &[u8]) -> Option<u32> {
    let mut zeros = 0;
    let mut bits = nal
        .iter()
        .skip(1)
        .take(16)
        .copied()
        .filter(|&b| {
            let escape = zeros == 2 && b == 3;
            zeros = if b == 0 { zeros + 1 } else { 0 };
            !escape
        })
        .flat_map(|byte| (0..8).rev().map(move |i| (byte >> i) & 1));
    let mut ue = || {
        let mut n = 0;
        while bits.next()? == 0 {
            n += 1;
            if n > 20 {
                return None;
            }
        }
        let mut value = 1u32;
        for _ in 0..n {
            value = (value << 1) | u32::from(bits.next()?);
        }
        Some(value - 1)
    };
    ue()?;
    ue().filter(|&v| v < 10)
}

const START: &[u8] = &[0, 0, 0, 1];

impl Headers {
    fn save(&mut self, n: &[u8]) {
        let dst = match n[0] & 31 {
            7 => &mut self.sps,
            8 => &mut self.pps,
            _ => return,
        };
        dst.clear();
        dst.extend_from_slice(START);
        dst.extend_from_slice(n);
    }

    pub fn hevc_headers(&mut self, bytes: &[u8]) {
        for n in units(bytes) {
            let dst = match (n[0] >> 1) & 63 {
                32 => &mut self.vps,
                33 => &mut self.sps,
                34 => &mut self.pps,
                _ => continue,
            };
            dst.clear();
            dst.extend_from_slice(&[0, 0, 0, 1]);
            dst.extend_from_slice(n);
        }
    }
    pub fn hevc(&mut self, bytes: &[u8], ts: u32) -> Result<Option<Packet>> {
        self.hevc_headers(bytes);
        let mut keyframe = false;
        let mut data = Vec::with_capacity(bytes.len());
        for n in units(bytes) {
            let k = (n[0] >> 1) & 63;
            if k > 31 {
                continue;
            }
            if n.len() < 3 {
                return Err("NAL HEVC incompleta".into());
            }
            if data.is_empty() {
                keyframe = matches!(k, 16..=21);
                if keyframe {
                    if self.vps.is_empty() || self.sps.is_empty() || self.pps.is_empty() {
                        self.oversized();
                        return Ok(None);
                    }
                    data.extend_from_slice(&self.vps);
                    data.extend_from_slice(&self.sps);
                    data.extend_from_slice(&self.pps);
                } else if self.waiting_idr {
                    return Ok(None);
                }
            }
            data.extend_from_slice(&[0, 0, 0, 1]);
            data.extend_from_slice(n);
            if data.len() > ipc::MAX_PAYLOAD {
                self.oversized();
                return Ok(None);
            }
        }
        if data.is_empty() {
            return Ok(None);
        }
        self.waiting_idr = false;
        Ok(Some(Packet { data, ts, keyframe }))
    }

    pub fn remember(&mut self, bytes: &[u8]) {
        for n in units(bytes) {
            self.save(n);
        }
    }

    pub fn oversized(&mut self) {
        self.request_idr = true;
        self.waiting_idr = true;
    }

    pub fn take_request(&mut self) -> bool {
        std::mem::take(&mut self.request_idr)
    }

    pub fn packet(&mut self, bytes: &[u8], ts: u32) -> Result<Option<Packet>> {
        if bytes.len() > ipc::MAX_PAYLOAD {
            self.oversized();
            return Ok(None);
        }
        let mut data = Vec::with_capacity(bytes.len());
        let mut keyframe = false;
        let mut vcl = false;
        for n in units(bytes) {
            match n[0] & 31 {
                7 | 8 => {
                    self.save(n);
                    continue;
                }
                1 | 5 => {
                    let kind = slice_type(n).ok_or("cabecera de slice truncada")?;
                    if kind % 5 == 1 {
                        return Err("el codificador emitió una imagen B".into());
                    }
                    if n[0] & 31 == 5 && !keyframe {
                        if self.sps.is_empty() || self.pps.is_empty() {
                            return Err("IDR sin SPS o PPS".into());
                        }
                        data.extend_from_slice(&self.sps);
                        data.extend_from_slice(&self.pps);
                        keyframe = true;
                    }
                    vcl = true;
                }
                _ => {}
            }
            data.extend_from_slice(START);
            data.extend_from_slice(n);
        }
        if data.len() > ipc::MAX_PAYLOAD {
            self.oversized();
            return Ok(None);
        }
        if !vcl {
            return Err("unidad de acceso H.264 inválida".into());
        }
        if self.waiting_idr && !keyframe {
            return Ok(None);
        }
        self.waiting_idr = false;
        Ok(Some(Packet { data, ts, keyframe }))
    }
}

enum Backend {
    Hardware(Mft),
    Microsoft(Mft),
    #[cfg(feature = "openh264")]
    Open(Box<Open>),
}

#[derive(Default)]
pub(crate) struct Retry {
    used: bool,
}

impl Retry {
    pub(crate) fn hardware(&mut self, err: &Error) -> bool {
        let timeout = err
            .downcast_ref::<std::io::Error>()
            .is_some_and(|e| e.kind() == std::io::ErrorKind::TimedOut)
            || err.downcast_ref::<windows::core::Error>().is_some_and(|e| {
                e.code() == windows::Win32::Graphics::Dxgi::DXGI_ERROR_WAIT_TIMEOUT
                    || e.code() == windows::Win32::Foundation::ERROR_TIMEOUT.to_hresult()
                    || e.code()
                        == windows::core::HRESULT::from_win32(
                            windows::Win32::Foundation::WAIT_TIMEOUT.0,
                        )
            });
        timeout && !std::mem::replace(&mut self.used, true)
    }
}

pub struct Encoder {
    config: Config,
    backend: Option<Backend>,
    retry: Retry,
}

impl Encoder {
    fn with(config: Config, backend: Backend) -> Self {
        Self {
            config,
            backend: Some(backend),
            retry: Retry::default(),
        }
    }

    pub fn new(config: Config, device: Option<&ID3D11Device>) -> Result<Self> {
        let hw = Mft::hardware(config, device).or_else(|err| {
            if device.is_some() && config.codec != 0 {
                Mft::hardware(config, None)
            } else {
                Err(err)
            }
        });
        match hw {
            Ok(enc) => {
                eprintln!("MFT de hardware");
                Ok(Self::with(config, Backend::Hardware(enc)))
            }
            Err(err) => {
                eprintln!("MFT de hardware no disponible ({err})");
                Self::fallback(config)
            }
        }
    }

    /// Si no admite el cambio en marcha, se conserva la tasa activa.
    pub fn set_rate(&mut self, rate: u32) -> bool {
        let ok = match &mut self.backend {
            Some(Backend::Hardware(m) | Backend::Microsoft(m)) => m.set_rate(rate),
            #[cfg(feature = "openh264")]
            Some(Backend::Open(o)) => o.rate_option(openh264_sys2::ENCODER_OPTION_BITRATE, rate),
            None => false,
        };
        if ok {
            self.config.bitrate = rate;
        }
        ok
    }

    pub fn uses_hardware(&self) -> bool {
        matches!(self.backend, Some(Backend::Hardware(_)))
    }

    pub fn fallback(config: Config) -> Result<Self> {
        if config.codec != 0 {
            return Err("El códec negociado requiere hardware".into());
        }
        let result = Self::software(config);
        #[cfg(feature = "openh264")]
        let result = result.or_else(|_| Self::open(config));
        result
    }

    fn software(config: Config) -> Result<Self> {
        let enc = Mft::software(config)?;
        eprintln!("H.264: MFT de Microsoft");
        Ok(Self::with(config, Backend::Microsoft(enc)))
    }

    #[cfg(feature = "openh264")]
    fn open(config: Config) -> Result<Self> {
        let enc = Open::new(config)?;
        eprintln!("H.264: OpenH264");
        Ok(Self::with(config, Backend::Open(Box::new(enc))))
    }

    pub fn push(
        &mut self,
        image: &mut Image,
        ts: u64,
        mut force: bool,
        ctl: &Control,
    ) -> Result<Vec<Packet>> {
        loop {
            if ctl.paused() {
                return Ok(Vec::new());
            }
            let backend = self.backend.as_mut().ok_or("codificador cerrado")?;
            let hardware = matches!(backend, Backend::Hardware(_));
            let direct =
                matches!(backend, Backend::Hardware(mft) if mft.native_input(image).is_some());
            if !direct
                && let Some(native) = &image.native
                && image.data.is_empty()
            {
                native.download(&mut image.data)?;
            }
            if !direct && image.data.len() != self.config.width * self.config.height * 3 / 2 {
                return Err("tamaño NV12 incorrecto".into());
            }
            if ctl.paused() {
                return Ok(Vec::new());
            }
            let result = match backend {
                Backend::Hardware(mft) | Backend::Microsoft(mft) => mft.push(image, ts, force, ctl),
                #[cfg(feature = "openh264")]
                Backend::Open(enc) => return enc.push(&image.data, ts, force),
            };
            let err = match result {
                Ok(packets) => return Ok(packets),
                Err(e) => e,
            };
            eprintln!("Fallo de codificación MFT ({err})");
            // Si falla la subida DXGI, aún se puede negociar NV12 en memoria
            // con el MFT de hardware. El nuevo MFT ya no tiene gestor DXGI.
            let retry_in_memory = image.native.is_none()
                && matches!(backend, Backend::Hardware(mft) if mft.uses_dxgi());
            // Liberar primero la sesión del controlador, incluso al reintentar.
            drop(self.backend.take());
            force = true;
            if hardware {
                if self.retry.hardware(&err) || retry_in_memory {
                    let device = image.native.as_ref().and_then(|s| s.device());
                    if let Ok(enc) = Mft::hardware(self.config, device) {
                        self.backend = Some(Backend::Hardware(enc));
                        continue;
                    }
                }
                *self = Self::fallback(self.config)?;
            } else {
                #[cfg(feature = "openh264")]
                {
                    *self = Self::open(self.config)?;
                }
                #[cfg(not(feature = "openh264"))]
                return Err(err);
            }
        }
    }

    pub fn finish(&mut self) -> Result<Vec<Packet>> {
        match self.backend.as_mut().ok_or("codificador cerrado")? {
            Backend::Hardware(mft) | Backend::Microsoft(mft) => mft.finish(),
            #[cfg(feature = "openh264")]
            Backend::Open(_) => Ok(Vec::new()),
        }
    }
}

#[cfg(feature = "openh264")]
struct Open {
    encoder: oh::Encoder,
    initial_peak: Option<u32>,
    size: (usize, usize),
    chroma: Vec<u8>,
    headers: Headers,
}

#[cfg(feature = "openh264")]
impl Open {
    fn new(c: Config) -> Result<Self> {
        let config = oh::EncoderConfig::new()
            .usage_type(if c.text {
                oh::UsageType::ScreenContentRealTime
            } else {
                oh::UsageType::CameraVideoRealTime
            })
            .profile(oh::Profile::Baseline)
            .bitrate(oh::BitRate::from_bps(c.bitrate))
            .rate_control_mode(oh::RateControlMode::Bitrate)
            .max_frame_rate(oh::FrameRate::from_hz(c.fps as f32))
            .intra_frame_period(oh::IntraFramePeriod::from_num_frames(c.fps * 2))
            .skip_frames(true);
        Ok(Self {
            initial_peak: Some(crate::rate::peak(c.bitrate)),
            encoder: oh::Encoder::with_api_config(OpenH264API::from_source(), config)?,
            size: (c.width, c.height),
            chroma: vec![0; c.width * c.height / 2],
            headers: Headers::default(),
        })
    }

    fn rate_option(&mut self, key: openh264_sys2::ENCODER_OPTION, rate: u32) -> bool {
        use openh264_sys2::{SBitrateInfo, SPATIAL_LAYER_ALL};
        let mut info = SBitrateInfo {
            iLayer: SPATIAL_LAYER_ALL,
            iBitrate: rate as i32,
        };
        // SAFETY: solo BITRATE y MAX_BITRATE, ambas reciben SBitrateInfo.
        // encode_at ya inicializó la sesión y no quedan préstamos de la salida.
        unsafe {
            self.encoder
                .raw_api()
                .set_option(key, (&raw mut info).cast())
                == 0
        }
    }

    fn push(&mut self, nv12: &[u8], ts: u64, force: bool) -> Result<Vec<Packet>> {
        let (w, h) = self.size;
        let (y, uv) = nv12.split_at(w * h);
        let (u, v) = self.chroma.split_at_mut(w * h / 4);
        for (i, pair) in uv.as_chunks::<2>().0.iter().enumerate() {
            u[i] = pair[0];
            v[i] = pair[1];
        }
        let src = YUVSlices::new((y, u, v), self.size, (w, w / 2, w / 2));
        if self.headers.take_request() || force {
            self.encoder.force_intra_frame();
        }
        let stream = self
            .encoder
            .encode_at(&src, Timestamp::from_millis(ts / 90))?;
        let packet = if stream.num_layers() == 0 {
            None
        } else {
            self.headers.packet(&stream.to_vec(), ts as u32)?
        };
        // OpenH264 se inicializa al recibir la primera imagen. La ventana
        // de salida cubre también esa imagen y cualquier rechazo de la opción.
        if let Some(peak) = self.initial_peak.take() {
            self.rate_option(openh264_sys2::ENCODER_OPTION_MAX_BITRATE, peak);
        }
        Ok(packet.into_iter().collect())
    }
}

#[cfg(test)]
mod tests;
