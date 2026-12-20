//! A local fake Discord voice server: gateway v8 over plain `ws://` on
//! 127.0.0.1 plus a UDP socket. It runs a real `VoiceSession` without
//! Discord, for tests and the app mock only (no TLS, no real secrets).
//!
//! - Hello, Identify → Ready (ssrc, ip, port, modes), Select Protocol →
//!   Session Description (AEAD mode and key), Heartbeat → ACK, Resume →
//!   Resumed, Speaking in both directions and op 11 (clients connect).
//! - UDP IP discovery answers the SSRC of the request.
//! - Echo: every RTP packet from the client comes back sealed again as
//!   [`ECHO_SSRC`], user [`ECHO_USER`].
//! - DAVE: version 0 (transport only) or 1. With 1 the mock is the MLS
//!   delivery service and external sender (openmls), and the echo user is a
//!   second member (a dl-voice `E2ee`) already in the call: it commits the
//!   client's key package (op 26) and the client joins by Welcome (op 30),
//!   answers op 23 and gets op 22. The echo is decrypted with the member's
//!   view of the client's key and encrypted again with its own.
//! - Video: Ready assigns the client [`CLIENT_VIDEO_SSRC`]. With
//!   `cameras`, every echo announces a camera (op 12) and the mock sends
//!   the recorded 720p30 fixture as the camera op 15 wants at 100 (DAVE
//!   encrypted by the echo member with v1); a PLI restarts it at the IDR.
//!   Client video is depacketized and decrypted by the echo member, and
//!   `pli_every` asks the client for keyframes while its op 12 is on.
//!
//! Everything runs inside [`VoiceMock::run`], on whatever runtime polls it.

// Not every item is used by every includer (tests, examples).
#![allow(dead_code)]

use std::cell::{Cell, RefCell};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dl_voice::protocol::VideoSsrc;
use dl_voice::protocol::{DaveEvent, ProposalOperation};
use dl_voice::rtcp;
use dl_voice::rtp::{self, RtpHeader};
use dl_voice::video_rtp::{self, Depacketizer};
use dl_voice::{E2ee, Transport, VoiceAction};
use futures_util::{SinkExt, StreamExt};
use openmls::prelude::{tls_codec::Serialize, *};
use openmls_basic_credential::SignatureKeyPair;
use openmls_rust_crypto::OpenMlsRustCrypto;
use serde_json::{Value, json};
use tokio::net::{TcpListener, UdpSocket};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;

/// SSRC the mock assigns to the client.
pub const CLIENT_SSRC: u32 = 1111;
/// The other participant: everything we send comes back from it.
pub const ECHO_USER: u64 = 4242;
pub const ECHO_SSRC: u32 = 7777;
/// Video SSRC (and RTX + 1) Ready assigns the client.
pub const CLIENT_VIDEO_SSRC: u32 = 1120;
/// The first echo's camera; the second one's is + 2 (RTX: + 1).
pub const CAMERA_SSRC: u32 = 8800;
/// One second of 1280×720 at 30 fps from x264 (IDR first, then P frames).
const FIXTURE: &[u8] = include_bytes!("../../../../spikes/video/fixtures/cb-720p30-1s.h264");
/// 30 fps.
const FRAME_INTERVAL: Duration = Duration::from_micros(33_333);
const MODES: [&str; 2] = ["aead_aes256_gcm_rtpsize", "aead_xchacha20_poly1305_rtpsize"];
/// Wait before the scripted close, once Session Description is out.
const CLOSE_DELAY: Duration = Duration::from_millis(300);
/// Transition of the first MLS commit.
const DAVE_TRANSITION: u16 = 7;

#[derive(Clone, Debug)]
pub struct Options {
    pub server_id: u64,
    pub channel: u64,
    pub user_id: u64,
    pub session_id: String,
    pub token: String,
    /// Milliseconds; dl-voice accepts 1000 at least.
    pub heartbeat_ms: u32,
    /// Close the first connection with this code after Session Description.
    pub close_after_description: Option<u16>,
    /// DAVE protocol version in Session Description (0 or 1).
    pub dave_version: u16,
    /// The echo's user id ([`ECHO_USER`] by default).
    pub echo_user: u64,
    /// DAVE v0 only: a second participant that echoes too, as SSRC
    /// [`ECHO_SSRC`] + 1 (with DAVE v1 it would need its own MLS member).
    pub second_echo: Option<u64>,
    /// Every echo has its camera on and sends the fixture when wanted.
    pub cameras: bool,
    /// Ask the client for a keyframe (PLI) this often while it sends video.
    pub pli_every: Option<Duration>,
    /// Send Session Description twice (a hostile or buggy server).
    pub repeat_description: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            server_id: 1,
            channel: 2,
            user_id: 3,
            session_id: "mock-session".into(),
            token: "mock-token".into(),
            heartbeat_ms: 1000,
            close_after_description: None,
            dave_version: 1,
            echo_user: ECHO_USER,
            second_echo: None,
            cameras: false,
            pli_every: None,
            repeat_description: false,
        }
    }
}

/// What the mock saw, readable while it runs.
#[derive(Debug, Default)]
pub struct Stats {
    pub connections: AtomicU32,
    pub identified: AtomicU32,
    pub resumed: AtomicU32,
    pub selected: AtomicU32,
    pub heartbeats: AtomicU32,
    pub discoveries: AtomicU32,
    pub keepalives: AtomicU32,
    /// Client op 5 with `speaking` on.
    pub speaking_on: AtomicU32,
    /// The same with the Go Live sound flag (2).
    pub soundshare: AtomicU32,
    pub echoed: AtomicU32,
    /// Identify or Resume with the wrong credentials.
    pub rejected: AtomicU32,
    /// DAVE: client key packages, op 22 sent, op 31 received.
    pub key_packages: AtomicU32,
    pub dave_executed: AtomicU32,
    pub dave_invalid: AtomicU32,
    /// The last op 15 from the client (SSRC → quality).
    pub wants: Mutex<Option<Value>>,
    /// Camera frames the mock sent, and PLIs for them from the client.
    pub video_sent: AtomicU32,
    pub plis_received: AtomicU32,
    /// Client video: RTP packets, whole frames decrypted by the echo
    /// member, frames that were DAVE-encrypted on the wire (differ from
    /// the plaintext) and frames equal to an access unit of the fixture.
    pub video_packets: AtomicU32,
    pub video_received: AtomicU32,
    pub video_encrypted: AtomicU32,
    pub video_matched: AtomicU32,
    /// PLIs the mock sent for the client's video.
    pub plis_sent: AtomicU32,
}

/// Snowflakes travel as decimal strings.
fn snowflake(value: &Value) -> Option<u64> {
    value.as_str()?.parse().ok()
}

impl Stats {
    pub fn get(counter: &AtomicU32) -> u32 {
        counter.load(Ordering::SeqCst)
    }

    fn bump(counter: &AtomicU32) {
        counter.fetch_add(1, Ordering::SeqCst);
    }
}

pub struct VoiceMock {
    ws: TcpListener,
    udp: UdpSocket,
    options: Options,
    stats: Arc<Stats>,
    key: [u8; 32],
}

/// State shared by the WebSocket and UDP halves (one task, no locks).
struct State {
    transport: RefCell<Option<Transport>>,
    client: Cell<Option<SocketAddr>>,
    seq: Cell<u64>,
    /// DAVE v1: the echo user's MLS member and the server's signing key.
    peer: RefCell<Option<E2ee>>,
    /// The second echo's member, and its key package until the commit.
    second: RefCell<Option<E2ee>>,
    second_package: RefCell<Option<Vec<u8>>>,
    sfu: RefCell<Option<SignatureKeyPair>>,
    /// Camera SSRC op 15 wants at 100, and the client's op 12 is on.
    want: Cell<Option<u32>>,
    client_video: Cell<bool>,
    /// Next access unit of the fixture to send (0: the IDR).
    at: Cell<usize>,
}

/// Outgoing frames of one connection.
enum Out {
    Text(Value),
    Binary(u8, Vec<u8>),
}

impl VoiceMock {
    pub async fn bind(options: Options) -> std::io::Result<Self> {
        let ws = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        // A throwaway key per mock, derived from the ports and the clock.
        let mut seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as u64)
            ^ (u64::from(udp.local_addr()?.port()) << 32);
        let mut key = [0u8; 32];
        for byte in &mut key {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            *byte = seed as u8;
        }
        Ok(Self {
            ws,
            udp,
            options,
            stats: Arc::default(),
            key,
        })
    }

    /// `ws://127.0.0.1:port/?v=8`, what the session connects to.
    pub fn url(&self) -> String {
        let port = self.ws.local_addr().map_or(0, |a| a.port());
        format!("ws://127.0.0.1:{port}/?v=8")
    }

    pub fn stats(&self) -> Arc<Stats> {
        Arc::clone(&self.stats)
    }

    /// Serves one client at a time until dropped.
    pub async fn run(self) {
        let state = State {
            transport: RefCell::new(None),
            client: Cell::new(None),
            seq: Cell::new(0),
            peer: RefCell::new(None),
            second: RefCell::new(None),
            second_package: RefCell::new(None),
            sfu: RefCell::new(None),
            want: Cell::new(None),
            client_video: Cell::new(false),
            at: Cell::new(0),
        };
        tokio::join!(
            self.ws_loop(&state),
            self.udp_loop(&state),
            self.video_loop(&state)
        );
    }

    async fn ws_loop(&self, state: &State) {
        let mut first = true;
        loop {
            let Ok((tcp, _)) = self.ws.accept().await else {
                continue;
            };
            let Ok(ws) = tokio_tungstenite::accept_async(tcp).await else {
                continue;
            };
            Stats::bump(&self.stats.connections);
            let close = self.options.close_after_description.filter(|_| first);
            first = false;
            self.connection(ws, state, close).await;
        }
    }

    async fn connection(
        &self,
        mut ws: tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
        state: &State,
        close: Option<u16>,
    ) {
        let hello = json!({"op":8,"d":{"heartbeat_interval":self.options.heartbeat_ms}});
        if ws.send(Message::text(hello.to_string())).await.is_err() {
            return;
        }
        let closing = tokio::time::sleep(Duration::from_secs(86_400));
        tokio::pin!(closing);
        let mut armed = false;
        loop {
            let msg = tokio::select! {
                msg = ws.next() => msg,
                () = &mut closing, if armed => {
                    let frame = CloseFrame {
                        code: close.unwrap_or(4015).into(),
                        reason: "".into(),
                    };
                    let _ = ws.close(Some(frame)).await;
                    return;
                }
            };
            let text = match msg {
                Some(Ok(Message::Text(text))) => text,
                Some(Ok(Message::Binary(bytes))) => {
                    let replies = self.on_binary(&bytes, state);
                    if !self.send(&mut ws, state, replies).await {
                        return;
                    }
                    continue;
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                _ => return,
            };
            let Ok(frame) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            let d = &frame["d"];
            let replies = match frame["op"].as_u64() {
                Some(0) => {
                    if !self.credentials(d)
                        || snowflake(&d["user_id"]) != Some(self.options.user_id)
                    {
                        Stats::bump(&self.stats.rejected);
                        let _ = ws
                            .close(Some(CloseFrame {
                                code: 4004.into(),
                                reason: "".into(),
                            }))
                            .await;
                        return;
                    }
                    Stats::bump(&self.stats.identified);
                    let port = self.udp.local_addr().map_or(0, |a| a.port());
                    vec![Out::Text(json!({"op":2,"d":{
                        "ssrc":CLIENT_SSRC, "ip":"127.0.0.1", "port":port,
                        "modes":MODES, "heartbeat_interval":1,
                        "streams":[{"type":"video","rid":"100","ssrc":CLIENT_VIDEO_SSRC,
                            "rtx_ssrc":CLIENT_VIDEO_SSRC + 1,"active":false,"quality":100}]
                    }}))]
                }
                Some(1) => {
                    let data = &d["data"];
                    let mode = data["mode"].as_str().unwrap_or_default();
                    let address = data["address"].as_str().and_then(|a| a.parse().ok());
                    let port = data["port"].as_u64().and_then(|p| u16::try_from(p).ok());
                    let discovered = state.client.get();
                    let matches = matches!((address, port, discovered),
                        (Some(ip), Some(port), Some(seen)) if SocketAddr::new(ip, port) == seen);
                    let Some(transport) = Transport::new(mode, self.key).filter(|_| matches) else {
                        let _ = ws.close(None).await;
                        return;
                    };
                    *state.transport.borrow_mut() = Some(transport);
                    Stats::bump(&self.stats.selected);
                    if close.is_some() {
                        armed = true;
                        closing
                            .as_mut()
                            .reset(tokio::time::Instant::now() + CLOSE_DELAY);
                    }
                    let dave = self.options.dave_version;
                    let echoes = self.echoes();
                    let ids: Vec<String> = echoes.iter().map(|(u, _)| u.to_string()).collect();
                    let description = json!({"op":4,"d":{
                        "mode":mode, "secret_key":self.key, "dave_protocol_version":dave
                    }});
                    let mut replies = vec![
                        Out::Text(description.clone()),
                        Out::Text(json!({"op":11,"d":{"user_ids":ids}})),
                    ];
                    if self.options.repeat_description {
                        replies.push(Out::Text(description));
                    }
                    replies.extend(echoes.iter().map(|(user, ssrc)| {
                        Out::Text(json!({"op":5,"d":{
                            "user_id":user.to_string(), "ssrc":ssrc, "speaking":1
                        }}))
                    }));
                    if self.options.cameras {
                        replies.extend(self.cameras().into_iter().map(|(user, audio, cam)| {
                            Out::Text(json!({"op":12,"d":{
                                "user_id":user.to_string(), "audio_ssrc":audio,
                                "video_ssrc":cam, "rtx_ssrc":cam + 1,
                                "streams":[{"type":"video","rid":"100","ssrc":cam,
                                    "rtx_ssrc":cam + 1,"active":true,"quality":100}]
                            }}))
                        }));
                    }
                    if dave == 1 {
                        replies.extend(self.start_dave(state));
                    }
                    replies
                }
                Some(3) => {
                    Stats::bump(&self.stats.heartbeats);
                    vec![Out::Text(json!({"op":6,"d":{"t":d["t"]}}))]
                }
                Some(5) => {
                    if d["speaking"].as_u64().is_some_and(|s| s != 0) {
                        Stats::bump(&self.stats.speaking_on);
                    }
                    if d["speaking"].as_u64() == Some(2) {
                        Stats::bump(&self.stats.soundshare);
                    }
                    Vec::new()
                }
                Some(7) => {
                    if !self.credentials(d) {
                        Stats::bump(&self.stats.rejected);
                        let _ = ws.close(None).await;
                        return;
                    }
                    Stats::bump(&self.stats.resumed);
                    vec![Out::Text(json!({"op":9,"d":null}))]
                }
                Some(12) => {
                    let on = d["video_ssrc"].as_u64().is_some_and(|s| s != 0);
                    state.client_video.set(on);
                    Vec::new()
                }
                Some(15) => {
                    let want = self
                        .cameras()
                        .into_iter()
                        .map(|(_, _, cam)| cam)
                        .find(|cam| d[cam.to_string()].as_u64() == Some(100));
                    if want != state.want.get() {
                        // A new viewer starts at the IDR.
                        state.at.set(0);
                    }
                    state.want.set(want);
                    *self.stats.wants.lock().unwrap() = Some(d.clone());
                    Vec::new()
                }
                Some(23) => {
                    let id = d["transition_id"]
                        .as_u64()
                        .and_then(|t| u16::try_from(t).ok());
                    match (id, state.peer.borrow_mut().as_mut()) {
                        (Some(id), Some(peer)) => {
                            peer.handle(DaveEvent::ExecuteTransition { transition_id: id });
                            if let Some(second) = state.second.borrow_mut().as_mut() {
                                second.handle(DaveEvent::ExecuteTransition { transition_id: id });
                            }
                            Stats::bump(&self.stats.dave_executed);
                            vec![Out::Text(json!({"op":22,"d":{"transition_id":id}}))]
                        }
                        _ => Vec::new(),
                    }
                }
                Some(31) => {
                    Stats::bump(&self.stats.dave_invalid);
                    Vec::new()
                }
                _ => Vec::new(),
            };
            if !self.send(&mut ws, state, replies).await {
                return;
            }
        }
    }

    /// Who echoes, with their SSRC.
    fn echoes(&self) -> Vec<(u64, u32)> {
        let mut v = vec![(self.options.echo_user, ECHO_SSRC)];
        if let Some(user) = self.options.second_echo {
            v.push((user, ECHO_SSRC + 1));
        }
        v
    }

    /// Echo cameras: user, audio SSRC and video SSRC.
    fn cameras(&self) -> Vec<(u64, u32, u32)> {
        if !self.options.cameras {
            return Vec::new();
        }
        self.echoes()
            .into_iter()
            .enumerate()
            .map(|(i, (user, audio))| (user, audio, CAMERA_SSRC + 2 * i as u32))
            .collect()
    }

    /// The fixture as camera frames at 30 fps, and PLIs for the client.
    async fn video_loop(&self, state: &State) {
        let units = access_units();
        let mut clock = tokio::time::interval(FRAME_INTERVAL);
        let (mut seq, mut n) = (0u16, 0u32);
        let (mut encrypted, mut sealed) = (Vec::new(), Vec::new());
        let mut last_pli = tokio::time::Instant::now();
        loop {
            clock.tick().await;
            n = n.wrapping_add(1);
            let Some(client) = state.client.get() else {
                continue;
            };
            let mut transport = state.transport.borrow_mut();
            let Some(transport) = transport.as_mut() else {
                continue;
            };
            if let Some(every) = self.options.pli_every
                && state.client_video.get()
                && last_pli.elapsed() >= every
            {
                last_pli = tokio::time::Instant::now();
                let pli = rtcp::pli(ECHO_SSRC, CLIENT_VIDEO_SSRC);
                if transport.seal_rtcp(&pli, &mut sealed).is_some() {
                    Stats::bump(&self.stats.plis_sent);
                    let _ = self.udp.try_send_to(&sealed, client);
                }
            }
            let Some(ssrc) = state.want.get() else {
                continue;
            };
            let at = state.at.get();
            let unit = units[at];
            // Each camera is encrypted by its own user's member.
            let mut members = if ssrc == CAMERA_SSRC {
                state.peer.borrow_mut()
            } else {
                state.second.borrow_mut()
            };
            let ok = match members.as_mut() {
                Some(peer) => peer.encrypt_video(unit, &mut encrypted),
                None => {
                    encrypted.clear();
                    encrypted.extend_from_slice(unit);
                    true
                }
            };
            drop(members);
            if !ok {
                // No DAVE key yet: start at the IDR once there is one.
                state.at.set(0);
                continue;
            }
            let header = RtpHeader {
                seq,
                ts: n.wrapping_mul(3000),
                ssrc,
            };
            let next = video_rtp::packetize(header, &encrypted, |p| {
                transport.seal_video(p, &mut sealed)?;
                let _ = self.udp.try_send_to(&sealed, client);
                Some(())
            });
            if let Some(next) = next {
                seq = next;
                Stats::bump(&self.stats.video_sent);
            }
            state.at.set((at + 1) % units.len());
        }
    }

    /// RTCP and video from the client (audio goes back as the echo).
    fn client_video(
        &self,
        state: &State,
        transport: &Transport,
        packet: &[u8],
        depack: &mut Depacketizer,
        plain: &mut Vec<u8>,
    ) {
        if rtcp::is_rtcp(packet) {
            if transport.open_rtcp(packet, plain).is_some()
                && let Some(cam) = state.want.get()
                && rtcp::requests_keyframe(plain, cam)
            {
                Stats::bump(&self.stats.plis_received);
                state.at.set(0);
            }
            return;
        }
        let stream = VideoSsrc {
            ssrc: CLIENT_VIDEO_SSRC,
            rtx_ssrc: Some(CLIENT_VIDEO_SSRC + 1),
        };
        let Some(video) = transport.open_video(packet, stream, plain) else {
            return;
        };
        Stats::bump(&self.stats.video_packets);
        let mut next = depack.push(video);
        let mut clear = Vec::new();
        while let Some(frame) = next {
            let ok = match state.peer.borrow_mut().as_mut() {
                Some(peer) => peer.decrypt_video(self.options.user_id, &frame, &mut clear),
                None => {
                    clear.clone_from(&frame);
                    true
                }
            };
            if ok {
                Stats::bump(&self.stats.video_received);
                if frame != clear {
                    Stats::bump(&self.stats.video_encrypted);
                }
                if access_units().iter().any(|unit| same_nals(unit, &clear)) {
                    Stats::bump(&self.stats.video_matched);
                }
            }
            next = depack.take_ready();
        }
    }

    /// Server frames carry the sequence: JSON `seq`, or 2 bytes before
    /// the binary opcode.
    async fn send(
        &self,
        ws: &mut tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
        state: &State,
        replies: Vec<Out>,
    ) -> bool {
        for reply in replies {
            let seq = state.seq.get() + 1;
            state.seq.set(seq);
            let message = match reply {
                Out::Text(mut value) => {
                    value["seq"] = seq.into();
                    Message::text(value.to_string())
                }
                Out::Binary(op, payload) => {
                    let mut bytes = (seq as u16).to_be_bytes().to_vec();
                    bytes.push(op);
                    bytes.extend_from_slice(&payload);
                    Message::binary(bytes)
                }
            };
            if ws.send(message).await.is_err() {
                return false;
            }
        }
        true
    }

    /// The echo user joins the MLS group alone, with the server as external
    /// sender (op 25 for the client).
    fn start_dave(&self, state: &State) -> Vec<Out> {
        let suite = Ciphersuite::MLS_128_DHKEMP256_AES128GCM_SHA256_P256;
        let Ok(sfu) = SignatureKeyPair::new(suite.signature_algorithm()) else {
            return Vec::new();
        };
        let credential = BasicCredential::new(b"mock-sfu".to_vec());
        let sender = ExternalSender::new(sfu.public().into(), credential.into());
        let Ok(sender) = sender.tls_serialize_detached() else {
            return Vec::new();
        };
        let Some(mut peer) = E2ee::new(self.options.echo_user, self.options.channel) else {
            return Vec::new();
        };
        let mut others = vec![self.options.user_id];
        others.extend(self.options.second_echo);
        peer.handle(DaveEvent::ClientsConnect { user_ids: others });
        // Its own key package (op 26) has nowhere to go: it is the group.
        peer.handle(DaveEvent::ExternalSender(sender.clone()));
        *state.peer.borrow_mut() = Some(peer);
        // The second echo joins in the same commit as the client.
        if let Some(user) = self.options.second_echo
            && let Some(mut second) = E2ee::new(user, self.options.channel)
        {
            second.handle(DaveEvent::ClientsConnect {
                user_ids: vec![self.options.user_id, self.options.echo_user],
            });
            let actions = second.handle(DaveEvent::ExternalSender(sender.clone()));
            if let [VoiceAction::SendBinary(bytes)] = actions.as_slice()
                && let [26, package @ ..] = bytes.as_slice()
            {
                *state.second_package.borrow_mut() = Some(package.to_vec());
            }
            *state.second.borrow_mut() = Some(second);
        }
        *state.sfu.borrow_mut() = Some(sfu);
        vec![Out::Binary(25, sender)]
    }

    /// Op 26 (the client's key package): the echo user commits an add
    /// proposal from the server; the client gets the Welcome (op 30).
    fn on_binary(&self, bytes: &[u8], state: &State) -> Vec<Out> {
        let [26, package @ ..] = bytes else {
            return Vec::new();
        };
        Stats::bump(&self.stats.key_packages);
        let (mut peer, sfu) = (state.peer.borrow_mut(), state.sfu.borrow());
        let (Some(peer), Some(sfu)) = (peer.as_mut(), sfu.as_ref()) else {
            return Vec::new();
        };
        let Some(mut proposals) = self.add_proposal(sfu, package) else {
            return Vec::new();
        };
        let second_package = state.second_package.borrow_mut().take();
        if let Some(other) = second_package.and_then(|p| self.add_proposal(sfu, &p)) {
            proposals.extend(other);
        }
        // One vector of proposal messages.
        let Ok(proposals) = VLBytes::new(proposals).tls_serialize_detached() else {
            return Vec::new();
        };
        let actions = peer.handle(DaveEvent::Proposals {
            operation: ProposalOperation::Append,
            proposals,
        });
        let [VoiceAction::SendBinary(reply)] = actions.as_slice() else {
            return Vec::new();
        };
        let Some((commit, welcome)) = split_commit_welcome(reply) else {
            return Vec::new();
        };
        // The committer applies its own commit (and answers op 23 itself).
        peer.handle(DaveEvent::AnnounceCommit {
            transition_id: DAVE_TRANSITION,
            commit,
        });
        if let Some(second) = state.second.borrow_mut().as_mut() {
            second.handle(DaveEvent::Welcome {
                transition_id: DAVE_TRANSITION,
                welcome: welcome.clone(),
            });
            second.on_session_description(1);
        }
        // DAVE is only active after the description's version (E01).
        peer.on_session_description(1);
        let mut payload = DAVE_TRANSITION.to_be_bytes().to_vec();
        payload.extend_from_slice(&welcome);
        vec![Out::Binary(30, payload)]
    }

    fn add_proposal(&self, sfu: &SignatureKeyPair, package: &[u8]) -> Option<Vec<u8>> {
        let provider = OpenMlsRustCrypto::default();
        let member = KeyPackageIn::tls_deserialize_exact_bytes(package)
            .ok()?
            .validate(provider.crypto(), ProtocolVersion::Mls10)
            .ok()?;
        let proposal = ExternalProposal::new_add::<OpenMlsRustCrypto>(
            member,
            GroupId::from_slice(&self.options.channel.to_be_bytes()),
            GroupEpoch::from(0),
            sfu,
            SenderExtensionIndex::new(0),
        )
        .ok()?;
        proposal.tls_serialize_detached().ok()
    }

    fn credentials(&self, d: &Value) -> bool {
        snowflake(&d["server_id"]) == Some(self.options.server_id)
            && d["session_id"] == self.options.session_id.as_str()
            && d["token"] == self.options.token.as_str()
    }

    async fn udp_loop(&self, state: &State) {
        let mut buf = [0u8; 2048];
        let (mut plain, mut sealed, mut opus) = (Vec::new(), Vec::new(), Vec::new());
        let echoes = self.echoes();
        let mut depack = Depacketizer::new(ECHO_SSRC, CLIENT_VIDEO_SSRC);
        loop {
            let Ok((len, from)) = self.udp.recv_from(&mut buf).await else {
                continue;
            };
            let packet = &buf[..len];
            if len == 74 && packet[..4] == [0, 1, 0, 70] {
                Stats::bump(&self.stats.discoveries);
                state.client.set(Some(from));
                let mut reply = [0u8; 74];
                reply[..4].copy_from_slice(&[0, 2, 0, 70]);
                // The SSRC of the request.
                reply[4..8].copy_from_slice(&packet[4..8]);
                let ip = from.ip().to_string();
                reply[8..8 + ip.len()].copy_from_slice(ip.as_bytes());
                reply[72..].copy_from_slice(&from.port().to_be_bytes());
                let _ = self.udp.send_to(&reply, from).await;
            } else if len == 8 {
                Stats::bump(&self.stats.keepalives);
                // Discord devuelve el keepalive tal cual (ping por UDP).
                let _ = self.udp.send_to(packet, from).await;
            } else {
                let mut transport = state.transport.borrow_mut();
                let Some(transport) = transport.as_mut() else {
                    continue;
                };
                if rtcp::is_rtcp(packet)
                    || matches!(packet.get(1).map(|b| b & 0x7f), Some(rtp::H264 | rtp::RTX))
                {
                    self.client_video(state, transport, packet, &mut depack, &mut plain);
                    continue;
                }
                let Some(header) = transport.open(packet, &mut plain) else {
                    continue;
                };
                if header.ssrc != CLIENT_SSRC {
                    continue;
                }
                // DAVE: the echo user reads the client's frame and sends
                // the audio as its own.
                let dave = state.peer.borrow().is_some();
                if let Some(peer) = state.peer.borrow_mut().as_mut()
                    && !peer.decrypt(self.options.user_id, &plain, &mut opus)
                {
                    continue;
                }
                for &(user, ssrc) in &echoes {
                    // Each echo sends the audio as its own user.
                    let mut members = if user == self.options.echo_user {
                        state.peer.borrow_mut()
                    } else {
                        state.second.borrow_mut()
                    };
                    let mut frame = Vec::new();
                    let encrypted = members
                        .as_mut()
                        .is_some_and(|m| m.encrypt_opus(&opus, &mut frame));
                    drop(members);
                    let payload = match (encrypted, dave) {
                        (true, _) => &frame,
                        (false, false) => &plain,
                        (false, true) => continue,
                    };
                    let echo = RtpHeader { ssrc, ..header };
                    if transport.seal(echo, payload, &mut sealed).is_some() {
                        Stats::bump(&self.stats.echoed);
                        // Loopback: never blocks for long.
                        let _ = self.udp.try_send_to(&sealed, from);
                    }
                }
            }
        }
    }
}

/// The 30 access units of the fixture: x264 P frames start with
/// 00 00 00 01 41 and the IDR carries SPS, PPS and SEI in front.
fn access_units() -> Vec<&'static [u8]> {
    let mut starts = vec![0];
    starts.extend(
        FIXTURE
            .windows(5)
            .enumerate()
            .filter_map(|(i, w)| (w == [0, 0, 0, 1, 0x41]).then_some(i)),
    );
    starts.push(FIXTURE.len());
    starts.windows(2).map(|p| &FIXTURE[p[0]..p[1]]).collect()
}

/// The NAL units of an Annex B frame, whatever their start codes.
fn nal_units(frame: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= frame.len() {
        if frame[i..i + 3] == [0, 0, 1] {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut units = Vec::with_capacity(starts.len());
    for (n, &start) in starts.iter().enumerate() {
        let mut end = starts.get(n + 1).map_or(frame.len(), |&next| next - 3);
        // A four-byte start code leaves its first zero behind.
        while end > start && frame[end - 1] == 0 {
            end -= 1;
        }
        units.push(&frame[start..end]);
    }
    units
}

/// The same access unit after the depacketizer rewrote the start codes.
fn same_nals(a: &[u8], b: &[u8]) -> bool {
    nal_units(a) == nal_units(b)
}

/// Op 28 is the commit followed by the optional Welcome, back to back.
fn split_commit_welcome(reply: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    let [28, body @ ..] = reply else {
        return None;
    };
    let (_, welcome) = MlsMessageIn::tls_deserialize_bytes(body).ok()?;
    if welcome.is_empty() {
        return None;
    }
    let (commit, welcome) = body.split_at(body.len() - welcome.len());
    Some((commit.to_vec(), welcome.to_vec()))
}
