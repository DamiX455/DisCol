//! Sesión de voz v8 sin red. El llamador programa latidos y reintentos,
//! respetando [`VoiceSession::retry_at`] antes de abrir el WebSocket.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::hash::{BuildHasher, RandomState};
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use zeroize::Zeroizing;

use crate::protocol::{self, DaveEvent, Event, VideoLimits, VideoMode, VideoSsrc};

const AES: &str = "aead_aes256_gcm_rtpsize";
const XCHACHA: &str = "aead_xchacha20_poly1305_rtpsize";
const MAX_VIDEO_USERS: usize = 25;
const MAX_RETRIES: u8 = 5;
const REFILL_SECONDS: u64 = 10 * 60;

#[derive(Debug, Default)]
struct RetryState {
    attempts: u8,
    retry_at: Option<Instant>,
    stable_since: Option<Instant>,
}

/// Uno por llamada o sesión Go Live. Compartirlo entre todas sus conexiones
/// con [`VoiceSession::with_retry_budget`], incluso tras una nueva descripción.
/// Hasta cinco intentos. Cada diez minutos de servicio continuo desde el
/// op 4 u op 9 aceptado se recupera uno, al reservar el siguiente intento.
#[derive(Debug, Clone, Default)]
pub struct RetryBudget(Arc<Mutex<RetryState>>);

impl RetryBudget {
    /// Fecha mínima para abrir el siguiente socket. No bloquear el hilo de red.
    pub fn retry_at(&self) -> Option<Instant> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).retry_at
    }

    /// Para fallos externos (p. ej. apertura del socket o Reconnect desde
    /// E2ee). Los reintentos emitidos por VoiceSession ya están contabilizados.
    /// None indica que hay que abandonar la sesión.
    pub fn schedule_reconnect(&self, now: Instant) -> Option<Instant> {
        self.reserve(now, false)
    }

    // Solo op 4 aceptado u op 9 al reanudar. No acreditar el tiempo sin conexión.
    fn connected(&self, now: Instant) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.stable_since.get_or_insert(now);
    }

    fn reserve(&self, now: Instant, resume: bool) -> Option<Instant> {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(since) = state.stable_since.take() {
            let elapsed = now.saturating_duration_since(since).as_secs();
            let earned = (elapsed / REFILL_SECONDS).min(u64::from(MAX_RETRIES));
            state.attempts = state.attempts.saturating_sub(earned as u8);
        }
        if state.attempts >= MAX_RETRIES {
            return None;
        }
        // Solo el primer Resume es inmediato. Dispersar el resto ±20 % con
        // una semilla local por reserva para no sincronizar a todos los clientes.
        let delay = if resume && state.attempts == 0 {
            Duration::ZERO
        } else {
            let millis = 800 + RandomState::new().hash_one(now) % 401;
            Duration::from_millis(millis << state.attempts)
        };
        let start = state.retry_at.map_or(now, |at| now.max(at));
        let at = start.checked_add(delay)?;
        state.attempts += 1;
        state.retry_at = Some(at);
        Some(at)
    }
}

#[derive(PartialEq, Eq)]
pub enum VoiceAction {
    SendText(String),
    SendBinary(Vec<u8>),
    Ready {
        ssrc: u32,
        ip: IpAddr,
        port: u16,
        modes: Vec<String>,
        video: Option<VideoSsrc>,
    },
    SessionDescription {
        mode: String,
        /// Se borra al soltarla, incluso si la sesión descarta la descripción.
        secret_key: Zeroizing<[u8; 32]>,
        dave_version: u16,
        video_codec: Option<String>,
        keyframe_interval: Option<u32>,
    },
    SessionUpdate {
        video_codec: Option<String>,
        keyframe_interval: Option<u32>,
    },
    Video {
        user: u64,
        /// El SSRC de su sonido, si lo trae.
        audio: Option<u32>,
        streams: Vec<VideoSsrc>,
    },
    Speaking {
        user: u64,
        ssrc: u32,
    },
    ClientDisconnect {
        user: u64,
    },
    Dave(DaveEvent),
    /// Esta sesión queda detenida. Discord no envía un `VOICE_SERVER_UPDATE` nuevo
    /// por su cuenta: el llamador debe reenviar op 4 (Voice State Update) por el
    /// gateway principal, esperar `VOICE_STATE_UPDATE` + `VOICE_SERVER_UPDATE` y
    /// crear otra [`VoiceSession`] con el mismo [`RetryBudget`] tras la espera.
    Reconnect,
    /// Esperar hasta [`VoiceSession::retry_at`] y abrir otro WebSocket con la
    /// misma sesión. El próximo Hello enviará op 7.
    Resume,
    /// Descartar la sesión sin reintentar.
    Fatal(VoiceFatal),
}

// No imprimir las tramas salientes, las claves de transporte ni el material MLS.
impl fmt::Debug for VoiceAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SendText(s) => write!(f, "SendText(<{} bytes>)", s.len()),
            Self::SendBinary(b) => write!(f, "SendBinary(<{} bytes>)", b.len()),
            Self::Ready { ssrc, ip, port, .. } => f
                .debug_struct("Ready")
                .field("ssrc", ssrc)
                .field("ip", ip)
                .field("port", port)
                .finish_non_exhaustive(),
            Self::SessionDescription { dave_version, .. } => f
                .debug_struct("SessionDescription")
                .field("dave_version", dave_version)
                .finish_non_exhaustive(),
            Self::SessionUpdate { .. } => f.write_str("SessionUpdate"),
            Self::Video { user, streams, .. } => f
                .debug_struct("Video")
                .field("user", user)
                .field("streams", streams)
                .finish(),
            Self::Speaking { user, ssrc } => f
                .debug_struct("Speaking")
                .field("user", user)
                .field("ssrc", ssrc)
                .finish(),
            Self::ClientDisconnect { user } => f
                .debug_struct("ClientDisconnect")
                .field("user", user)
                .finish(),
            Self::Dave(event) => f.debug_tuple("Dave").field(event).finish(),
            Self::Reconnect => f.write_str("Reconnect"),
            Self::Resume => f.write_str("Resume"),
            Self::Fatal(reason) => f.debug_tuple("Fatal").field(reason).finish(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceFatal {
    Authentication,
    UnknownProtocol,
    Disconnected,
    UnknownEncryptionMode,
    DaveRequired,
    UnsupportedDaveVersion,
    BadRequest,
    RateLimited,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidEndpoint;

impl fmt::Display for InvalidEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("endpoint de voz no permitido")
    }
}

impl std::error::Error for InvalidEndpoint {}

/// Ruta que Discord añade al endpoint desde 2026 (`host:443/123456789012345678`):
/// segmentos no vacíos de ASCII alfanumérico, `-` o `_`. Nada de `.`, `%`,
/// `?`, `#` ni `@`, así que no puede salir del servidor ni del recurso.
const MAX_ENDPOINT_PATH: usize = 128;

fn valid_path(path: &str) -> bool {
    path.len() <= MAX_ENDPOINT_PATH
        && path.split('/').all(|segment| {
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
}

/// Etiquetas DNS ASCII con un puerto decimal opcional y, como manda ahora
/// Discord, una ruta opcional ([`valid_path`]). Nunca se acepta un esquema,
/// credenciales, consulta ni fragmento.
fn valid_endpoint(endpoint: &str) -> bool {
    match endpoint.split_once('/') {
        Some((authority, path)) => valid_path(path) && valid_authority(authority),
        None => valid_authority(endpoint),
    }
}

fn valid_authority(endpoint: &str) -> bool {
    if endpoint.len() > 253 + 1 + 5 {
        return false;
    }
    let host = match endpoint.split_once(':') {
        Some((host, port)) => {
            if port.len() > 5
                || !port.bytes().all(|b| b.is_ascii_digit())
                || port.parse::<std::num::NonZeroU16>().is_err()
            {
                return false;
            }
            host
        }
        None => endpoint,
    };
    host.len() <= 253
        && host.to_ascii_lowercase().ends_with(".discord.media")
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

/// `host[:port]` → `wss://host[:port]/?v=8`; con ruta, `wss://host:port/ruta?v=8`.
fn voice_url(endpoint: &str) -> String {
    if endpoint.contains('/') {
        format!("wss://{endpoint}?v=8")
    } else {
        format!("wss://{endpoint}/?v=8")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Identifying,
    Active,
    Resuming,
    Stopped,
}

#[derive(Clone, Copy)]
enum UdpMode {
    Unavailable,
    Offered(&'static str),
    Selected(&'static str),
    Installed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoSource {
    pub user: u64,
    pub stream: VideoSsrc,
    /// Puesto entre las capas de la persona: 0 es la mejor.
    pub rank: u8,
}

pub struct VoiceSession {
    offered: u8,
    server_id: u64,
    user_id: u64,
    session_id: Zeroizing<String>,
    token: Zeroizing<String>,
    url: String,
    phase: Phase,
    retries: RetryBudget,
    seq: Option<u64>,
    heartbeat_interval: Option<Duration>,
    awaiting_ack: Option<u64>,
    udp_mode: UdpMode,
    video_mode: VideoMode,
    /// Lo que anuncia el op 12 para nuestro flujo (ver `set_video_limits`).
    video_limits: std::cell::Cell<VideoLimits>,
    audio_ssrc: Option<u32>,
    local_video: Option<VideoSsrc>,
    video_codec: Option<String>,
    sources: HashMap<u32, VideoSource>,
    source_order: VecDeque<u64>,
    discovery: crate::udp::Discovery,
}

impl fmt::Debug for VoiceSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VoiceSession")
            .field("phase", &self.phase)
            .field("seq", &self.seq)
            .field("heartbeat_interval", &self.heartbeat_interval)
            .finish_non_exhaustive()
    }
}

impl VoiceSession {
    pub fn new(
        server_id: u64,
        user_id: u64,
        session_id: Zeroizing<String>,
        token: Zeroizing<String>,
        endpoint: &str,
    ) -> Result<Self, InvalidEndpoint> {
        if !valid_endpoint(endpoint) {
            return Err(InvalidEndpoint);
        }
        Ok(Self {
            server_id,
            user_id,
            session_id,
            token,
            url: voice_url(endpoint),
            phase: Phase::Identifying,
            retries: RetryBudget::default(),
            seq: None,
            heartbeat_interval: None,
            awaiting_ack: None,
            udp_mode: UdpMode::Unavailable,
            video_mode: VideoMode::Camera,
            video_limits: std::cell::Cell::new(VideoLimits::default()),
            audio_ssrc: None,
            local_video: None,
            offered: 0,
            video_codec: None,
            sources: HashMap::new(),
            source_order: VecDeque::new(),
            discovery: crate::udp::Discovery::Public,
        })
    }

    /// Asociar al construir cada conexión de la misma sesión lógica.
    pub fn with_retry_budget(mut self, budget: RetryBudget) -> Self {
        self.retries = budget;
        self
    }

    /// Consultar tras Resume o Reconnect antes de abrir otro socket. Los
    /// mensajes prematuros, incluido Hello, se descartan sin almacenarlos.
    pub fn retry_at(&self) -> Option<Instant> {
        self.retries.retry_at()
    }

    /// Configurar antes de Hello. Para Go Live se crea otra sesión con Screen o Watch.
    pub fn with_video_mode(mut self, mode: VideoMode) -> Self {
        self.video_mode = mode;
        self
    }

    pub fn offer_encoders(&mut self, mask: u8) {
        self.offered = mask & 3;
    }
    pub fn encoder(&self) -> Option<crate::video_rtp::Codec> {
        crate::video_rtp::Codec::negotiated(self.video_codec(), self.offered)
    }
    pub fn video_codec(&self) -> Option<&str> {
        self.video_codec.as_deref()
    }

    /// Op 12. Encender requiere los SSRC que asignó Ready.
    pub fn set_video(&self, active: bool) -> Option<VoiceAction> {
        if self.phase != Phase::Active {
            return None;
        }
        let stream = if active {
            if self.video_mode == VideoMode::Watch || self.encoder().is_none() {
                return None;
            }
            Some((self.video_mode, self.local_video?))
        } else {
            None
        };
        Some(protocol::video(
            self.audio_ssrc?,
            stream,
            self.video_limits.get(),
        ))
    }

    /// Resolución, fps y bitrate máximos del flujo que enviamos (Go Live a
    /// 1080p60 o 2K60, por ejemplo). Vale para los próximos op 12.
    pub fn set_video_limits(&self, limits: VideoLimits) {
        self.video_limits.set(limits);
    }

    /// El SSRC de vídeo que nos asignó Ready, para emitir.
    pub fn local_video(&self) -> Option<VideoSsrc> {
        self.local_video
    }

    /// La mejor capa de vídeo de un usuario (activa y de más calidad).
    pub fn video_of(&self, user: u64) -> Option<VideoSsrc> {
        self.sources
            .values()
            .filter(|src| src.user == user)
            .min_by_key(|src| (src.rank, src.stream.ssrc))
            .map(|src| src.stream)
    }

    /// Admite tanto el SSRC primario como el de retransmisión.
    pub fn video_source(&self, ssrc: u32) -> Option<VideoSource> {
        self.sources.get(&ssrc).copied()
    }

    /// Pedir una capa, que se ve con `pixels` píxeles, o silenciarlas todas.
    /// Volver a enviar al cambiar la tabla o el tamaño.
    pub fn focus_video(&self, focus: Option<u32>, pixels: u32) -> VoiceAction {
        let primaries = self
            .sources
            .iter()
            .filter_map(|(&id, source)| (id == source.stream.ssrc).then_some(id));
        protocol::media_sink_wants(primaries, focus, pixels)
    }

    fn replace_sources(&mut self, user: u64, streams: &[VideoSsrc]) {
        self.sources.retain(|_, src| src.user != user);
        if streams.is_empty() {
            self.source_order.retain(|&id| id != user);
            return;
        }
        for (rank, &stream) in streams.iter().enumerate() {
            let rank = rank as u8;
            // Si el servidor reutiliza un SSRC, retirar también su pareja antigua.
            let ids = [Some(stream.ssrc), stream.rtx_ssrc];
            for id in ids.into_iter().flatten() {
                if let Some(old) = self.sources.remove(&id) {
                    self.sources.remove(&old.stream.ssrc);
                    if let Some(rtx) = old.stream.rtx_ssrc {
                        self.sources.remove(&rtx);
                    }
                    if old.user != user && !self.sources.values().any(|src| src.user == old.user) {
                        self.source_order.retain(|&id| id != old.user);
                    }
                }
            }
            for id in ids.into_iter().flatten() {
                self.sources.insert(id, VideoSource { user, stream, rank });
            }
        }
        // Hasta tres capas con sus RTX por participante. Repetir op 12
        // no renueva la antigüedad ni duplica entradas en la cola.
        if !self.source_order.contains(&user) {
            if self.source_order.len() == MAX_VIDEO_USERS
                && let Some(oldest) = self.source_order.pop_front()
            {
                self.sources.retain(|_, src| src.user != oldest);
            }
            self.source_order.push_back(user);
        }
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn heartbeat_interval(&self) -> Option<Duration> {
        self.heartbeat_interval
    }

    pub fn on_text(&mut self, text: &str) -> Vec<VoiceAction> {
        self.on_text_at(text, Instant::now())
    }

    /// Variante con reloj monotónico del llamador.
    pub fn on_text_at(&mut self, text: &str, now: Instant) -> Vec<VoiceAction> {
        if self.phase == Phase::Stopped {
            return Vec::new();
        }
        if self.heartbeat_interval.is_none() && self.retry_at().is_some_and(|at| now < at) {
            return Vec::new();
        }
        let Some((seq, event)) = protocol::parse_text(text) else {
            return Vec::new();
        };
        // El contador da la vuelta. Importa el último valor, aunque sea menor.
        self.seq = seq.or(self.seq);
        match event {
            Event::Hello(interval) if self.heartbeat_interval.is_none() => {
                self.heartbeat_interval = Some(interval);
                if self.phase == Phase::Resuming {
                    return vec![protocol::resume(
                        self.server_id,
                        &self.session_id,
                        &self.token,
                        self.seq,
                    )];
                }
                return vec![protocol::identify(
                    self.server_id,
                    self.user_id,
                    &self.session_id,
                    &self.token,
                    self.video_mode,
                )];
            }
            Event::HeartbeatAck(t) if self.awaiting_ack == Some(t) => self.awaiting_ack = None,
            Event::Resumed
                if self.phase == Phase::Resuming && self.heartbeat_interval.is_some() =>
            {
                self.phase = Phase::Active;
                self.retries.connected(now);
            }
            Event::Action(action) => return self.dispatch(action, now),
            _ => {}
        }
        Vec::new()
    }

    fn dispatch(&mut self, mut action: VoiceAction, now: Instant) -> Vec<VoiceAction> {
        if let VoiceAction::Ready { ip, port, .. } = &mut action {
            if let Some(public) = self.discovery.destination(*ip, *port) {
                *ip = public;
            } else {
                action = VoiceAction::Fatal(VoiceFatal::BadRequest);
            }
        }
        match &action {
            VoiceAction::Ready {
                ssrc, modes, video, ..
            } => {
                if self.phase != Phase::Identifying {
                    return Vec::new();
                }
                self.phase = Phase::Active;
                self.udp_mode = [AES, XCHACHA]
                    .into_iter()
                    .find(|mode| modes.iter().any(|offered| offered == mode))
                    .map_or(UdpMode::Unavailable, UdpMode::Offered);
                self.audio_ssrc = Some(*ssrc);
                self.local_video = *video;
                // Debe salir antes de que el llamador inicie el descubrimiento UDP.
                return vec![protocol::video(*ssrc, None, VideoLimits::default()), action];
            }
            VoiceAction::SessionDescription {
                mode, video_codec, ..
            } => {
                let UdpMode::Selected(selected) = self.udp_mode else {
                    return Vec::new();
                };
                if mode != selected {
                    return Vec::new();
                }
                // El transporte y su contador sobreviven a Resume. Otra
                // descripción, incluso con una clave distinta, no los sustituye.
                self.udp_mode = UdpMode::Installed;
                self.video_codec.clone_from(video_codec);
                self.retries.connected(now);
            }
            VoiceAction::SessionUpdate {
                video_codec: Some(codec),
                ..
            } => {
                self.video_codec = Some(codec.clone());
            }
            VoiceAction::Video { user, streams, .. } => {
                self.replace_sources(*user, streams);
            }
            VoiceAction::ClientDisconnect { user } => self.replace_sources(*user, &[]),
            VoiceAction::Resume => self.end_connection(Phase::Resuming),
            VoiceAction::Reconnect | VoiceAction::Fatal(_) => self.end_connection(Phase::Stopped),
            _ => {}
        }
        vec![action]
    }

    fn end_connection(&mut self, next_phase: Phase) {
        self.phase = next_phase;
        self.heartbeat_interval = None;
        self.awaiting_ack = None;
    }

    pub fn on_binary(&mut self, bytes: &[u8]) -> Vec<VoiceAction> {
        if self.phase == Phase::Stopped || self.heartbeat_interval.is_none() {
            return Vec::new();
        }
        let Some((seq, event)) = protocol::parse_binary(bytes) else {
            return Vec::new();
        };
        self.seq = Some(u64::from(seq));
        event.into_iter().map(VoiceAction::Dave).collect()
    }

    /// Excepción explícita y local a esta sesión para el servidor falso.
    /// Las dependencias de un test de integración no reciben cfg(test).
    #[cfg(any(
        test,
        feature = "test-server-release",
        all(feature = "test-server", debug_assertions)
    ))]
    pub fn with_test_server(mut self) -> Self {
        self.discovery = crate::udp::Discovery::FakeServer;
        self
    }

    /// Valida nuestra dirección externa y su puerto, como Select Protocol.
    pub fn parse_ip_discovery(&self, packet: &[u8]) -> Option<(IpAddr, u16)> {
        crate::udp::parse_reply(packet, self.discovery)
    }

    /// Después del descubrimiento UDP. Solo se envía una vez por sesión,
    /// incluso cuando se reanuda la conexión.
    pub fn select_protocol(&mut self, address: IpAddr, port: u16) -> Option<VoiceAction> {
        let address = self.discovery.address(address, port)?;
        if self.phase != Phase::Active {
            return None;
        }
        let UdpMode::Offered(mode) = self.udp_mode else {
            return None;
        };
        self.udp_mode = UdpMode::Selected(mode);
        Some(protocol::select_protocol(address, port, mode, self.offered))
    }

    /// El llamador entrega un nonce distinto por latido y cancela el temporizador al cerrar.
    pub fn on_heartbeat_due(&mut self, t: u64) -> Vec<VoiceAction> {
        if self.heartbeat_interval.is_none() {
            return Vec::new();
        }
        if self.awaiting_ack.is_some() {
            return self.on_close(None);
        }
        self.awaiting_ack = Some(t);
        vec![protocol::heartbeat(t, self.seq)]
    }

    /// Tras la espera y el envío de op 7, el llamador programa un plazo para
    /// op 9. Un ACK de latido solo confirma que sigue abierto el socket.
    pub fn on_resume_timeout(&mut self) -> Vec<VoiceAction> {
        if self.phase == Phase::Resuming {
            return self.on_close(None);
        }
        Vec::new()
    }

    /// Cierre remoto o pérdida de transporte. Un nuevo cierre antes de op 9
    /// agota el intento de reanudación y obliga a iniciar otra sesión.
    pub fn on_close(&mut self, code: Option<u16>) -> Vec<VoiceAction> {
        self.on_close_at(code, Instant::now())
    }

    /// Variante con reloj monotónico del llamador.
    pub fn on_close_at(&mut self, code: Option<u16>, now: Instant) -> Vec<VoiceAction> {
        if self.phase == Phase::Stopped {
            return Vec::new();
        }
        // https://docs.discord.com/developers/topics/opcodes-and-status-codes#voice-close-event-codes
        let action = match code {
            Some(4004) => VoiceAction::Fatal(VoiceFatal::Authentication),
            Some(4012) => VoiceAction::Fatal(VoiceFatal::UnknownProtocol),
            Some(4014 | 4022) => VoiceAction::Fatal(VoiceFatal::Disconnected),
            Some(4016) => VoiceAction::Fatal(VoiceFatal::UnknownEncryptionMode),
            Some(4017) => VoiceAction::Fatal(VoiceFatal::DaveRequired),
            Some(4020) => VoiceAction::Fatal(VoiceFatal::BadRequest),
            Some(4021) => VoiceAction::Fatal(VoiceFatal::RateLimited),
            // 4015 (caída del servidor) y pérdidas de transporte.
            None | Some(0..=3999 | 4015) if self.phase == Phase::Active => VoiceAction::Resume,
            _ => VoiceAction::Reconnect,
        };
        if matches!(action, VoiceAction::Resume | VoiceAction::Reconnect)
            && self
                .retries
                .reserve(now, action == VoiceAction::Resume)
                .is_none()
        {
            return self.dispatch(VoiceAction::Fatal(VoiceFatal::RateLimited), now);
        }
        self.dispatch(action, now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_opted_in_fake_session_can_discover_loopback() {
        let session = || {
            VoiceSession::new(
                17,
                42,
                "sid".to_owned().into(),
                "token".to_owned().into(),
                "test.discord.media",
            )
            .unwrap()
        };
        let mut normal = session();
        let mut fake = session().with_test_server();
        let local = r#"{"op":2,"d":{"ssrc":123,"ip":"127.0.0.1","port":5010,
            "modes":["aead_aes256_gcm_rtpsize"]}}"#;
        let mut packet = crate::ip_discovery_request(123);
        packet[1] = 2;
        packet[8..17].copy_from_slice(b"127.0.0.1");
        packet[72..].copy_from_slice(&5010u16.to_be_bytes());
        for s in [&mut normal, &mut fake] {
            s.on_text(r#"{"op":8,"d":{"heartbeat_interval":13750}}"#);
        }
        assert_eq!(
            normal.on_text(local),
            [VoiceAction::Fatal(VoiceFatal::BadRequest)]
        );
        assert!(normal.parse_ip_discovery(&packet).is_none());
        assert!(crate::parse_ip_discovery(&packet).is_none());
        assert!(matches!(
            fake.on_text(local).last(),
            Some(VoiceAction::Ready { .. })
        ));
        let (address, port) = fake.parse_ip_discovery(&packet).unwrap();
        assert!(fake.select_protocol(address, port).is_some());
    }
}
