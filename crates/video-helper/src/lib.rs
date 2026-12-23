//! Punto de entrada compartido por el auxiliar y el proceso hijo del ejemplo.
#![deny(clippy::undocumented_unsafe_blocks)]
#![warn(unsafe_op_in_unsafe_fn)]

mod audio;
#[cfg(feature = "openh264")]
mod background;
mod capture;
mod decode;
pub mod dipc;
pub mod effects;
mod encoder;
mod gpu;
pub mod ipc;
mod login;
mod mf;
mod pipe;
mod play;
mod play_wire;
mod privacy;
mod rate;
mod scale;
#[cfg(test)]
#[path = "../examples/support/mod.rs"]
mod support;
mod wgc;

use capture::{Event, Image, Latest, Picked};
use encoder::{Config, Encoder, Packet};
use pipe::{Control, Pipe};
use std::{
    ffi::OsString,
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
    time::{Duration, Instant},
};

pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Result<T> = std::result::Result<T, Error>;

// El apartamento se cierra en el mismo hilo, después de soltar sus interfaces.
struct Apartment(unsafe fn(), std::marker::PhantomData<*const ()>);

impl Apartment {
    fn login() -> Result<Self> {
        use windows::Win32::System::Com::*;
        // SAFETY: hilo de la ventana, puntero reservado nulo.
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.ok()?;
        Ok(Self(CoUninitialize, std::marker::PhantomData))
    }

    fn playback() -> Result<Self> {
        use windows::Win32::System::WinRT::*;
        // SAFETY: hilo dedicado del reproductor, sin apartamento previo.
        unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
        Ok(Self(RoUninitialize, std::marker::PhantomData))
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: cada constructor guarda el cierre de su inicialización exitosa.
        // El marcador impide trasladar la guardia a otro hilo.
        unsafe { (self.0)() };
    }
}

pub fn exit_code(error: &Error) -> std::process::ExitCode {
    match error.downcast_ref::<capture::SelectionError>() {
        Some(capture::SelectionError::Refused(_)) => 4.into(),
        Some(capture::SelectionError::WindowGone) => 6.into(),
        Some(capture::SelectionError::MonitorGone) => 5.into(),
        Some(capture::SelectionError::CameraGone) => 7.into(),
        None => std::process::ExitCode::FAILURE,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    Probe,
    CheckHelper,
    CheckCodec,
    Screen,
    Window,
    Camera,
    /// Sin captura: decodifica lo que manda la app (ver `dipc`).
    Decode,
    Background,
    Play,
    /// Sin vídeo: la página de inicio de sesión de Discord (ver `login`).
    Login,
}

struct Options {
    configured: bool,
    adaptive: bool,
    mode: u8,
    codec: u8,
    pipe: String,
    parent_pid: u32,
    source: Source,
    fps: u32,
    bitrate: u32,
    /// Tamaño máximo de la imagen codificada (`--max-size 2560x1440`).
    max: (u32, u32),
    /// Lo elegido en la app: `--monitor-at X:Y` (un punto de la pantalla
    /// en coordenadas virtuales) o `--window-id HWND:PID`.
    picked: Option<Picked>,
    /// Empezar con el audio de la fuente (`--audio on`).
    audio: bool,
    /// La cámara elegida (`--camera-id`, ver `ipc::camera_id`); 0: la primera.
    camera: u64,
}

/// `A:B` (las pantallas a la izquierda tienen coordenadas negativas).
fn pair(value: &str) -> Result<(&str, &str)> {
    value
        .split_once(':')
        .ok_or_else(|| "se esperaban dos números separados por «:»".into())
}

/// Los mismos límites al arrancar y al cambiar de calidad en marcha.
fn check_limits(fps: u32, kbps: u32, max: (u32, u32)) -> Result<()> {
    if !(1..=MAX_FPS).contains(&fps) || !(1..=MAX_KBPS).contains(&kbps) {
        return Err("se requieren 1–120 fps y 1–20000 kbit/s".into());
    }
    if !(2..=scale::LIMIT.0).contains(&max.0) || !(2..=scale::LIMIT.1).contains(&max.1) {
        return Err("tamaño máximo fuera de 2×2–3840×2160".into());
    }
    Ok(())
}

impl Options {
    fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Self> {
        let mut configured = false;
        let mut adaptive = true;
        let mut mode = 0;
        let mut codec = 0;
        let mut parent_pid = None;
        let mut audio = None;
        let utf8 = |s: OsString| s.into_string().map_err(|_| "argumento no Unicode");
        let (mut pipe, mut source, mut fps, mut kbps) = (None, None, None, None);
        let mut max = None;
        let mut picked = None;
        let mut camera = None;
        while let Some(flag) = args.next() {
            let flag = utf8(flag)?;
            let value = utf8(args.next().ok_or("falta un valor de argumento")?)?;
            match flag.as_str() {
                "--effects" if value == "on" => configured = true,
                "--fixed" if value == "on" => adaptive = false,
                "--text" if value == "on" => mode = 2,
                "--game" if value == "on" => mode = 1,
                "--codec" => {
                    codec = match value.as_str() {
                        "hevc" => 1,
                        "av1" => 2,
                        _ => return Err("Códec inválido".into()),
                    }
                }
                "--pipe"
                    if pipe.is_none()
                        && (1..=247).contains(&value.len())
                        && value
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
                        && !matches!(value.as_str(), "." | "..") =>
                {
                    pipe = Some(value)
                }
                "--source" if source.is_none() => {
                    source = Some(match value.as_str() {
                        "probe" => Source::Probe,
                        "check-helper" => Source::CheckHelper,
                        "check-codec" => Source::CheckCodec,
                        "screen" => Source::Screen,
                        "window" => Source::Window,
                        "camera" => Source::Camera,
                        "decode" => Source::Decode,
                        "background" => Source::Background,
                        "play" => Source::Play,
                        "login" => Source::Login,
                        _ => return Err("origen de vídeo desconocido".into()),
                    })
                }
                "--parent-pid" if parent_pid.is_none() => {
                    parent_pid = Some(value.parse::<std::num::NonZeroU32>()?.get());
                }
                "--fps" if fps.is_none() => fps = Some(value.parse::<u32>()?),
                "--max-bitrate" if kbps.is_none() => kbps = Some(value.parse::<u32>()?),
                "--max-size" if max.is_none() => {
                    let (w, h) = value.split_once('x').ok_or("tamaño inválido")?;
                    max = Some((w.parse::<u32>()?, h.parse::<u32>()?));
                }
                "--monitor-at" if picked.is_none() => {
                    let (x, y) = pair(&value)?;
                    picked = Some(Picked::Monitor(x.parse()?, y.parse()?));
                }
                "--window-id" if picked.is_none() => {
                    let (hwnd, pid) = pair(&value)?;
                    picked = Some(Picked::Window(hwnd.parse()?, pid.parse()?));
                }
                "--camera-id" if camera.is_none() => camera = Some(value.parse::<u64>()?),
                "--audio" if audio.is_none() => {
                    audio = Some(match value.as_str() {
                        "on" => true,
                        "off" => false,
                        _ => return Err("--audio admite on u off".into()),
                    });
                }
                _ => return Err("argumento inválido o duplicado".into()),
            }
        }
        let (fps, kbps) = (fps.unwrap_or(30), kbps.unwrap_or(2500));
        let max = max.unwrap_or(scale::DEFAULT_MAX);
        check_limits(fps, kbps, max)?;
        // La cámara solo da 720p30 (NV12 del lector).
        if source == Some(Source::Camera) && (max != scale::DEFAULT_MAX || fps > 30) {
            return Err("la cámara solo admite 1280x720 y 30 fps".into());
        }
        if camera.is_some() && source != Some(Source::Camera) {
            return Err("--camera-id es solo para la cámara".into());
        }
        // La app siempre nombra qué se captura.
        let coherent = match (source, picked) {
            (Some(Source::Screen), Some(Picked::Monitor(..)))
            | (Some(Source::Window), Some(Picked::Window(..))) => true,
            (
                Some(
                    Source::Probe
                    | Source::CheckHelper
                    | Source::CheckCodec
                    | Source::Camera
                    | Source::Decode
                    | Source::Background
                    | Source::Play
                    | Source::Login,
                ),
                None,
            ) => audio != Some(true),
            (None, _) => return Err("falta --source".into()),
            _ => false,
        };
        if !coherent {
            return Err("la pantalla o la ventana no corresponde al origen".into());
        }
        Ok(Self {
            configured,
            adaptive,
            mode,
            codec,
            parent_pid: parent_pid.ok_or("falta --parent-pid")?,
            pipe: pipe.ok_or("falta --pipe")?,
            source: source.ok_or("falta --source")?,
            fps,
            bitrate: kbps * 1000,
            max,
            picked,
            audio: audio.unwrap_or(false),
            camera: camera.unwrap_or(0),
        })
    }
}

/// La prueba no abre dispositivos. Solo sale un byte por el pipe, jamás la imagen.
fn check_codec(codec: u8) -> Result<bool> {
    let _media = mf::Media::start()?;
    let config = Config {
        width: 640,
        height: 360,
        fps: 30,
        bitrate: 1_000_000,
        text: false,
        codec,
    };
    let mut encoder = Encoder::new(config, None)?;
    let mut image = Image {
        width: config.width,
        height: config.height,
        data: vec![128; config.width * config.height * 3 / 2],
        native: None,
    };
    let mut packets = encoder.push(&mut image, 0, true, &Control::default())?;
    packets.extend(encoder.finish()?);
    Ok(packets.iter().any(|p| p.keyframe && !p.data.is_empty()))
}

/// Ejecutar en un proceso dedicado. El lector del pipe termina el proceso en
/// cuanto llega Stop o se desconecta el servidor, incluso durante la selección.
pub fn run() -> Result<()> {
    let opts = Options::parse(std::env::args_os().skip(1))?;
    if matches!(opts.source, Source::CheckHelper | Source::CheckCodec) {
        let (pipe, _parent) = Pipe::open(&opts.pipe, opts.parent_pid)?;
        let ok = opts.source == Source::CheckHelper || check_codec(opts.codec).unwrap_or(false);
        return pipe.send(&[u8::from(ok)]);
    }
    if opts.source == Source::Probe {
        let (pipe, _parent) = Pipe::open(&opts.pipe, opts.parent_pid)?;
        let _media = mf::Media::start()?;
        let mut mask = 0;
        for codec in [1, 2] {
            let config = Config {
                width: opts.max.0 as usize,
                height: opts.max.1 as usize,
                bitrate: opts.bitrate,
                fps: opts.fps,
                text: false,
                codec,
            };
            if mf::Mft::probe(config).unwrap_or(false) {
                mask |= codec;
            }
        }
        return pipe.send(&[mask]);
    }
    if opts.source == Source::Login {
        let (pipe, _parent) = Pipe::open(&opts.pipe, opts.parent_pid)?;
        let base = std::env::var_os("LOCALAPPDATA").ok_or("falta LOCALAPPDATA")?;
        let data = std::path::Path::new(&base).join(r"DiscordLigero\entrar");
        return login::run(pipe, &data);
    }
    if opts.source == Source::Play {
        let (pipe, parent) = Pipe::open(&opts.pipe, opts.parent_pid)?;
        // Ningún error de la pila HTTP o de Media Foundation sale al registro.
        return play::run(pipe, parent).map_err(|_| "No se puede reproducir este formato".into());
    }
    if opts.source == Source::Background {
        let (pipe, parent) = Pipe::open(&opts.pipe, opts.parent_pid)?;
        let _media = mf::Media::start()?;
        #[cfg(feature = "openh264")]
        return background::run(pipe, parent).map_err(|_| "No se pudo leer el vídeo".into());
        #[cfg(not(feature = "openh264"))]
        return Err("esta compilación no convierte vídeos".into());
    }
    if opts.source == Source::Decode {
        let (pipe, parent) = Pipe::open(&opts.pipe, opts.parent_pid)?;
        let _media = mf::Media::start()?;
        return decode::run(pipe, parent);
    }
    let (pipe, control, changes) = Pipe::configured(opts.configured, &opts.pipe, opts.parent_pid)?;
    let _media = mf::Media::start()?;
    let (tx, rx) = mpsc::channel();
    let latest = Latest::default();
    let feed = capture::Feed {
        tx: tx.clone(),
        latest: latest.clone(),
        fps: opts.fps,
        max: opts.max,
        control: control.clone(),
    };
    let (source, picked) = (opts.source, opts.picked);
    let live = capture::Live {
        changes,
        pipe: pipe.clone(),
        parent_pid: opts.parent_pid,
        audio: opts.audio,
        camera: opts.camera,
    };
    thread::Builder::new()
        .name("captura".into())
        .spawn(move || {
            // Media Foundation ya mantiene vivo el apartamento MTA del proceso.
            let _ = tx.send(match capture::start(source, picked, feed, live) {
                Ok(()) => Event::Closed,
                Err(e) => Event::Failure(e),
            });
        })?;
    stream(&opts, &control, rx, latest, |wire| pipe.send(&wire))
}

/// 2K a 120 fps necesita unos 20 Mbit/s; es el techo que acepta el auxiliar.
const MAX_KBPS: u32 = 20_000;
/// 1080p y 2K se pueden pedir a 60, 90 o 120 fps.
const MAX_FPS: u32 = 120;

fn start_encoder(config: Config, image: &Image) -> Result<Encoder> {
    let device = image.native.as_ref().and_then(capture::Native::device);
    if device.is_some() {
        eprintln!("Entrada D3D11 NV12 {}x{}", config.width, config.height);
    }
    // Sin textura WGC, el MFT de hardware recibe NV12 compacto en memoria.
    Encoder::new(config, device)
}

// La cámara entrega NV12 720p. Reducir en el mismo búfer, por pares UV.
fn compact_nv12(image: &mut Image) -> Result<()> {
    if let Some(native) = image.native.take() {
        native.download(&mut image.data)?;
    }
    let data = &mut image.data;
    if (image.width, image.height) != (1280, 720) || data.len() < 1280 * 1080 {
        return Err("NV12".into());
    }
    for y in 0..360 {
        for x in 0..640 {
            data[y * 640 + x] = data[y * 2560 + x * 2];
        }
    }
    for y in 0..180 {
        for x in 0..320 {
            let src = 1280 * 720 + y * 2560 + x * 4;
            let dst = 640 * 360 + y * 640 + x * 2;
            data[dst] = data[src];
            data[dst + 1] = data[src + 1];
        }
    }
    data.truncate(640 * 540);
    (image.width, image.height) = (640, 360);
    Ok(())
}

fn applied_rate(current: u32, next: u32, set: impl FnOnce(u32) -> bool) -> u32 {
    if current != next && set(next) {
        next
    } else {
        current
    }
}

#[test]
fn rejected_rate_keeps_previous_target() {
    assert_eq!(applied_rate(800, 600, |_| false), 800);
    assert_eq!(applied_rate(800, 600, |_| true), 600);
    assert_eq!(applied_rate(800, 800, |_| unreachable!()), 800);
}
fn can_restart(elapsed: Duration) -> bool {
    elapsed >= Duration::from_secs(5)
}

#[test]
fn dual_camera_and_restart_limit() {
    let mut im = Image {
        width: 1280,
        height: 720,
        data: vec![42; 1280 * 1080],
        native: None,
    };
    im.data[1280 * 720..]
        .as_chunks_mut::<2>()
        .0
        .iter_mut()
        .for_each(|uv| uv.copy_from_slice(&[100, 150]));
    compact_nv12(&mut im).unwrap();
    assert_eq!((im.width, im.height, im.data.len()), (640, 360, 640 * 540));
    assert_eq!(&im.data[640 * 360 - 1..640 * 360 + 2], &[42, 100, 150]);
    assert!(!can_restart(Duration::from_millis(4999)));
    assert!(can_restart(Duration::from_secs(5)));
}
// El MFT asíncrono aún puede devolver paquetes de la fuente anterior.
fn crossed(boundary: &mut Option<u32>, ts: u32, key: bool) -> bool {
    if let Some(first) = *boundary {
        if !key || ts.wrapping_sub(first) > i32::MAX as u32 {
            return false;
        }
        *boundary = None;
    }
    true
}

#[test]
fn switch_waits_for_new_source_idr() {
    let mut start = Some(2);
    assert!(!crossed(&mut start, u32::MAX, true));
    assert!(!crossed(&mut start, 2, false));
    assert!(crossed(&mut start, 3, true));
    assert!(crossed(&mut start, 4, false));
}

fn stream(
    opts: &Options,
    ctl: &Control,
    rx: Receiver<Event>,
    mut latest: Latest,
    mut send: impl FnMut(Vec<u8>) -> Result<()>,
) -> Result<()> {
    let mut picked = opts.picked;
    let mut effects = ctl.effects.clone();
    let mut lens = privacy::Effects::default();
    let mut magnified = Image::default();
    let mut boundary = None;
    let mut image = Image::default();
    let mut encoder: Option<(Config, Encoder)> = None;
    let mut first = None;
    let mut index = 0u64;
    let mut next = Instant::now();
    let (mut fps, mut bitrate) = (opts.fps, opts.bitrate);
    let period = |fps: u32| Duration::from_secs_f64(1.0 / f64::from(fps));
    // Marca (90 kHz) del primer fotograma desde el último cambio.
    let mut base = 0u64;
    let mut epoch = ctl.epoch();
    let mut awaiting_idr = true;
    let mut ts = 0;
    // Desde el primer fotograma enviado: el arranque no cuenta.
    let mut rate: Option<Rate> = None;
    let mut change = false;
    let mut preview = Preview::default();
    let mut mode = opts.mode;
    let mut last = None::<Instant>;
    let mut mean = opts.bitrate;
    let mut window = rate::Window::default();
    let mut network_reduced = false;
    let mut adapt = rate::Adapt::default();
    let mut since = Instant::now();
    let mut spent = Duration::ZERO;
    let mut count = 0u32;
    let mut recover = false;
    let mut retry_at = Instant::now();
    let mut restarted = None::<Instant>;
    let mut started = false;
    let mut dual = false;
    let mut emit = |packet: Packet,
                    mean: u32,
                    recover: &mut bool,
                    awaiting: &mut bool,
                    epoch: usize|
     -> Result<Option<Vec<u8>>> {
        if ctl.epoch() != epoch || (*awaiting && !packet.keyframe) {
            return Ok(None);
        }
        if !window.allow(Instant::now(), packet.data.len(), mean) {
            *awaiting = true;
            *recover = true;
            return Ok(None);
        }
        *awaiting = false;
        let frame = ipc::Frame {
            flags: u8::from(packet.keyframe),
            ts: packet.ts,
            data: &packet.data,
        };
        Ok(Some(frame.encode()?))
    };
    loop {
        thread::sleep(next.saturating_duration_since(Instant::now()));
        let interval = period(fps);
        next += interval;
        if next < Instant::now() {
            next = Instant::now() + interval;
        }
        // Una pausa breve puede empezar y terminar entre dos ticks.
        // Invalidar también lo que el MFT asíncrono aún no ha entregado.
        let now = ctl.epoch();
        if epoch != now {
            encoder = None;
            epoch = now;
            awaiting_idr = true;
        }
        let compact = opts.source == Source::Camera && ctl.compact.load(Ordering::Acquire);
        // Al volver a 720p, seguir enviando 360p hasta poder recrear.
        let event =
            if compact != dual && (compact || restarted.is_none_or(|t| can_restart(t.elapsed()))) {
                dual = compact;
                Ok(Event::Changed {
                    replacement: None,
                    fps: if dual { 15 } else { opts.fps },
                    bitrate: if dual { 800_000 } else { opts.bitrate },
                    mode: opts.mode,
                })
            } else {
                rx.try_recv()
            };
        match event {
            Ok(Event::Closed) => {
                if let Some((_, mut enc)) = encoder
                    && let Ok(packets) = enc.finish()
                {
                    for p in packets {
                        if !crossed(&mut boundary, p.ts, p.keyframe) {
                            continue;
                        }
                        if let Some(wire) = emit(p, mean, &mut recover, &mut awaiting_idr, epoch)? {
                            send(wire)?;
                        }
                    }
                }
                return send(ipc::Frame::end(ts as u32).encode()?);
            }
            Ok(Event::Failure(e)) => return Err(e),
            Ok(Event::Changed {
                replacement,
                fps: f,
                bitrate: b,
                mode: t,
            }) => {
                if first.is_some() {
                    // Las marcas siguen creciendo con el ritmo nuevo.
                    base = ts + 90_000 / u64::from(fps);
                }
                if let Some((source, slot)) = replacement {
                    picked = Some(source);
                    latest = slot;
                    image = Image::default();
                    lens = privacy::Effects::default();
                    awaiting_idr = true;
                    boundary = Some(base as u32);
                }
                (fps, bitrate, mean, mode) = (f, b, b, t);
                ctl.downscale
                    .store(false, std::sync::atomic::Ordering::Relaxed);
                adapt = rate::Adapt::default();
                network_reduced = false;
                since = Instant::now();
                count = 0;
                spent = Duration::ZERO;
                (first, index, rate) = (None, 0, None);
                change = true;
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => return Err("captura interrumpida".into()),
        }
        if epoch & 1 != 0 || ctl.epoch() != epoch {
            continue;
        }
        // Evitar codificar IDR en cada paso mientras se libera presupuesto.
        if recover && Instant::now() < retry_at {
            continue;
        }
        let fresh = latest.update(&mut image)?;
        if dual && fresh {
            compact_nv12(&mut image)?;
        }
        if opts.source == Source::Camera && (image.width == 640) != dual {
            continue;
        }
        let options = ctl.zoom.load(Ordering::Acquire);
        effects.follow = options & 256 != 0;
        effects.instant = options & 512 != 0;
        let zoom = options as u8;
        let enlarging = zoom >= 15 || lens.animating();
        if !rate::due(
            mode == 2,
            fresh || awaiting_idr || change || enlarging,
            last.map_or(Duration::MAX, |t| t.elapsed()),
        ) {
            continue;
        }
        if image.data.is_empty() && image.native.is_none() {
            continue;
        }
        // Conservar el original ya protegido para animar incluso en un escritorio inmóvil.
        let image = if let Some(source) = picked
            && enlarging
        {
            (magnified.width, magnified.height) = (image.width, image.height);
            if let Some(native) = &image.native {
                native.download(&mut magnified.data)?;
            } else {
                magnified.data.clone_from(&image.data);
            }
            effects.zoom = zoom;
            lens.zoom(
                &mut magnified.data,
                (image.width, image.height),
                source,
                &effects,
            );
            &mut magnified
        } else {
            magnified.data = Vec::new();
            &mut image
        };
        let desktop_preview = opts.configured && (effects.private() || enlarging);
        preview.desktop = desktop_preview;
        if (opts.source == Source::Camera || desktop_preview)
            && let Some(wire) = preview.take(image, Instant::now())
        {
            send(wire)?;
        }
        let config = Config {
            text: mode == 2,
            codec: opts.codec,
            width: image.width,
            height: image.height,
            fps,
            bitrate,
        };
        // La captura ya escaló la imagen al tamaño estable, incluso durante un arrastre.
        let compact_camera = opts.source == Source::Camera && image.native.is_none();
        if encoder
            .as_ref()
            .is_none_or(|(old, enc)| *old != config || (compact_camera && enc.uses_hardware()))
        {
            if restarted.is_some_and(|t| !can_restart(t.elapsed())) {
                continue;
            }
            if started {
                restarted = Some(Instant::now());
            }
            started = true;
            drop(encoder.take());
            let enc = if compact_camera {
                Encoder::fallback(config)?
            } else {
                start_encoder(config, image)?
            };
            encoder = Some((config, enc));
            awaiting_idr = true;
        }
        let start = first.get_or_insert_with(Instant::now);
        index = index.max((start.elapsed().as_secs_f64() * f64::from(fps)).round() as u64);
        ts = base + index * 90_000 / u64::from(fps);
        index += 1;
        // Al cambiar de fuente, un IDR: quien mira no arrastra la anterior.
        let force = ctl.take_request() | std::mem::take(&mut recover) | std::mem::take(&mut change);
        let (active, enc) = encoder.as_mut().ok_or("sin codificador")?;
        if ctl.epoch() != epoch {
            continue;
        }
        let begin = Instant::now();
        last = Some(begin);
        for p in enc.push(image, ts, force, ctl)? {
            if !crossed(&mut boundary, p.ts, p.keyframe) {
                continue;
            }
            if let Some(wire) = emit(p, mean, &mut recover, &mut awaiting_idr, epoch)? {
                send(wire)?;
                let now = Instant::now();
                if let Some(real) = rate.get_or_insert_with(|| Rate::new(now)).frame(now) {
                    eprintln!("Vídeo: {real:.1} fps reales de {fps} pedidos");
                }
            }
        }
        if recover {
            retry_at = Instant::now() + Duration::from_millis(150);
        }
        spent += begin.elapsed();
        count += 1;
        use std::sync::atomic::Ordering;
        if ctl.stats.swap(false, Ordering::AcqRel) {
            let [a, b] = (config.width as u16).to_le_bytes();
            let [c, d] = (config.height as u16).to_le_bytes();
            send(
                ipc::Frame {
                    flags: ipc::STATS,
                    ts: bitrate,
                    data: &[
                        a,
                        b,
                        c,
                        d,
                        u8::from(enc.uses_hardware()) | (u8::from(network_reduced) << 1),
                    ],
                }
                .encode()?,
            )?;
        }
        if since.elapsed() >= Duration::from_secs(1) {
            let feedback = ctl.feedback.swap(0, Ordering::AcqRel);
            let bad = rate::overloaded(feedback == 2, spent / count, interval);
            let next_rate = if opts.adaptive {
                adapt.next(bitrate, mean, bad)
            } else {
                mean
            };
            let previous = bitrate;
            bitrate = applied_rate(bitrate, next_rate, |n| enc.set_rate(n));
            // Segundo bit de STATS. Solo avisar si el codificador aceptó el cambio.
            let reduced = network_limited(network_reduced, feedback == 2, previous, bitrate, mean);
            if reduced != network_reduced {
                network_reduced = reduced;
                ctl.stats.store(true, Ordering::Release);
            }
            active.bitrate = bitrate;
            let small = ctl.downscale.load(Ordering::Relaxed);
            ctl.downscale.store(
                mode == 1 && rate::reduce_game(small, bitrate, mean),
                Ordering::Relaxed,
            );
            since = Instant::now();
            count = 0;
            spent = Duration::ZERO;
        }
    }
}

fn network_limited(active: bool, congested: bool, previous: u32, current: u32, goal: u32) -> bool {
    current < goal && (active || (congested && current < previous))
}

#[test]
fn network_warning_tracks_applied_rate() {
    assert!(!network_limited(false, true, 100, 100, 100));
    assert!(!network_limited(false, false, 100, 90, 100));
    assert!(network_limited(false, true, 100, 90, 100));
    assert!(network_limited(true, false, 90, 95, 100));
    assert!(!network_limited(true, false, 95, 100, 100));
}

/// Nuestra cámara en pequeño para la app, sin pasar por el codificador.
#[derive(Default)]
struct Preview {
    desktop: bool,
    last: Option<Instant>,
    nv12: Vec<u8>,
    rgb: Vec<u8>,
}

impl Preview {
    /// Unas diez imágenes por segundo bastan para verse uno mismo.
    const EVERY: Duration = Duration::from_millis(95);

    /// La trama lista para enviar, si ya toca otra. Un fallo aquí no es un
    /// motivo para dejar de emitir.
    fn take(&mut self, image: &Image, now: Instant) -> Option<Vec<u8>> {
        if self.last.is_some_and(|t| {
            now.duration_since(t)
                < if self.desktop {
                    Duration::from_millis(240)
                } else {
                    Self::EVERY
                }
        }) {
            return None;
        }
        self.last = Some(now);
        let nv12 = match &image.native {
            Some(native) => {
                native.download(&mut self.nv12).ok()?;
                &self.nv12
            }
            None => &image.data,
        };
        let (w, h) = ipc::PREVIEW_SIZE;
        self.rgb.resize(ipc::PREVIEW_LEN, 0);
        let area = decode::Area {
            x: 0,
            y: 0,
            w: image.width as u32,
            h: image.height as u32,
        };
        let size = (w as u16, h as u16);
        decode::nv12_to_rgb(nv12, image.width, image.height, area, size, &mut self.rgb).ok()?;
        // En espejo, como se ve uno siempre.
        if !self.desktop {
            for row in self.rgb.chunks_exact_mut(w as usize * 3) {
                row.as_chunks_mut::<3>().0.reverse();
            }
        }
        let frame = ipc::Frame {
            flags: ipc::PREVIEW,
            ts: u32::from(self.desktop),
            data: &self.rgb,
        };
        frame.encode().ok()
    }
}

/// Fotogramas enviados por segundo, medidos cada [`Rate::WINDOW`].
struct Rate {
    since: Instant,
    frames: u32,
}

impl Rate {
    const WINDOW: Duration = Duration::from_secs(5);

    fn new(now: Instant) -> Self {
        Self {
            since: now,
            frames: 0,
        }
    }

    /// Cuenta uno; al cerrar una ventana devuelve los fps de esa ventana.
    fn frame(&mut self, now: Instant) -> Option<f64> {
        self.frames += 1;
        let elapsed = now.duration_since(self.since);
        if elapsed < Self::WINDOW {
            return None;
        }
        let fps = f64::from(self.frames) / elapsed.as_secs_f64();
        *self = Self::new(now);
        Some(fps)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parse(args: &str) -> Result<Options> {
        Options::parse(args.split_whitespace().map(OsString::from))
    }

    #[test]
    fn apartment_is_released_before_switching_thread_model() {
        thread::spawn(|| {
            drop(Apartment::login().unwrap());
            drop(Apartment::playback().unwrap());
            drop(Apartment::login().unwrap());
        })
        .join()
        .unwrap();
    }

    #[test]
    fn diagnostics_never_capture() {
        for mode in ["check-helper", "check-codec"] {
            let args = format!("--parent-pid 1 --pipe p --source {mode}");
            assert!(parse(&args).is_ok());
            assert!(parse(&format!("{args} --audio on")).is_err());
            assert!(parse(&format!("{args} --monitor-at 0:0")).is_err());
        }
    }

    #[test]
    fn probe_and_mode_options() {
        let p =
            parse("--parent-pid 1 --source probe --pipe p --max-size 1920x1080 --fps 60").unwrap();
        assert_eq!(p.source, Source::Probe);
        let q=parse("--parent-pid 1 --source screen --monitor-at 0:0 --pipe p --codec av1 --text on --fixed on").unwrap();
        assert!(q.mode == 2 && !q.adaptive);
        assert_eq!(q.codec, 2);
    }
    #[test]
    fn arguments_and_limits() {
        let opts =
            parse("--parent-pid 1 --source window --window-id 1:1 --max-bitrate 1250 --pipe a-b_23 --fps 25")
                .unwrap();
        assert_eq!(opts.source, Source::Window);
        assert_eq!(opts.fps, 25);
        assert_eq!(opts.bitrate, 1_250_000);
        assert_eq!(opts.max, (1280, 720));
        let opts = parse("--parent-pid 1 --source screen --monitor-at 0:0 --pipe p --fps 60 --max-bitrate 10000 --max-size 2560x1440")
            .unwrap();
        assert_eq!(
            (opts.fps, opts.bitrate, opts.max),
            (60, 10_000_000, (2560, 1440))
        );
        for bad in [
            "--source screen",
            "--pipe p",
            "--pipe ../x --source screen",
            "--pipe p --source file",
            "--pipe p --source camera --fps 0",
            "--pipe p --source screen --monitor-at 0:0 --fps 121",
            "--pipe p --source screen --monitor-at 0:0 --max-bitrate 20001",
            "--pipe p --source window --monitor-at 0:0",
            "--pipe p --source camera --monitor-at 0:0",
            "--pipe p --source screen --monitor-at 0",
            "--pipe p --source screen --monitor-at a:b",
            "--pipe p --source screen --monitor-at 0:0 --monitor-at 1:1",
            "--pipe p --source screen --monitor-at 0:0 --max-size 4000x2000",
            "--pipe p --source screen --monitor-at 0:0 --max-size 1x720",
            "--pipe p --source screen --monitor-at 0:0 --max-size 1280",
            "--pipe p --source camera --max-size 1920x1080",
            "--pipe p --source camera --fps 60",
            "--pipe p --source camera --fps",
        ] {
            assert!(parse(&format!("--parent-pid 1 {bad}")).is_err(), "{bad}");
        }
    }

    #[test]
    fn chosen_monitor_and_high_frame_rates() {
        let opts = parse(
            "--parent-pid 1 --source screen --pipe p --fps 120 --max-bitrate 20000 \
             --max-size 2560x1440 --monitor-at -1920:540",
        )
        .unwrap();
        assert_eq!(opts.picked, Some(Picked::Monitor(-1920, 540)));
        assert_eq!((opts.fps, opts.bitrate), (120, 20_000_000));
        let opts =
            parse("--parent-pid 1 --source screen --monitor-at 0:0 --pipe p --fps 90").unwrap();
        assert_eq!(opts.fps, 90);
    }

    #[test]
    fn camera_is_chosen_by_number() {
        let camera = "--parent-pid 1 --pipe p --source camera";
        assert_eq!(parse(camera).unwrap().camera, 0);
        let chosen = parse(&format!("{camera} --camera-id 18446744073709551615"));
        assert_eq!(chosen.unwrap().camera, u64::MAX);
        assert!(parse(&format!("{camera} --camera-id -1")).is_err());
        let screen = "--parent-pid 1 --pipe p --source screen --monitor-at 0:0 --camera-id 1";
        assert!(parse(screen).is_err());
    }

    /// La vista previa sale en espejo, a su tamaño y no en cada imagen.
    #[test]
    fn preview_is_small_mirrored_and_paced() {
        let (w, h) = (1280usize, 720usize);
        let mut data = vec![16u8; w * h];
        for row in data.chunks_exact_mut(w) {
            row[..w / 2].fill(235);
        }
        data.resize(w * h * 3 / 2, 128);
        let image = Image {
            width: w,
            height: h,
            data,
            native: None,
        };
        let mut preview = Preview::default();
        let now = Instant::now();
        let wire = preview.take(&image, now).unwrap();
        let frame = ipc::Frame::decode(&wire).unwrap();
        assert_eq!(frame.flags, ipc::PREVIEW);
        let last = ipc::PREVIEW_SIZE.0 as usize * 3 - 3;
        assert!(frame.data[0] < 10 && frame.data[last] > 245);
        let mut desktop = Preview {
            desktop: true,
            ..Preview::default()
        };
        let wire = desktop.take(&image, now).unwrap();
        let frame = ipc::Frame::decode(&wire).unwrap();
        assert_eq!(frame.ts, 1);
        assert!(frame.data[0] > 245 && frame.data[last] < 10);
        assert!(
            preview
                .take(&image, now + Duration::from_millis(33))
                .is_none()
        );
        assert!(
            preview
                .take(&image, now + Duration::from_millis(100))
                .is_some()
        );
    }

    #[test]
    fn rate_reports_each_window() {
        let t0 = Instant::now();
        let mut rate = Rate::new(t0);
        let step = Duration::from_millis(10);
        let mut reports = Vec::new();
        for i in 1..=1000u32 {
            if let Some(fps) = rate.frame(t0 + step * i) {
                reports.push(fps);
            }
        }
        assert_eq!(reports.len(), 2);
        assert!(
            reports.iter().all(|f| (f - 100.0).abs() < 0.5),
            "{reports:?}"
        );
    }

    #[test]
    fn invalid_os_argument_is_an_error() {
        use std::os::windows::ffi::OsStringExt;
        let bad = OsString::from_wide(&[0xd800]);
        assert!(Options::parse([bad.clone()].into_iter()).is_err());
        assert!(Options::parse([OsString::from("--pipe"), bad].into_iter()).is_err());
    }

    #[test]
    fn source_must_be_named_in_production() {
        let screen = "--pipe a --source screen --parent-pid 42";
        assert!(parse(screen).is_err());
        assert!(parse(&format!("{screen} --monitor-at 0:0")).is_ok());
        let window = "--pipe a --source window --parent-pid 42";
        assert!(parse(window).is_err());
        let opts = parse(&format!("{window} --window-id 65800:77")).unwrap();
        assert_eq!(opts.picked, Some(Picked::Window(65_800, 77)));
        for bad in [
            "--window-id 1",
            "--window-id 1:-2",
            "--window-id a:1",
            "--monitor-at 0:0",
            "--window-id 1:1 --monitor-at 0:0",
        ] {
            assert!(parse(&format!("{window} {bad}")).is_err(), "{bad}");
        }
        assert!(!opts.audio);
        let on = format!("{window} --window-id 1:1 --audio on");
        assert!(parse(&on).unwrap().audio);
        assert!(parse("--pipe p --source camera --parent-pid 1 --audio on").is_err());
        assert!(parse(&format!("{on} --audio off")).is_err());
        assert!(parse(&format!("{screen} --test-no-picker")).is_err());
        assert!(parse("--pipe p --source screen --monitor-at 0:0").is_err());
        assert!(parse("--pipe p --source screen --parent-pid 0 --monitor-at 0:0").is_err());
    }

    #[cfg(feature = "openh264")]
    #[test]
    fn resume_static_screen_starts_with_idr() -> Result<()> {
        let _media = mf::Media::start()?;
        let opts = parse("--pipe a --source screen --monitor-at 0:0 --parent-pid 1")?;
        let (tx, rx) = mpsc::channel();
        use openh264::formats::YUVSource;
        let latest = Latest::default();
        let output = latest.clone();
        let ctl = std::sync::Arc::new(Control::default());
        let publish = move |y| {
            let mut nv12 = vec![128; 640 * 360 * 3 / 2];
            nv12[..640 * 360].fill(y);
            latest.publish(640, 360, &mut nv12).unwrap();
        };
        publish(128);
        let mut decoder = openh264::decoder::Decoder::new()?;
        let mut results = Vec::new();
        let mut resume = None;
        let mut producer = Some(publish);
        stream(&opts, &ctl, rx, output, |wire| {
            let frame = ipc::Frame::decode(&wire)?;
            if frame.flags == ipc::END {
                return Ok(());
            }
            let luma = decoder
                .decode(frame.data)?
                .ok_or("sin imagen decodificada")?
                .y()[0];
            results.push((frame.flags, frame.ts, luma));
            if results.len() == 1 {
                ctl.command(ipc::Command::TogglePause);
                let state = ctl.clone();
                let events = tx.clone();
                let publish = producer.take().unwrap();
                resume = Some(thread::spawn(move || {
                    // Solo hay un cambio de imagen durante la pausa.
                    publish(180);
                    thread::sleep(Duration::from_millis(200));
                    state.command(ipc::Command::TogglePause);
                    thread::sleep(Duration::from_millis(600));
                    let _ = events.send(Event::Closed);
                }));
            }
            Ok(())
        })?;
        resume.unwrap().join().unwrap();
        assert!(results.len() >= 2, "la pantalla estática no se reanudó");
        assert_eq!(results[1].0, ipc::KEYFRAME);
        assert!(
            results[1].2.abs_diff(180) < 5,
            "la imagen reanudada es antigua"
        );
        assert!(
            results[1].1 >= 15_000,
            "se envió una muestra previa a la pausa"
        );
        Ok(())
    }
}
