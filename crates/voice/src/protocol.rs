//! Formato de las tramas de voz v8. MLS queda opaco hasta la capa E2EE.

use std::fmt;
use std::net::IpAddr;
use std::time::Duration;

use serde::{Deserialize, Deserializer, de};
use serde_json::{Value, json, value::RawValue};
use zeroize::Zeroizing;

use crate::gateway::{VoiceAction, VoiceFatal};
use crate::rtp::{H264, OPUS, RTX};

const MAX_MESSAGE: usize = 1024 * 1024;
const MAX_VIDEO_LAYERS: usize = 3;
const DAVE_VERSION: u16 = davey::DAVE_PROTOCOL_VERSION;
pub(crate) const MAX_IDENTITIES: usize = 256;

pub(crate) fn invalid_dave_version(version: u64) -> Option<VoiceFatal> {
    match version {
        0 => Some(VoiceFatal::DaveRequired),
        v if v == u64::from(DAVE_VERSION) => None,
        _ => Some(VoiceFatal::UnsupportedDaveVersion),
    }
}

// Limitar antes de reservar el vector completo. El límite de bytes de la
// trama permite muchas más identidades o capas pequeñas de las necesarias.
struct Bounded<T, const N: usize>(Vec<T>);

impl<'de, T: Deserialize<'de>, const N: usize> Deserialize<'de> for Bounded<T, N> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct List<T, const N: usize>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>, const N: usize> de::Visitor<'de> for List<T, N> {
            type Value = Bounded<T, N>;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                write!(f, "una lista de hasta {N} entradas")
            }

            fn visit_seq<S: de::SeqAccess<'de>>(self, mut seq: S) -> Result<Self::Value, S::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = seq.next_element()? {
                    if entries.len() == N {
                        return Err(de::Error::invalid_length(N + 1, &self));
                    }
                    entries.push(entry);
                }
                Ok(Bounded(entries))
            }
        }
        d.deserialize_seq(List::<T, N>(std::marker::PhantomData))
    }
}

/// La voz normal reserva una capa de cámara. Go Live usa otra sesión v8.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoMode {
    Camera,
    Screen,
    Watch,
}

impl VideoMode {
    fn kind(self) -> Option<&'static str> {
        match self {
            Self::Camera => Some("video"),
            Self::Screen => Some("screen"),
            Self::Watch => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoSsrc {
    pub ssrc: u32,
    pub rtx_ssrc: Option<u32>,
}

impl VideoSsrc {
    fn new(ssrc: u32, rtx: Option<u32>) -> Option<Self> {
        (ssrc != 0).then(|| Self {
            ssrc,
            rtx_ssrc: rtx
                .or_else(|| ssrc.checked_add(1))
                .filter(|&r| r != 0 && r != ssrc),
        })
    }
}

#[derive(Deserialize)]
struct Layer {
    ssrc: u32,
    rtx_ssrc: Option<u32>,
    active: Option<bool>,
    /// Calidad de la capa simulcast: 100 la completa, 50 la reducida.
    quality: Option<f64>,
}

#[derive(Deserialize)]
struct Video {
    user_id: Snowflake,
    audio_ssrc: Option<u32>,
    video_ssrc: Option<u32>,
    rtx_ssrc: Option<u32>,
    streams: Option<Bounded<Layer, 64>>,
}

#[derive(Deserialize)]
struct SessionUpdate {
    video_codec: Option<String>,
    keyframe_interval: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProposalOperation {
    Append,
    Revoke,
}

/// Mensajes para la capa E2EE. El op 11 aporta miembros reconocidos, sin SSRC.
#[derive(PartialEq, Eq)]
pub enum DaveEvent {
    ClientsConnect {
        user_ids: Vec<u64>,
    },
    PrepareTransition {
        transition_id: u16,
        protocol_version: u16,
    },
    ExecuteTransition {
        transition_id: u16,
    },
    PrepareEpoch {
        epoch: u64,
        protocol_version: u16,
    },
    ExternalSender(Vec<u8>),
    Proposals {
        operation: ProposalOperation,
        proposals: Vec<u8>,
    },
    AnnounceCommit {
        transition_id: u16,
        commit: Vec<u8>,
    },
    Welcome {
        transition_id: u16,
        welcome: Vec<u8>,
    },
}

impl fmt::Debug for DaveEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ClientsConnect { .. } => "ClientsConnect",
            Self::PrepareTransition { .. } => "PrepareTransition",
            Self::ExecuteTransition { .. } => "ExecuteTransition",
            Self::PrepareEpoch { .. } => "PrepareEpoch",
            Self::ExternalSender(_) => "ExternalSender",
            Self::Proposals { .. } => "Proposals",
            Self::AnnounceCommit { .. } => "AnnounceCommit",
            Self::Welcome { .. } => "Welcome",
        })
    }
}

pub(crate) enum Event {
    Hello(Duration),
    HeartbeatAck(u64),
    Resumed,
    Action(VoiceAction),
    Ignored,
}

#[derive(Deserialize)]
struct Frame<'a> {
    op: u64,
    seq: Option<u64>,
    #[serde(borrow)]
    d: Option<&'a RawValue>,
}

impl<'a> Frame<'a> {
    fn data<T: Deserialize<'a>>(&self) -> Option<T> {
        let raw = self.d?.get();
        if !raw.starts_with('{') {
            return None;
        }
        serde_json::from_str(raw).ok()
    }
}

#[derive(Deserialize)]
struct Hello {
    heartbeat_interval: f64,
}

#[derive(Deserialize)]
struct HeartbeatAck {
    t: u64,
}

#[derive(Deserialize)]
struct Ready {
    ssrc: u32,
    ip: IpAddr,
    port: std::num::NonZeroU16,
    modes: Bounded<String, 64>,
    streams: Option<Bounded<Layer, 64>>,
}

#[derive(Deserialize)]
struct Description {
    mode: String,
    #[serde(deserialize_with = "deserialize_secret_key")]
    secret_key: Zeroizing<[u8; 32]>,
    dave_protocol_version: Option<u64>,
    video_codec: Option<String>,
    keyframe_interval: Option<u32>,
}

fn deserialize_secret_key<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<Zeroizing<[u8; 32]>, D::Error> {
    // También se borra una clave parcial si falla la deserialización.
    let mut key = Zeroizing::new([0; 32]);
    Deserialize::deserialize_in_place(d, &mut *key)?;
    Ok(key)
}

// Discord envía los snowflakes como cadenas decimales o como enteros.
struct Snowflake(u64);

impl<'de> Deserialize<'de> for Snowflake {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Id;
        impl de::Visitor<'_> for Id {
            type Value = Snowflake;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("snowflake decimal")
            }

            fn visit_u64<E>(self, id: u64) -> Result<Self::Value, E> {
                Ok(Snowflake(id))
            }

            fn visit_str<E: de::Error>(self, s: &str) -> Result<Self::Value, E> {
                s.parse().map(Snowflake).map_err(E::custom)
            }
        }
        d.deserialize_any(Id)
    }
}

#[derive(Deserialize)]
struct Speaking {
    user_id: Snowflake,
    ssrc: u32,
}

#[derive(Deserialize)]
struct ClientsConnect {
    user_ids: Bounded<Snowflake, MAX_IDENTITIES>,
}

#[derive(Deserialize)]
struct ClientDisconnect {
    user_id: Snowflake,
}

#[derive(Deserialize)]
struct PrepareTransition {
    transition_id: u16,
    protocol_version: u16,
}

#[derive(Deserialize)]
struct ExecuteTransition {
    transition_id: u16,
}

#[derive(Deserialize)]
struct PrepareEpoch {
    epoch: u64,
    protocol_version: u16,
}

pub(crate) fn parse_text(text: &str) -> Option<(Option<u64>, Event)> {
    if text.len() > MAX_MESSAGE || !text.trim_start().starts_with('{') {
        return None;
    }
    let frame: Frame<'_> = serde_json::from_str(text).ok()?;
    // La secuencia pertenece al sobre, incluso si no podemos producir una
    // acción (por ejemplo, un Speaking sin user_id durante Buffered Resume).
    Some((frame.seq, text_event(&frame).unwrap_or(Event::Ignored)))
}

fn text_event(frame: &Frame<'_>) -> Option<Event> {
    Some(match frame.op {
        2 => {
            let Some(Ready {
                ssrc,
                ip,
                port,
                modes,
                streams,
            }) = frame.data()
            else {
                return Some(Event::Action(VoiceAction::Fatal(VoiceFatal::BadRequest)));
            };
            Event::Action(VoiceAction::Ready {
                ssrc,
                ip,
                port: port.get(),
                modes: modes.0,
                video: streams
                    .as_ref()
                    .and_then(|layers| layers.0.first())
                    .and_then(|s| VideoSsrc::new(s.ssrc, s.rtx_ssrc)),
            })
        }
        4 => {
            let d: Description = frame.data()?;
            if let Some(reason) = invalid_dave_version(d.dave_protocol_version.unwrap_or(0)) {
                Event::Action(VoiceAction::Fatal(reason))
            } else {
                Event::Action(VoiceAction::SessionDescription {
                    mode: d.mode,
                    secret_key: d.secret_key,
                    dave_version: DAVE_VERSION,
                    video_codec: d.video_codec,
                    keyframe_interval: d.keyframe_interval,
                })
            }
        }
        5 => {
            let d: Speaking = frame.data()?;
            Event::Action(VoiceAction::Speaking {
                user: d.user_id.0,
                ssrc: d.ssrc,
            })
        }
        6 => Event::HeartbeatAck(frame.data::<HeartbeatAck>()?.t),
        8 => {
            let ms = frame.data::<Hello>()?.heartbeat_interval;
            if !(1_000.0..=600_000.0).contains(&ms) {
                return None;
            }
            Event::Hello(Duration::from_secs_f64(ms / 1000.0))
        }
        9 => Event::Resumed,
        11 => {
            let d: ClientsConnect = frame.data()?;
            let user_ids = d.user_ids.0.into_iter().map(|id| id.0).collect();
            Event::Action(VoiceAction::Dave(DaveEvent::ClientsConnect { user_ids }))
        }
        12 | 18 => {
            let d: Video = frame.data()?;
            // El op 18 de flags sin SSRC no cambia la tabla de vídeo.
            if d.video_ssrc.is_none() && d.streams.is_none() {
                return None;
            }
            // (en pausa, calidad, flujo): la mejor capa activa va primero.
            let mut layers = Vec::with_capacity(MAX_VIDEO_LAYERS);
            let mut primary = d.video_ssrc;
            for layer in d.streams.map(|layers| layers.0).unwrap_or_default() {
                let mut rtx = layer.rtx_ssrc;
                if primary == Some(layer.ssrc) {
                    primary = None;
                    rtx = rtx.or(d.rtx_ssrc);
                }
                let Some(stream) = VideoSsrc::new(layer.ssrc, rtx) else {
                    continue;
                };
                let quality = layer.quality.unwrap_or(0.).clamp(0., 100.) as u8;
                layers.push((layer.active == Some(false), quality, stream));
            }
            // Cámara encendida con sus capas en pausa (nadie la pedía
            // todavía): sin sus SSRC no se podría pedir nunca y el vídeo se
            // quedaría conectando. Al apagarla, `video_ssrc` es 0.
            if layers.iter().any(|l| !l.0) || d.video_ssrc == Some(0) {
                layers.retain(|l| !l.0);
            }
            // `streams` manda sobre `video_ssrc`, que solo cuenta sin ella.
            if layers.is_empty()
                && let Some(stream) = primary.and_then(|ssrc| VideoSsrc::new(ssrc, d.rtx_ssrc))
            {
                layers.push((false, 0, stream));
            }
            layers.sort_by_key(|l| (l.0, std::cmp::Reverse(l.1)));
            layers.truncate(MAX_VIDEO_LAYERS);
            let streams = layers.into_iter().map(|l| l.2).collect();
            Event::Action(VoiceAction::Video {
                user: d.user_id.0,
                audio: d.audio_ssrc.filter(|&s| s != 0),
                streams,
            })
        }
        13 => {
            let d: ClientDisconnect = frame.data()?;
            Event::Action(VoiceAction::ClientDisconnect { user: d.user_id.0 })
        }
        14 => {
            let SessionUpdate {
                video_codec,
                keyframe_interval,
            } = frame.data()?;
            if video_codec.is_none() && keyframe_interval.is_none() {
                return None;
            }
            Event::Action(VoiceAction::SessionUpdate {
                video_codec,
                keyframe_interval,
            })
        }
        21 => {
            let PrepareTransition {
                transition_id,
                protocol_version,
            } = frame.data()?;
            if let Some(reason) = invalid_dave_version(protocol_version.into()) {
                return Some(Event::Action(VoiceAction::Fatal(reason)));
            }
            Event::Action(VoiceAction::Dave(DaveEvent::PrepareTransition {
                transition_id,
                protocol_version,
            }))
        }
        22 => {
            let ExecuteTransition { transition_id } = frame.data()?;
            Event::Action(VoiceAction::Dave(DaveEvent::ExecuteTransition {
                transition_id,
            }))
        }
        24 => {
            let PrepareEpoch {
                epoch,
                protocol_version,
            } = frame.data()?;
            if let Some(reason) = invalid_dave_version(protocol_version.into()) {
                return Some(Event::Action(VoiceAction::Fatal(reason)));
            }
            Event::Action(VoiceAction::Dave(DaveEvent::PrepareEpoch {
                epoch,
                protocol_version,
            }))
        }
        _ => Event::Ignored,
    })
}

pub(crate) fn parse_binary(bytes: &[u8]) -> Option<(u16, Option<DaveEvent>)> {
    if bytes.len() > MAX_MESSAGE {
        return None;
    }
    let &[hi, lo, op, ref payload @ ..] = bytes else {
        return None;
    };
    Some((u16::from_be_bytes([hi, lo]), binary_event(op, payload)))
}

fn binary_event(op: u8, payload: &[u8]) -> Option<DaveEvent> {
    Some(match (op, payload) {
        (25, [_, ..]) => DaveEvent::ExternalSender(payload.to_vec()),
        (27, [kind, proposals @ ..]) if !proposals.is_empty() => {
            let operation = match kind {
                0 => ProposalOperation::Append,
                1 => ProposalOperation::Revoke,
                _ => return None,
            };
            // Conservar la longitud del vector TLS que consume process_proposals.
            DaveEvent::Proposals {
                operation,
                proposals: proposals.to_vec(),
            }
        }
        (29 | 30, [a, b, data @ ..]) if !data.is_empty() => {
            let transition_id = u16::from_be_bytes([*a, *b]);
            if op == 29 {
                DaveEvent::AnnounceCommit {
                    transition_id,
                    commit: data.to_vec(),
                }
            } else {
                DaveEvent::Welcome {
                    transition_id,
                    welcome: data.to_vec(),
                }
            }
        }
        _ => return None,
    })
}

fn text(op: u8, d: Value) -> VoiceAction {
    VoiceAction::SendText(json!({"op": op, "d": d}).to_string())
}

pub(crate) fn identify(
    server: u64,
    user: u64,
    session_id: &str,
    token: &str,
    mode: VideoMode,
) -> VoiceAction {
    let streams: Vec<_> = mode
        .kind()
        .into_iter()
        .map(|kind| json!({"type":kind, "rid":"100", "quality":100}))
        .collect();
    text(
        0,
        json!({
            "server_id": server.to_string(), "user_id": user.to_string(),
            "session_id": session_id, "token": token, "max_dave_protocol_version": DAVE_VERSION,
            "video": true, "streams": streams
        }),
    )
}

fn codecs(available: u8) -> Value {
    let mut list = json!([
        {"name":"opus","type":"audio","priority":1000,"payload_type":OPUS},
        {"name":"H264","type":"video","priority":3000,"payload_type":H264,
         "rtx_payload_type":RTX,"encode":true,"decode":true}
    ]);
    use crate::video_rtp::Codec;
    for (bit, c, priority) in [(2, Codec::Av1, 1000), (1, Codec::Hevc, 2000)] {
        if available & bit != 0
            && let Some(v) = list.as_array_mut()
        {
            v.push(json!({"name":c.name(),"type":"video","priority":priority,"payload_type":c.pt(),"rtx_payload_type":c.pt()+1,"encode":true,"decode":false}));
        }
    }
    list
}

#[test]
fn video_offer_keeps_h264_and_only_encodes_other_formats() {
    assert_eq!(codecs(0).as_array().unwrap().len(), 2);
    let all = codecs(3);
    assert_eq!(all[1]["name"], "H264");
    assert_eq!(all[2]["name"], "AV1");
    assert_eq!(all[3]["name"], "H265");
    assert_eq!(all[1]["priority"], 3000);
    assert_eq!(all[2]["priority"], 1000);
    assert_eq!(all[3]["priority"], 2000);
    assert_eq!(all[3]["decode"], false);
    assert_eq!(all[2]["decode"], false);
    assert_eq!(all[3]["encode"], true);
}

pub(crate) fn select_protocol(
    address: IpAddr,
    port: u16,
    mode: &str,
    available: u8,
) -> VoiceAction {
    text(
        1,
        json!({"protocol":"udp", "data":{"address":address, "port":port, "mode":mode}, "codecs":codecs(available)}),
    )
}

/// Límites que se anuncian en el op 12 para nuestro flujo: los mismos que
/// usa el codificador (la calidad elegida para Go Live).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoLimits {
    pub max_bitrate: u32,
    pub max_framerate: u32,
    pub width: u32,
    pub height: u32,
}

impl Default for VideoLimits {
    /// 720p30 a 2,5 Mbit/s: la cámara y Go Live sin Nitro.
    fn default() -> Self {
        Self {
            max_bitrate: 2_500_000,
            max_framerate: 30,
            width: 1280,
            height: 720,
        }
    }
}

pub(crate) fn video(
    audio: u32,
    active: Option<(VideoMode, VideoSsrc)>,
    limits: VideoLimits,
) -> VoiceAction {
    let Some((kind, stream)) = active.and_then(|(mode, stream)| Some((mode.kind()?, stream)))
    else {
        return text(
            12,
            json!({"audio_ssrc":audio, "video_ssrc":0,"rtx_ssrc":0,"streams":[]}),
        );
    };
    let ssrc = stream.ssrc;
    let rtx = stream.rtx_ssrc.unwrap_or(0);
    text(
        12,
        json!({"audio_ssrc":audio,"video_ssrc":ssrc,"rtx_ssrc":rtx,
        "streams":[{"type":kind,"rid":"100","ssrc":ssrc,"rtx_ssrc":rtx,
        "active":true,"quality":100,"max_bitrate":limits.max_bitrate,
        "max_framerate":limits.max_framerate,
        "max_resolution":{"type":"fixed","width":limits.width,"height":limits.height}}]}),
    )
}

pub fn session_update() -> VoiceAction {
    text(14, json!({"codecs":codecs(0)}))
}

/// Op 15. La capa enfocada a 100 con los píxeles que ocupa en pantalla (la
/// SFU elige con ellos entre las capas simulcast) y las demás a 0. `any`
/// cubre lo que no se nombra, también el audio: siempre a 100.
pub fn media_sink_wants(
    ssrcs: impl IntoIterator<Item = u32>,
    focus: Option<u32>,
    pixels: u32,
) -> VoiceAction {
    let mut wants: serde_json::Map<String, Value> = ssrcs
        .into_iter()
        .map(|s| {
            (
                s.to_string(),
                Value::from(if Some(s) == focus { 100 } else { 0 }),
            )
        })
        .collect();
    wants.insert("any".into(), Value::from(100));
    if let Some(ssrc) = focus.filter(|_| pixels > 0) {
        wants.insert("pixelCounts".into(), json!({ssrc.to_string(): pixels}));
    }
    text(15, Value::Object(wants))
}

fn seq_ack(seq: Option<u64>) -> Value {
    seq.map_or(Value::from(-1), Value::from)
}

pub(crate) fn heartbeat(t: u64, seq: Option<u64>) -> VoiceAction {
    text(3, json!({"t":t, "seq_ack":seq_ack(seq)}))
}

pub fn speaking(ssrc: u32, active: bool) -> VoiceAction {
    text(
        5,
        json!({"ssrc":ssrc,"speaking":u8::from(active),"delay":0}),
    )
}

/// Op 5 del audio de un Go Live: la marca 2 («soundshare») dice que el
/// sonido acompaña al vídeo, sin encender el anillo de «hablando».
pub fn sharing_sound(ssrc: u32, active: bool) -> VoiceAction {
    let speaking = if active { 2 } else { 0 };
    text(5, json!({"ssrc":ssrc,"speaking":speaking,"delay":0}))
}

pub(crate) fn resume(server: u64, session_id: &str, token: &str, seq: Option<u64>) -> VoiceAction {
    text(
        7,
        json!({
            "server_id":server.to_string(), "session_id":session_id, "token":token, "seq_ack":seq_ack(seq)
        }),
    )
}

pub fn transition_ready(transition_id: u16) -> VoiceAction {
    text(23, json!({"transition_id":transition_id}))
}

pub fn invalid_commit_welcome(transition_id: u16) -> VoiceAction {
    text(31, json!({"transition_id":transition_id}))
}

// Solo el servidor antepone una secuencia a los mensajes binarios.
fn binary(op: u8, body: &[u8], suffix: &[u8]) -> Option<VoiceAction> {
    let size = 1usize.checked_add(body.len())?.checked_add(suffix.len())?;
    if body.is_empty() || size > MAX_MESSAGE {
        return None;
    }
    let mut bytes = Vec::with_capacity(size);
    bytes.push(op);
    bytes.extend_from_slice(body);
    bytes.extend_from_slice(suffix);
    Some(VoiceAction::SendBinary(bytes))
}

pub fn key_package(package: &[u8]) -> Option<VoiceAction> {
    binary(26, package, &[])
}

pub fn commit_welcome(commit: &[u8], welcome: Option<&[u8]>) -> Option<VoiceAction> {
    binary(28, commit, welcome.unwrap_or_default())
}
