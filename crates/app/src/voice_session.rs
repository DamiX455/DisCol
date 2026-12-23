//! One dl-voice session: voice WebSocket v8, UDP, transport, DAVE and the
//! call's audio. Ends with [`End`]; dropping the future closes everything
//! (WebSocket, UDP socket, audio devices and their thread).
//!
//! Contract with dl-voice (Tasks 21–22):
//! - `VoiceAction::Reconnect` ends this session; the voice loop sends op 4
//!   again with backoff and starts another one (see `voice::Manager`).
//! - `Resume` reopens the WebSocket with the same `VoiceSession`, keeping the
//!   UDP socket and the `Transport`.
//! - The `Zeroizing` secret key goes as is to `Transport::new`.
//! - The IP discovery reply must carry our own SSRC.
//! - Repeated packets are dropped by the jitter buffer (`seq` and `ts`).
//! - Op 5 (Speaking) goes out right after Session Description and again
//!   before the first packet of each talk spurt.
//! - A UDP keepalive every 5 s keeps the NAT mapping open while silent.
//!
//! Video (Task 30): the same session receives the focused camera (op 15
//! asks the SFU for it, [`crate::video::Receiver`] decodes it) and sends
//! ours (op 12, [`crate::video::Sender`]). A Go Live is a second session
//! of this kind ([`Kind::Stream`]) without audio: it watches one streamer,
//! or sends our screen from the capture helper.

use std::collections::VecDeque;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use dl_core::store::Store;
use dl_voice::protocol::{VideoMode, VideoSsrc};
use dl_voice::{
    E2ee, Transport, VoiceAction, VoiceFatal, VoiceSession, ip_discovery_request, protocol, rtcp,
    rtp,
};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use tokio::net::UdpSocket;
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

use crate::audio::{Devices, Incoming, Outgoing, Output};
use crate::audio_prefs;
use crate::bridge::{ShareTarget, UiUpdate, VideoFrame};
use crate::call_stats::{self, UdpPing};
use crate::sounds::events::calls::{self, Player as CuePlayer};
use crate::video::{Received, Receiver, Sender};
use crate::voice::{End, Flags, Kind, Shared, Start, VideoCtl};
use dl_voice::{Cue, DeviceLost};

/// The voice channel whose join sound already played: a reconnect or a
/// resume of the same call stays quiet; leaving resets it.
static ANNOUNCED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Speakers kept open after the last call sound, so its tail (queued in
/// the 60 ms the ring holds ahead) still plays.
const CUE_TAIL: Duration = Duration::from_millis(80);

#[cfg(windows)]
use crate::share::{Extra, Note, Order, ShareKind, ShareNext, Sharing, StartFailed};
#[cfg(not(windows))]
use nowin::{Extra, Note, Order, ShareKind, ShareNext, Sharing, StartFailed};

#[path = "share_audio.rs"]
mod share_audio;
use share_audio::ShareAudio;

/// The capture helper only exists on Windows.
#[cfg(not(windows))]
mod nowin {
    pub struct ShareFrame {
        pub keyframe: bool,
        pub ts: u32,
        pub data: Vec<u8>,
    }
    pub enum ShareKind {
        Screen,
        Camera,
    }
    pub struct Order {
        pub mode: u8,
        pub window: bool,
        pub a: i64,
        pub b: i64,
        pub size: (u32, u32),
        pub fps: u32,
        pub kbps: u32,
    }
    pub enum Note {
        Switched,
        Kept,
        AudioFailed,
        Black,
        Hidden,
        Border,
    }
    pub enum Extra {
        Audio { ts: u32, data: Vec<u8> },
        Note(Note),
        Stats(u32, [u8; 5]),
        Preview(Vec<u8>),
    }
    pub enum ShareNext {
        Frame(ShareFrame),
        Extra(Extra),
        Stopped(String),
    }
    pub enum StartFailed {
        Failed(String),
    }
    pub struct Sharing;
    impl Sharing {
        pub fn feedback(&self, _: bool, _: bool) {}
        pub fn queued(&self) -> bool {
            false
        }
        pub fn start_codec(
            _: ShareKind,
            _: u8,
        ) -> impl Future<Output = Result<Self, StartFailed>> + 'static {
            std::future::ready(Err(StartFailed::Failed(
                t!("el auxiliar de vídeo solo existe en Windows").into(),
            )))
        }
        pub fn request_keyframe(&self) {}
        pub fn set_paused(&self, _: bool) {}
        pub fn set_source(&self, _: &Order) -> bool {
            false
        }
        pub fn set_audio(&self, _: bool) -> bool {
            false
        }
        pub async fn next(&mut self) -> ShareNext {
            std::future::pending().await
        }
    }
}

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const SEND_TIMEOUT: Duration = Duration::from_secs(5);
/// Wait for op 9 (Resumed) after reopening the socket.
const RESUME_TIMEOUT: Duration = Duration::from_secs(10);
/// E06: a fresh connection must reach Session Description by then, however
/// slowly the server feeds Hello and Ready.
const SETUP_TIMEOUT: Duration = Duration::from_secs(20);
/// IP discovery: tries and wait per try.
/// I6: with another member in the call, the DAVE group must move forward
/// within this long, or the attempt counts as failed.
const DAVE_PROGRESS: Duration = Duration::from_secs(15);

/// The toast when the capture ends by itself (the helper's reason).
fn stopped_text(reason: &str) -> String {
    tf!("Se dejó de compartir: {}.", reason)
}

/// The toast while the shared window is minimized: Windows stops drawing
/// it, so the viewers see its last picture.
const MINIMIZED: &str = "La ventana que compartes está minimizada: los demás la ven congelada \
                         hasta que la restaures.";

const KEPT: &str = "No se pudo cambiar lo que compartes (la ventana se cerró o la pantalla ya no \
                    está): sigues compartiendo lo de antes.";
const AUDIO_FAILED: &str = "No se pudo capturar el audio de lo que compartes; la imagen sigue.";
const PROTECTED: &str = "Lo que compartes se ve en negro. Si es un vídeo con protección (DRM), como \
                         los de HBO Max o Netflix, Windows no deja capturarlo: los demás también \
                         lo verán en negro y DisCol no puede cambiarlo.";
const HIDDEN: &str = "Esa ventana pide a Windows que no se la capture: los demás la verán en \
                      negro o no la verán.";

/// What the screen helper captures now, against what the user wants.
#[derive(Clone, PartialEq, Eq)]
struct Shown {
    source: Option<crate::video_quality::Source>,
    name: String,
    quality: crate::video_quality::Quality,
}

impl Shown {
    fn wanted() -> Self {
        Self {
            source: crate::video_quality::source(),
            name: crate::video_quality::name(),
            quality: crate::video_quality::chosen(),
        }
    }

    fn window(&self) -> Option<(isize, u32)> {
        match self.source {
            Some(crate::video_quality::Source::Window { hwnd, pid }) => Some((hwnd, pid)),
            _ => None,
        }
    }

    fn order(&self) -> Option<Order> {
        use crate::video_quality::Source;
        let (window, a, b) = match self.source? {
            Source::Window { hwnd, pid } => (true, hwnd as i64, i64::from(pid)),
            Source::Screen(x, y) => (false, i64::from(x), i64::from(y)),
        };
        let q = self.quality.effective();
        Some(Order {
            mode: self.quality.mode as u8,
            window,
            a,
            b,
            size: (q.width, q.height),
            fps: q.fps,
            kbps: q.kbps,
        })
    }
}

/// I6: DAVE is stuck when others are here, nothing is protected yet and
/// the last step (or the transport) is older than [`DAVE_PROGRESS`].
fn dave_stalled(active: bool, others: bool, since_progress: Option<Duration>) -> bool {
    !active && others && since_progress.is_some_and(|d| d > DAVE_PROGRESS)
}

/// A2-01: the chosen device is not connected; nothing else is opened.
const MIC_MISSING: &str = "El micrófono elegido no está conectado; elige otro o «Predeterminado».";
const SPEAKERS_MISSING: &str =
    "Los altavoces elegidos no están conectados; elige otros o «Predeterminado».";

const DISCOVERY_TRIES: u32 = 3;
const DISCOVERY_WAIT: Duration = Duration::from_secs(1);
const FRAME: Duration = Duration::from_millis(20);
/// Largest UDP datagram read.
const MAX_DATAGRAM: usize = 2048;
/// UDP keepalive period, as the official client does.
const KEEPALIVE: Duration = Duration::from_secs(5);
/// PLI and Receiver Report checks of the focused stream, with or without
/// traffic (the depacketizer's contract).
const VIDEO_TICK: Duration = Duration::from_millis(500);

type Emit<'a> = &'a dyn Fn(UiUpdate);
type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

fn ws_config() -> WebSocketConfig {
    WebSocketConfig::default()
        .read_buffer_size(16 * 1024)
        .write_buffer_size(0)
        // E06: a server that stops reading cannot grow our output (pongs
        // included) past this; the write fails and the session reconnects.
        .max_write_buffer_size(MAX_WRITE_BUFFER)
        .max_message_size(Some(1024 * 1024))
        .max_frame_size(Some(1024 * 1024))
}

/// Room for our largest message (an MLS commit) and a pong.
const MAX_WRITE_BUFFER: usize = 2 * 1024 * 1024;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

enum Terminal {
    Resume,
    /// `counted`: dl-voice already reserved it in the retry budget (I7).
    Reconnect {
        counted: bool,
    },
    Fatal(VoiceFatal),
    /// Our Go Live capture ended: this stream session is over.
    Closed,
}

/// The helper being launched off the network thread.
struct Starting {
    codec: dl_voice::video_rtp::Codec,
    target: ShareTarget,
    stream: VideoSsrc,
    /// What the helper was asked to capture, and whether with sound.
    shown: Shown,
    audio_on: bool,
    task: Pin<Box<dyn Future<Output = Result<Sharing, StartFailed>>>>,
}

/// What we send: the capture helper and its packetizer.
struct VideoOut {
    ssrc: u32,
    report: Option<(std::time::Instant, u32)>,
    sample_at: std::time::Instant,
    frames: u32,
    bytes: u64,
    blocked: bool,
    info: Option<(u32, [u8; 5])>,
    share: Sharing,
    sender: Sender,
    target: ShareTarget,
    /// The fps really sent, against the ones asked for.
    meter: crate::video_quality::Meter,
    /// The shared window (handle and owner), and whether it was minimized
    /// at the last check: one toast each time it happens.
    window: Option<(isize, u32)>,
    minimized: bool,
    /// A screen share can change source, quality and audio while it runs:
    /// what it sends, and the change the helper has not answered yet.
    shown: Shown,
    asked: Option<Shown>,
    paused: bool,
    wait_for_idr: bool,
    next_audio_seq: u16,
    audio_on: bool,
    /// Encoder and RTP state of the shared sound, from its first frame.
    audio: Option<ShareAudio>,
}

impl Drop for VideoOut {
    fn drop(&mut self) {
        if self.target == ShareTarget::Screen {
            crate::video_quality::SENDING.store(false, std::sync::atomic::Ordering::Relaxed);
            crate::video_quality::NETWORK_REDUCED
                .store(false, std::sync::atomic::Ordering::Relaxed);
        }
        call_stats::video_line(self.target == ShareTarget::Screen, None);
    }
}

fn congested(loss: Option<u32>, ping: u32, queue: bool) -> bool {
    loss.is_some_and(|p| p >= 30) || ping >= 250 || queue
}

#[test]
fn feedback_thresholds() {
    assert!(congested(Some(30), 10, false));
    assert!(!congested(Some(29), 249, false));
    assert!(congested(None, 250, false));
    assert!(congested(None, 0, true));
}

impl VideoOut {
    fn sample(&mut self, ping: u32) {
        let dt = self.sample_at.elapsed();
        if dt < Duration::from_secs(1) {
            return;
        }
        let loss = self
            .report
            .filter(|(t, _)| t.elapsed() < Duration::from_secs(7))
            .map(|(_, l)| l);
        let bad = congested(loss, ping, self.blocked || self.share.queued());
        let open = call_stats::watching_video();
        // Volver a pedir el estado durante la reducción por si se pierde el aviso de recuperación.
        let reduced = self.target == ShareTarget::Screen
            && crate::video_quality::NETWORK_REDUCED.load(std::sync::atomic::Ordering::Relaxed);
        self.share.feedback(bad, open || reduced);
        if open && let Some((target, [a, b, c, d, hw])) = self.info {
            let screen = self.target == ShareTarget::Screen;
            let name = if screen {
                t!("Pantalla")
            } else {
                t!("Cámara")
            };
            let engine = if hw & 1 != 0 {
                t!("hardware")
            } else {
                t!("software")
            };
            let lost = loss.map_or_else(|| "—".to_owned(), |n| call_stats::loss_text(Some(n)));
            let seconds = dt.as_secs_f64();
            call_stats::video_line(
                screen,
                Some(tf!(
                    "{} · {}×{} · {} fps · {} · {}\n{} kb/s · objetivo {} kb/s · pérdida {}",
                    name,
                    u16::from_le_bytes([a, b]),
                    u16::from_le_bytes([c, d]),
                    (f64::from(self.frames) / seconds).round() as u32,
                    self.sender.codec.name(),
                    engine,
                    (self.bytes as f64 * 0.008 / seconds).round() as u32,
                    target / 1000,
                    lost
                )),
            );
        }
        if !open {
            self.info = None;
        }
        self.frames = 0;
        self.bytes = 0;
        self.blocked = false;
        self.sample_at = std::time::Instant::now();
    }
}

/// Everything that outlives one WebSocket (kept across a Resume).
struct Call<'a> {
    channel: u64,
    me: u64,
    emit: Emit<'a>,
    store: &'a Mutex<Store>,
    shared: &'a Shared,
    udp: Option<UdpSocket>,
    keepalive: u32,
    ssrc: u32,
    transport: Option<Transport>,
    e2ee: E2ee,
    outgoing: Option<Outgoing>,
    incoming: Incoming,
    output: Option<Output>,
    devices: Devices,
    flags: Flags,
    connected: bool,
    ping_ms: u32,
    privacy: Option<String>,
    /// I6: the last DAVE step (or the transport), for its progress deadline.
    dave_progress: Option<std::time::Instant>,
    /// Users last shown as speaking (us included), and a scratch list so
    /// the 20 ms check does not allocate.
    speaking: Vec<u64>,
    scratch: Vec<u64>,
    kind: Kind,
    video: VideoCtl,
    /// The one stream decoded in this session, if any.
    rx: Option<Receiver>,
    /// The call's decode quota, kept across receivers (E10).
    decode: crate::video::DecodeQuota,
    /// Our camera (voice) or screen (own Go Live).
    out: Option<VideoOut>,
    starting: Option<Starting>,
    /// The camera that is (or was last) sending, to notice another choice.
    camera_used: u64,
    /// Already in the log: the last announced source, and the sound.
    announced: Option<(u64, usize)>,
    heard: bool,
    rtcp: Vec<u8>,
    /// The beat whose op 6 we wait for (E08).
    beat_sent: Option<u64>,
    /// The last op 15 sent: an identical one is not sent again (E08).
    wants: Option<serde_json::Value>,
    /// Discord's close code on the current WebSocket, for the user's
    /// message and the log.
    close_code: Option<u16>,
    /// The call sounds (mute, deafen, join, leave…), mixed into what goes
    /// to the speakers.
    cues: CuePlayer,
    /// Other people in our channel at the last count (`None`: not yet).
    peers_seen: Option<Vec<u64>>,
    /// 20 ms ticks since the volumes were last published.
    level_ticks: u8,
    /// The session ends to be started again (reconnect): no leave sound.
    quiet: bool,
    /// Round trip of the UDP keepalives, and when the quality of the call
    /// was last published.
    udp_ping: UdpPing,
    stats_at: Option<std::time::Instant>,
}

pub async fn run(
    start: Start,
    mut flags: watch::Receiver<Flags>,
    mut video: watch::Receiver<VideoCtl>,
    shared: &Shared,
    store: &Mutex<Store>,
    emit: Emit<'_>,
) -> End {
    let (server_id, channel, me, kind) =
        (start.server_id(), start.channel, start.user_id, start.kind);
    let Some(dave_channel) = start.dave_channel() else {
        vlog::line("sin grupo DAVE para esta llamada");
        return End::Fatal(VoiceFatal::BadRequest, None);
    };
    let mode = match kind {
        Kind::Voice => VideoMode::Camera,
        Kind::Stream { watch: Some(_), .. } => VideoMode::Watch,
        Kind::Stream { watch: None, .. } => VideoMode::Screen,
    };
    vlog::line(&format!(
        "iniciando sesión ({:?}) en {}",
        kind,
        vlog::host(&start.endpoint)
    ));
    // The secrets move into the session, still in `Zeroizing`.
    let session = VoiceSession::new(
        server_id,
        me,
        start.session_id,
        start.token,
        &start.endpoint,
    );
    let Ok(session) = session else {
        vlog::line("servidor de voz no permitido (endpoint con formato desconocido)");
        return End::Fatal(VoiceFatal::BadRequest, None);
    };
    let decode = start.decode;
    let mut session = session
        .with_video_mode(mode)
        .with_retry_budget(start.retries);
    // Only tests and the mock (feature `mock` brings dl-voice's
    // `test-server-release`), against the local fake server.
    #[cfg(any(test, feature = "mock"))]
    if seam::URL.with_borrow(Option::is_some) || seam::MOCK.get().is_some() {
        session = session.with_test_server();
    }
    #[cfg(windows)]
    if mode == VideoMode::Screen {
        use crate::video_quality as vq;
        let pref = vq::codec();
        if matches!(pref, 2 | 3) && !cfg!(test) {
            let hw = crate::share::encoders(vq::chosen().effective()).await;
            session.offer_encoders(vq::offered(pref, hw));
        }
    }
    let Some(e2ee) = E2ee::new(me, dave_channel) else {
        return End::Reconnect { counted: false };
    };
    let mut call = Call {
        channel,
        me,
        emit,
        store,
        shared,
        udp: None,
        keepalive: 0,
        ssrc: 0,
        transport: None,
        e2ee,
        outgoing: None,
        incoming: Incoming::default(),
        output: None,
        devices: Devices::default(),
        flags: *flags.borrow_and_update(),
        connected: false,
        ping_ms: 0,
        privacy: None,
        dave_progress: None,
        speaking: Vec::with_capacity(crate::audio::MAX_PEERS + 1),
        scratch: Vec::with_capacity(crate::audio::MAX_PEERS + 1),
        kind,
        video: *video.borrow_and_update(),
        rx: None,
        decode,
        out: None,
        starting: None,
        camera_used: 0,
        announced: None,
        heard: false,
        rtcp: Vec::new(),
        beat_sent: None,
        wants: None,
        close_code: None,
        cues: CuePlayer::new(),
        peers_seen: None,
        level_ticks: 0,
        quiet: false,
        udp_ping: UdpPing::default(),
        stats_at: None,
    };
    let mut resuming = false;
    loop {
        // E07: the call's budget sets the earliest next attempt, after a
        // resume or a close alike.
        if let Some(at) = session.retry_at() {
            tokio::time::sleep_until(tokio::time::Instant::from_std(at)).await;
        }
        let connected = tokio::time::timeout(
            CONNECT_TIMEOUT,
            tokio_tungstenite::connect_async_tls_with_config(
                connect_url(&session, server_id),
                Some(ws_config()),
                true,
                Some(crate::tls::connector()),
            ),
        )
        .await;
        let terminal = match connected {
            Ok(Ok((ws, _))) => {
                let watches = Watches {
                    flags: &mut flags,
                    video: &mut video,
                };
                connection(ws, &mut session, &mut call, watches, resuming).await
            }
            _ => {
                vlog::line("no se pudo abrir el WebSocket de voz");
                terminal(session.on_close(None))
            }
        };
        match terminal {
            Terminal::Resume => {
                vlog::line("se reanuda la conexión (op 7)");
                resuming = true;
            }
            Terminal::Reconnect { counted } => {
                vlog::line("fin de la sesión: reconectar desde el gateway");
                call.quiet = true;
                return End::Reconnect { counted };
            }
            Terminal::Fatal(reason) => {
                let code = call.close_code;
                vlog::line(&format!("fin de la sesión: {reason:?}, cierre {code:?}"));
                return End::Fatal(reason, code);
            }
            Terminal::Closed => return End::Closed,
        }
    }
}

/// The UI's wishes, watched by the connection loop.
struct Watches<'a> {
    flags: &'a mut watch::Receiver<Flags>,
    video: &'a mut watch::Receiver<VideoCtl>,
}

/// Where the voice WebSocket goes. Only tests and the `mock` feature (the
/// app mock) can point it elsewhere, at the local fake server; a release
/// build connects to the validated `*.discord.media`.
fn connect_url(session: &VoiceSession, server_id: u64) -> String {
    #[cfg(any(test, feature = "mock"))]
    if let Some(url) = seam::URL.with_borrow(Clone::clone) {
        return url;
    }
    #[cfg(any(test, feature = "mock"))]
    if let Some(url) = seam::MOCK.get().and_then(|m| (m.url)(server_id)) {
        return url;
    }
    let _ = server_id;
    session.url().to_owned()
}

/// Test seams: the mock server's URL and fake devices, taken once.
#[cfg(any(test, feature = "mock"))]
pub(crate) mod seam {
    use std::cell::RefCell;

    use crate::audio::{Capture, Playback};

    thread_local! {
        pub static URL: RefCell<Option<String>> = const { RefCell::new(None) };
        pub static CAPTURE: RefCell<Option<Capture>> = const { RefCell::new(None) };
        pub static PLAYBACK: RefCell<Option<Playback>> = const { RefCell::new(None) };
    }

    /// The app mock: one fake voice server per `server_id` and fake
    /// devices, for every session of the process (set once, before the
    /// network thread starts). Tests use the thread-locals above.
    pub struct Mock {
        pub url: Box<dyn Fn(u64) -> Option<String> + Send + Sync>,
        pub capture: Option<fn() -> Capture>,
        pub playback: Option<fn() -> Playback>,
    }

    pub static MOCK: std::sync::OnceLock<Mock> = std::sync::OnceLock::new();
}

async fn open_input(devices: &mut Devices) -> Result<(), DeviceLost> {
    #[cfg(any(test, feature = "mock"))]
    if let Some(capture) = seam::CAPTURE.take() {
        devices.capture = Some(capture);
        return Ok(());
    }
    #[cfg(any(test, feature = "mock"))]
    if let Some(capture) = seam::MOCK.get().and_then(|m| m.capture) {
        devices.capture = Some(capture());
        return Ok(());
    }
    devices.open_input().await
}

async fn open_output(devices: &mut Devices) -> Result<(), DeviceLost> {
    #[cfg(any(test, feature = "mock"))]
    if let Some(playback) = seam::PLAYBACK.take() {
        devices.playback = Some(playback);
        return Ok(());
    }
    #[cfg(any(test, feature = "mock"))]
    if let Some(playback) = seam::MOCK.get().and_then(|m| m.playback) {
        devices.playback = Some(playback());
        return Ok(());
    }
    devices.open_output().await
}

/// The close reason, short and printable (Discord writes plain text).
fn short_reason(reason: &str) -> String {
    reason
        .chars()
        .filter(|c| !c.is_control())
        .take(120)
        .collect()
}

fn terminal(actions: Vec<VoiceAction>) -> Terminal {
    actions
        .into_iter()
        .find_map(|a| match a {
            VoiceAction::Resume => Some(Terminal::Resume),
            VoiceAction::Reconnect => Some(Terminal::Reconnect { counted: true }),
            VoiceAction::Fatal(reason) => Some(Terminal::Fatal(reason)),
            _ => None,
        })
        .unwrap_or(Terminal::Reconnect { counted: false })
}

/// A picture the decode helper finished (see [`Receiver::next_decoded`]).
async fn decoded_next(rx: Option<&mut Receiver>) -> Received {
    match rx {
        #[cfg(windows)]
        Some(rx) => rx.next_decoded().await,
        _ => std::future::pending().await,
    }
}

async fn share_next(out: Option<&mut VideoOut>) -> ShareNext {
    match out {
        Some(out) => out.share.next().await,
        None => std::future::pending().await,
    }
}

#[derive(Deserialize)]
struct Ack {
    op: u8,
    #[serde(default)]
    d: Option<AckData>,
}

#[derive(Deserialize)]
struct AckData {
    t: u64,
}

/// Round trip of a heartbeat whose nonce is its send time in Unix ms.
/// The ping from an op 6, only when it answers the beat we are waiting for
/// (E08): any other op 6 changes nothing on screen.
fn heartbeat_ack(text: &str, pending: &mut Option<u64>) -> Option<u32> {
    let ack: Ack = serde_json::from_str(text).ok()?;
    let sent = (ack.op == 6).then_some(ack.d?.t)?;
    if *pending != Some(sent) {
        return None;
    }
    *pending = None;
    u32::try_from(now_ms().checked_sub(sent)?).ok()
}

/// Op 12 for a chosen Go Live quality.
fn announced(quality: crate::video_quality::Quality) -> dl_voice::protocol::VideoLimits {
    let q = quality.effective();
    dl_voice::protocol::VideoLimits {
        max_bitrate: q.kbps * 1500,
        max_framerate: q.fps,
        width: q.width,
        height: q.height,
    }
}

async fn recv(udp: Option<&UdpSocket>, buf: &mut [u8]) -> std::io::Result<usize> {
    match udp {
        Some(udp) => udp.recv(buf).await,
        None => std::future::pending().await,
    }
}

enum Wake {
    Ws(Option<Result<WsMessage, tokio_tungstenite::tungstenite::Error>>),
    Beat,
    Udp(std::io::Result<usize>),
    Tick,
    Flags,
    ResumeDeadline,
    Keepalive,
    Video,
    VideoTick,
    Share(ShareNext),
    ShareChange,
    Started(Result<Sharing, StartFailed>),
    Decoded(Received),
}

async fn connection(
    mut ws: Ws,
    session: &mut VoiceSession,
    call: &mut Call<'_>,
    watches: Watches<'_>,
    mut resuming: bool,
) -> Terminal {
    let Watches { flags, video } = watches;
    call.close_code = None;
    vlog::line(if resuming {
        "WebSocket de voz abierto (reanudando)"
    } else {
        "WebSocket de voz abierto"
    });
    let beat = tokio::time::sleep(Duration::from_secs(86_400));
    tokio::pin!(beat);
    let mut beat_armed = false;
    let resume_deadline = tokio::time::sleep(RESUME_TIMEOUT);
    tokio::pin!(resume_deadline);
    let setup_deadline = tokio::time::sleep(SETUP_TIMEOUT);
    tokio::pin!(setup_deadline);
    let mut tick = tokio::time::interval(FRAME);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut keepalive = tokio::time::interval(KEEPALIVE);
    keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut video_tick = tokio::time::interval(VIDEO_TICK);
    video_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut flags_alive = true;
    let mut video_alive = true;
    let mut buf = [0u8; MAX_DATAGRAM];
    let mut queue: VecDeque<VoiceAction> = VecDeque::new();
    loop {
        // A Go Live session has no audio to mix.
        let media = call.transport.is_some() && call.kind == Kind::Voice;
        let decoding = call.rx.is_some() || call.out.is_some();
        let screen = call
            .out
            .as_ref()
            .is_some_and(|o| o.target == ShareTarget::Screen);
        let wake = tokio::select! {
            msg = ws.next() => Wake::Ws(msg),
            () = &mut beat, if beat_armed => Wake::Beat,
            r = recv(call.udp.as_ref(), &mut buf) => Wake::Udp(r),
            _ = tick.tick(), if media => Wake::Tick,
            r = flags.changed(), if flags_alive => {
                flags_alive = r.is_ok();
                Wake::Flags
            }
            () = &mut resume_deadline, if resuming => Wake::ResumeDeadline,
            () = &mut setup_deadline, if !resuming && call.transport.is_none() => {
                vlog::line("el servidor no completó la conexión a tiempo");
                return Terminal::Reconnect { counted: false };
            }
            _ = keepalive.tick(), if call.udp.is_some() => Wake::Keepalive,
            r = video.changed(), if video_alive => {
                video_alive = r.is_ok();
                Wake::Video
            }
            _ = video_tick.tick(), if decoding => Wake::VideoTick,
            () = crate::video_quality::live_change(), if screen => Wake::ShareChange,
            next = share_next(call.out.as_mut()) => Wake::Share(next),
            pic = decoded_next(call.rx.as_mut()) => Wake::Decoded(pic),
            started = async { (&mut call.starting.as_mut().expect("guarded").task).await },
                if call.starting.is_some() => Wake::Started(started),
        };
        match wake {
            Wake::Ws(Some(Ok(WsMessage::Text(text)))) => {
                if let Some(ping) = heartbeat_ack(&text, &mut call.beat_sent) {
                    if !call.udp_ping.fresh(std::time::Instant::now()) {
                        call.ping_ms = ping;
                    }
                    call.announce();
                }
                queue.extend(session.on_text(&text));
            }
            Wake::Ws(Some(Ok(WsMessage::Binary(bytes)))) => queue.extend(session.on_binary(&bytes)),
            Wake::Ws(Some(Ok(WsMessage::Close(frame)))) => {
                let frame_reason = frame.as_ref().map(|f| short_reason(&f.reason));
                let code = frame.map(|f| u16::from(f.code));
                call.close_code = code;
                vlog::line(&format!(
                    "Discord cerró el WebSocket: código {code:?}, motivo {:?}",
                    frame_reason
                ));
                queue.extend(session.on_close(code));
            }
            Wake::Ws(Some(Ok(_))) => {}
            Wake::Ws(Some(Err(_)) | None) => queue.extend(session.on_close(None)),
            Wake::Beat => {
                beat_armed = false;
                let now = now_ms();
                call.beat_sent = Some(now);
                queue.extend(session.on_heartbeat_due(now));
            }
            Wake::Udp(Ok(len)) => call.on_datagram(&buf[..len]),
            Wake::Udp(Err(_)) => {}
            Wake::Tick => {
                if call.devices.reopen_for_echo() {
                    call.devices.close_input();
                    if call
                        .outgoing
                        .as_mut()
                        .is_some_and(|out| out.set_format(None))
                    {
                        queue.push_back(protocol::speaking(call.ssrc, false));
                    }
                    call.apply_devices().await;
                }
                // On a talk spurt the packets wait in `Outgoing` until this
                // op 5 is out (see the flush after the queue).
                if let Some(active) = call.tick() {
                    queue.push_back(protocol::speaking(call.ssrc, active));
                }
                if dave_stalled(
                    call.e2ee.is_e2ee_active(),
                    call.incoming.has_peers(),
                    call.dave_progress.map(|t| t.elapsed()),
                ) {
                    vlog::line("el cifrado DAVE no avanzó a tiempo");
                    return Terminal::Reconnect { counted: false };
                }
            }
            Wake::Flags => {
                let new = *flags.borrow_and_update();
                if call.set_flags(new).await {
                    queue.push_back(protocol::speaking(call.ssrc, false));
                }
            }
            Wake::Keepalive => call.send_keepalive(),
            Wake::Video => {
                let new = *video.borrow_and_update();
                queue.extend(call.set_video(new, session));
            }
            Wake::VideoTick => call.video_tick(),
            Wake::Decoded(pic) => call.show_decoded(pic),
            Wake::Share(ShareNext::Frame(frame)) => {
                call.send_frame(frame.ts, &frame.data, frame.keyframe)
            }
            Wake::Share(ShareNext::Extra(Extra::Audio { ts, data })) => {
                queue.extend(call.share_audio(ts, &data));
            }
            Wake::Share(ShareNext::Extra(Extra::Note(note))) => {
                queue.extend(call.share_note(note, session));
            }
            Wake::Share(ShareNext::Extra(Extra::Stats(target, info))) => {
                if let Some(out) = &mut call.out {
                    if out.target == ShareTarget::Screen {
                        crate::video_quality::NETWORK_REDUCED
                            .store(info[4] & 2 != 0, std::sync::atomic::Ordering::Relaxed);
                    }
                    if call_stats::watching_video() {
                        out.info = Some((target, info));
                    }
                }
            }
            Wake::Share(ShareNext::Extra(Extra::Preview(rgb))) => {
                (call.emit)(UiUpdate::CameraPreview(rgb));
            }
            Wake::ShareChange => queue.extend(call.share_change()),
            Wake::Share(ShareNext::Stopped(reason)) => {
                queue.extend(call.share_stopped(&reason, session));
                if call.kind != Kind::Voice {
                    return Terminal::Closed;
                }
            }
            Wake::Started(share) => {
                let ok = share.is_ok();
                queue.extend(call.started(share, session));
                if !ok && call.kind != Kind::Voice {
                    return Terminal::Closed;
                }
            }
            Wake::ResumeDeadline => {
                resuming = false;
                queue.extend(session.on_resume_timeout());
            }
        }
        while let Some(action) = queue.pop_front() {
            match action {
                VoiceAction::SendText(text) => {
                    let sent = tokio::time::timeout(SEND_TIMEOUT, ws.send(WsMessage::text(text)));
                    if !matches!(sent.await, Ok(Ok(()))) {
                        queue.extend(session.on_close(None));
                    }
                }
                VoiceAction::SendBinary(bytes) => {
                    let sent =
                        tokio::time::timeout(SEND_TIMEOUT, ws.send(WsMessage::binary(bytes)));
                    if !matches!(sent.await, Ok(Ok(()))) {
                        queue.extend(session.on_close(None));
                    }
                }
                VoiceAction::Ready {
                    ssrc,
                    ip,
                    port,
                    ref modes,
                    ..
                } => {
                    vlog::line(&format!("READY (op 2): modos {modes:?}"));
                    let Some((udp, address, port)) = discover(ip, port, ssrc, session).await else {
                        vlog::line("falló el descubrimiento de IP por UDP");
                        return Terminal::Reconnect { counted: false };
                    };
                    // A Go Live session never sends the microphone.
                    let outgoing = Outgoing::new(ssrc).filter(|_| call.kind == Kind::Voice);
                    if outgoing.is_none() && call.kind == Kind::Voice {
                        return Terminal::Reconnect { counted: false };
                    }
                    call.udp = Some(udp);
                    call.ssrc = ssrc;
                    call.outgoing = outgoing;
                    queue.extend(session.select_protocol(address, port));
                }
                VoiceAction::SessionDescription {
                    mode,
                    secret_key,
                    dave_version,
                    ..
                } => {
                    // E04: one description per session. Another would
                    // restart the nonce counter on the same key and run
                    // the video start (and a helper launch) again.
                    if call.udp.is_none() || call.transport.is_some() {
                        continue;
                    }
                    vlog::line(&format!(
                        "SESSION_DESCRIPTION (op 4): modo {mode}, DAVE v{dave_version}"
                    ));
                    let Some(transport) = Transport::new(mode, secret_key) else {
                        return Terminal::Fatal(VoiceFatal::UnknownEncryptionMode);
                    };
                    call.transport = Some(transport);
                    // Discord wants an op 5 before any audio from this SSRC.
                    queue.push_back(protocol::speaking(call.ssrc, false));
                    queue.extend(call.e2ee.on_session_description(dave_version));
                    call.dave_progress = Some(std::time::Instant::now());
                    call.on_connected().await;
                    queue.extend(call.start_video(session));
                    // I8: our Go Live with nothing to send (no SSRC from
                    // Discord) ends, so the manager frees its slot.
                    if matches!(call.kind, Kind::Stream { watch: None, .. })
                        && call.starting.is_none()
                        && call.out.is_none()
                    {
                        return Terminal::Closed;
                    }
                }
                VoiceAction::Speaking { user, ssrc } => {
                    call.map_audio(ssrc, user);
                }
                VoiceAction::ClientDisconnect { user } => {
                    call.e2ee.on_client_disconnect(user);
                    call.incoming.remove_user(user);
                    call.publish_speaking(true);
                    queue.extend(call.refocus(session, true));
                }
                // The session already updated its table of video sources.
                VoiceAction::Video {
                    user,
                    audio,
                    streams,
                } => {
                    // Whoever was already here does not repeat op 5: the
                    // sound of a Go Live is only known from this.
                    if let Some(ssrc) = audio {
                        call.map_audio(ssrc, user);
                    }
                    call.log_source(user, streams.len());
                    queue.extend(call.refocus(session, true));
                }
                VoiceAction::Dave(event) => {
                    call.dave_progress = Some(std::time::Instant::now());
                    queue.extend(call.e2ee.handle(event));
                    if call.connected && call.e2ee.privacy_code() != call.privacy {
                        call.announce();
                    }
                }
                VoiceAction::Resume => return Terminal::Resume,
                VoiceAction::Reconnect => return Terminal::Reconnect { counted: true },
                VoiceAction::Fatal(reason) => return Terminal::Fatal(reason),
                // Nunca enviar con un formato distinto del negociado.
                VoiceAction::SessionUpdate {
                    video_codec: Some(_),
                    ..
                } if call
                    .out
                    .as_ref()
                    .is_some_and(|o| Some(o.sender.codec) != session.encoder())
                    || call
                        .starting
                        .as_ref()
                        .is_some_and(|o| Some(o.codec) != session.encoder()) =>
                {
                    queue.extend(call.codec_refused(session));
                    if call.kind != Kind::Voice {
                        return Terminal::Closed;
                    }
                }
                VoiceAction::SessionUpdate { .. } => {}
            }
        }
        call.flush_held();
        if !beat_armed && let Some(interval) = session.heartbeat_interval() {
            let now = tokio::time::Instant::now();
            beat.as_mut()
                .reset(now.checked_add(interval).unwrap_or(now));
            beat_armed = true;
        }
    }
}

/// A Go Live keyframe at 2K60 is a burst of a few hundred packets sent with
/// `try_send`: a 1 MiB send buffer (kernel memory, not ours) keeps it from
/// being dropped. The default stays if Windows refuses.
fn wide_send_buffer(udp: &UdpSocket) {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawSocket;
        use windows_sys::Win32::Networking::WinSock::{SO_SNDBUF, SOL_SOCKET, setsockopt};
        let size: i32 = 1024 * 1024;
        // SAFETY: socket abierto; el valor es un i32 vivo durante la llamada.
        let _ = unsafe {
            setsockopt(
                udp.as_raw_socket() as usize,
                SOL_SOCKET,
                SO_SNDBUF,
                (&raw const size).cast(),
                size_of::<i32>() as i32,
            )
        };
    }
    #[cfg(not(windows))]
    let _ = udp;
}

/// UDP socket towards the voice server plus our external address. The
/// reply must answer our own SSRC.
async fn discover(
    ip: IpAddr,
    port: u16,
    ssrc: u32,
    session: &VoiceSession,
) -> Option<(UdpSocket, IpAddr, u16)> {
    let local: SocketAddr = match ip {
        IpAddr::V4(_) => (Ipv4Addr::UNSPECIFIED, 0).into(),
        IpAddr::V6(_) => (Ipv6Addr::UNSPECIFIED, 0).into(),
    };
    let udp = UdpSocket::bind(local).await.ok()?;
    wide_send_buffer(&udp);
    udp.connect((ip, port)).await.ok()?;
    let request = ip_discovery_request(ssrc);
    let mut reply = [0u8; 74];
    for _ in 0..DISCOVERY_TRIES {
        udp.send(&request).await.ok()?;
        let Ok(Ok(len)) = tokio::time::timeout(DISCOVERY_WAIT, udp.recv(&mut reply)).await else {
            continue;
        };
        if let Some(found) = discovery_reply(&reply[..len], ssrc, |p| session.parse_ip_discovery(p))
        {
            return Some((udp, found.0, found.1));
        }
    }
    None
}

fn keepalive_packet(counter: u32) -> [u8; 8] {
    let mut packet = [0; 8];
    packet[..4].copy_from_slice(&counter.to_le_bytes());
    packet
}

impl Drop for Call<'_> {
    fn drop(&mut self) {
        if self.kind == Kind::Voice {
            crate::duck::speaking(false);
        }
        if self.kind == Kind::Voice && self.shared.active.get() == self.channel {
            self.shared.active.set(0);
        }
        if self.kind == Kind::Voice {
            call_stats::publish(call_stats::Stats::default());
            call_stats::publish_levels(Vec::clear);
        }
        self.leave_sound();
        if let Kind::Stream {
            server_id,
            watch: Some(_),
        } = self.kind
        {
            let mut sound = self.shared.stream_sound.borrow_mut();
            if sound.as_ref().is_some_and(|s| s.0 == server_id) {
                *sound = None;
            }
        }
        // Dropping `out` stops the helper on another thread; a launch still
        // starting is dropped too (A1 review C4): either way it is off.
        let target = self
            .out
            .as_ref()
            .map(|o| o.target)
            .or(self.starting.as_ref().map(|s| s.target));
        if let Some(target) = target {
            (self.emit)(UiUpdate::Sharing { target, on: false });
        }
    }
}

/// The sound for a change of our flags: deafening wins over muting (it
/// mutes too), and a mute change while deafened makes none.
fn flags_cue(old: Flags, new: Flags) -> Option<Cue> {
    if old.deaf != new.deaf {
        Some(if new.deaf { Cue::Deafen } else { Cue::Undeafen })
    } else if old.mute != new.mute && !new.deaf {
        Some(if new.mute { Cue::Mute } else { Cue::Unmute })
    } else {
        None
    }
}

/// `parse`: the session's address policy (E17: no local or special
/// addresses, except against the local fake server in tests).
fn discovery_reply(
    packet: &[u8],
    ssrc: u32,
    parse: impl FnOnce(&[u8]) -> Option<(IpAddr, u16)>,
) -> Option<(IpAddr, u16)> {
    let answered = packet.get(4..8)?;
    if answered != ssrc.to_be_bytes() {
        return None;
    }
    parse(packet)
}

impl Call<'_> {
    async fn on_connected(&mut self) {
        self.connected = true;
        if let Kind::Stream {
            server_id,
            watch: Some(_),
        } = self.kind
        {
            *self.shared.stream_sound.borrow_mut() = Some((server_id, Incoming::of_stream()));
        }
        if self.kind != Kind::Voice {
            return;
        }
        self.shared.active.set(self.channel);
        self.apply_devices().await;
        self.announce();
        if ANNOUNCED.swap(self.channel, std::sync::atomic::Ordering::Relaxed) != self.channel {
            self.cue(Cue::Join);
        }
    }

    /// `ssrc` is `user`'s sound, in the call or in the Go Live we watch.
    fn map_audio(&mut self, ssrc: u32, user: u64) {
        self.e2ee.on_speaking(user, ssrc);
        match self.kind {
            Kind::Voice => self.incoming.add(ssrc, user),
            Kind::Stream { .. } => {
                if let Some((_, sound)) = &mut *self.shared.stream_sound.borrow_mut() {
                    sound.add(ssrc, user);
                }
            }
        }
    }

    /// One line when the video we want is announced, changes or goes off.
    fn log_source(&mut self, user: u64, layers: usize) {
        if self.wanted_user() != Some(user) || self.announced == Some((user, layers)) {
            return;
        }
        self.announced = Some((user, layers));
        let what = self.video_kind();
        vlog::line(&match layers {
            0 => format!("vídeo ({what}): fuente apagada"),
            n => format!("vídeo ({what}): fuente anunciada, {n} capas"),
        });
    }

    fn video_kind(&self) -> &'static str {
        if self.kind == Kind::Voice {
            t!("cámara")
        } else {
            "directo"
        }
    }

    /// Starts a call sound if they are on (only voice sessions have
    /// speakers).
    fn cue(&mut self, cue: Cue) {
        if self.kind == Kind::Voice && audio_prefs::cue_gain().is_some() {
            self.cues.play(cue);
        }
    }

    /// Hanging up (or a lost call): the leave sound goes into the ring now
    /// and the speakers close once it has played. A reconnect is quiet.
    fn leave_sound(&mut self) {
        if self.kind != Kind::Voice || self.quiet || !self.connected {
            return;
        }
        let _ = ANNOUNCED.compare_exchange(
            self.channel,
            0,
            std::sync::atomic::Ordering::Relaxed,
            std::sync::atomic::Ordering::Relaxed,
        );
        let (Some(gain), Some(output), Some(playback)) = (
            audio_prefs::cue_gain(),
            &mut self.output,
            &mut self.devices.playback,
        ) else {
            return;
        };
        if calls::hang_up(gain) {
            return;
        }
        self.cues.play(Cue::Leave);
        while self.cues.playing() {
            let mut mix = [0.; 2 * dl_voice::FRAME_SAMPLES];
            self.cues.mix_into(&mut mix, gain);
            output.push(&mix, playback);
        }
        let linger = Duration::from_millis(u64::from(Cue::Leave.millis())) + CUE_TAIL;
        self.devices.close_output_after(linger);
    }

    /// Packets of a talk spurt held back until its op 5 went out.
    fn flush_held(&mut self) {
        if let (Some(out), Some(udp)) = (&mut self.outgoing, &self.udp) {
            out.flush(|p| {
                let _ = udp.try_send(p);
            });
        }
        if let (Some(audio), Some(udp)) =
            (self.out.as_mut().and_then(|o| o.audio.as_mut()), &self.udp)
        {
            audio.flush(|p| {
                let _ = udp.try_send(p);
            });
        }
    }

    /// 8 bytes with a little-endian counter, like the official client.
    fn send_keepalive(&mut self) {
        if let Some(udp) = &self.udp {
            let packet = keepalive_packet(self.keepalive);
            if udp.try_send(&packet).is_ok() {
                self.udp_ping.sent(packet, std::time::Instant::now());
            }
            self.keepalive = self.keepalive.wrapping_add(1);
        }
    }

    /// VoiceConnected with the current ping and DAVE privacy code.
    fn announce(&mut self) {
        if !self.connected || self.kind != Kind::Voice {
            return;
        }
        self.privacy = self.e2ee.privacy_code();
        (self.emit)(UiUpdate::VoiceConnected {
            channel: self.channel,
            ping_ms: self.ping_ms,
            privacy_code: self.privacy.clone().map(crate::bridge::PrivacyCode),
        });
    }

    /// Opens or closes the devices for the current flags. The microphone is
    /// only captured while connected and not muted (deaf implies muted).
    async fn apply_devices(&mut self) {
        if !self.connected || self.kind != Kind::Voice {
            return;
        }
        let want_input = !(self.flags.mute || self.flags.deaf);
        let want_output = !self.flags.deaf;
        if want_input && self.devices.capture.is_none() {
            if let Err(lost) = open_input(&mut self.devices).await {
                // A2-01: a chosen microphone that is gone is not replaced.
                let text = if crate::audio::take_input_missing() {
                    t!(MIC_MISSING).to_owned()
                } else {
                    t!(&lost.to_string()).to_owned()
                };
                (self.emit)(UiUpdate::Error(text));
            }
            let format = self.devices.capture.as_ref().map(|c| (c.rate, c.channels));
            if let Some(out) = &mut self.outgoing {
                out.set_format(format);
            }
        } else if !want_input {
            self.devices.close_input();
        }
        if want_output && self.devices.playback.is_none() {
            if let Err(lost) = open_output(&mut self.devices).await {
                let text = if crate::audio::take_output_missing() {
                    t!(SPEAKERS_MISSING).to_owned()
                } else {
                    t!(&lost.to_string()).to_owned()
                };
                (self.emit)(UiUpdate::Error(text));
            }
            self.output = self
                .devices
                .playback
                .as_ref()
                .and_then(|p| Output::new(p.rate, p.channels));
        } else if !want_output && !(self.cues.playing() && self.output.is_some()) {
            // Deafening with its sound still playing: `tick` closes the
            // speakers when it ends.
            self.devices.close_output();
            self.output = None;
        }
    }

    /// Returns whether op 5 «not speaking» must be sent.
    async fn set_flags(&mut self, flags: Flags) -> bool {
        if self.connected
            && let Some(cue) = flags_cue(self.flags, flags)
        {
            self.cue(cue);
        }
        if self.flags.deaf != flags.deaf {
            self.incoming.restart_loss();
        }
        self.flags = flags;
        let muted = flags.mute || flags.deaf;
        let stop_speaking = muted
            && self
                .outgoing
                .as_mut()
                .is_some_and(|out| out.set_format(None));
        self.apply_devices().await;
        self.publish_speaking(false);
        stop_speaking
    }

    /// Every second in a connected call: ping and loss for the window.
    fn publish_stats(&mut self) {
        let now = std::time::Instant::now();
        let due = self
            .stats_at
            .is_none_or(|t| now.duration_since(t) >= Duration::from_secs(1));
        if self.kind != Kind::Voice || !self.connected || !due {
            return;
        }
        self.stats_at = Some(now);
        call_stats::publish(call_stats::Stats {
            ping_ms: (self.ping_ms > 0).then_some(self.ping_ms),
            loss_permille: self.incoming.loss_second(),
        });
    }

    /// Every 100 ms, while the window draws the rings: each person's volume.
    fn publish_levels(&mut self) {
        self.level_ticks = self.level_ticks.wrapping_add(1);
        if self.level_ticks < 5 {
            return;
        }
        self.level_ticks = 0;
        if self.kind != Kind::Voice || !call_stats::levels_watched() {
            return;
        }
        let mine = self
            .outgoing
            .as_mut()
            .filter(|o| o.speaking())
            .map(|o| (self.me, o.take_level()));
        let incoming = &mut self.incoming;
        call_stats::publish_levels(|out| {
            incoming.take_levels(out);
            out.extend(mine);
        });
    }

    fn on_datagram(&mut self, packet: &[u8]) {
        // Our keepalive echoed back (no RTP or RTCP of ours is this short).
        if packet.len() == 8 {
            if let Some(ms) = self.udp_ping.echo(packet, std::time::Instant::now()) {
                self.ping_ms = ms;
            }
            return;
        }
        let Some(transport) = &mut self.transport else {
            return;
        };
        if rtcp::is_rtcp(packet) {
            // Feedback about our own stream: PLI and NACK. E01: without
            // DAVE protection nothing goes out again, not even over RTX.
            if !self.e2ee.is_e2ee_active() {
                return;
            }
            let (Some(out), Some(udp)) = (&mut self.out, &self.udp) else {
                return;
            };
            if transport.open_rtcp(packet, &mut self.rtcp).is_none() {
                return;
            }
            let plain = std::mem::take(&mut self.rtcp);
            if let Some(loss) = rtcp::report_loss(&plain, out.ssrc) {
                out.report = Some((std::time::Instant::now(), loss));
            }
            let wanted = out.sender.on_rtcp(&plain, transport, |p| {
                let _ = udp.try_send(p);
            });
            self.rtcp = plain;
            if wanted {
                out.share.request_keyframe();
            }
            return;
        }
        let video = matches!(packet.get(1).map(|b| b & 0x7f), Some(rtp::H264 | rtp::RTX));
        if !video {
            if self.kind == Kind::Voice {
                self.incoming
                    .packet(packet, transport, Some(&mut self.e2ee));
            } else if let Some((_, sound)) = &mut *self.shared.stream_sound.borrow_mut()
                && sound.packet(packet, transport, Some(&mut self.e2ee))
                && !std::mem::replace(&mut self.heard, true)
            {
                vlog::line("vídeo (directo): llega el sonido");
            }
            return;
        }
        let Some(rx) = self.rx.as_mut().filter(|rx| rx.owns(packet)) else {
            return;
        };
        let user = rx.user;
        let stream = self.kind != Kind::Voice;
        match rx.on_packet(packet, transport, &mut self.e2ee) {
            Some(Received::Picture(frame)) => (self.emit)(UiUpdate::VideoFrame {
                user,
                stream,
                info: rx.info(),
                frame: VideoFrame(frame),
            }),
            Some(Received::Unsupported) => {
                (self.emit)(UiUpdate::VideoUnsupported { user, stream });
            }
            None => {}
        }
    }

    /// A picture from the decode helper, for the window.
    fn show_decoded(&mut self, received: Received) {
        let Some(rx) = &self.rx else {
            return;
        };
        let (user, stream) = (rx.user, self.kind != Kind::Voice);
        if let Received::Picture(frame) = received {
            (self.emit)(UiUpdate::VideoFrame {
                user,
                stream,
                info: rx.info(),
                frame: VideoFrame(frame),
            });
        }
    }

    /// Whose video this session decodes: the focused camera, or the
    /// streamer of the Go Live we watch.
    fn wanted_user(&self) -> Option<u64> {
        match self.kind {
            Kind::Voice => self.video.focus,
            Kind::Stream { watch, .. } => watch,
        }
    }

    /// Opens the receiver for the wanted stream (dropping the old decoder
    /// first) and asks the SFU for it with op 15. `table`: the sources
    /// changed, so op 15 goes out again even with the same focus.
    fn refocus(&mut self, session: &VoiceSession, table: bool) -> Vec<VoiceAction> {
        if !self.connected {
            return Vec::new();
        }
        let wanted = self
            .wanted_user()
            .and_then(|user| Some((user, session.video_of(user)?)));
        let same = match (&self.rx, wanted) {
            (Some(rx), Some((user, stream))) => rx.user == user && rx.stream == stream,
            (None, None) => true,
            _ => false,
        };
        if !same {
            // Free the old decoder and its pool before opening another.
            self.rx = None;
            self.rx = wanted.map(|(user, stream)| {
                Receiver::new(
                    self.ssrc,
                    user,
                    stream,
                    self.video.panel,
                    self.decode.clone(),
                )
                .of_stream(self.kind != Kind::Voice)
            });
            if let Some(rx) = &self.rx {
                let rank = session
                    .video_source(rx.stream.ssrc)
                    .map_or(0, |source| source.rank);
                vlog::line(&format!(
                    "vídeo ({}): se pide la capa {} a {}×{}",
                    self.video_kind(),
                    rank + 1,
                    self.video.panel.0,
                    self.video.panel.1
                ));
            }
        }
        if same && !table {
            return Vec::new();
        }
        let (w, h) = self.video.panel;
        let wants = session.focus_video(
            self.rx.as_ref().map(|rx| rx.stream.ssrc),
            w.saturating_mul(h),
        );
        // E08: repeated op 12s or unknown leaves that change nothing send
        // nothing.
        if let VoiceAction::SendText(text) = &wants {
            let value = serde_json::from_str::<serde_json::Value>(text).ok();
            if value.is_some() && value == self.wants {
                return Vec::new();
            }
            self.wants = value;
        }
        vec![wants]
    }

    /// Session Description: focus and our camera or screen.
    fn start_video(&mut self, session: &VoiceSession) -> Vec<VoiceAction> {
        let mut actions = self.refocus(session, true);
        match self.kind {
            Kind::Voice => actions.extend(self.set_camera(self.video.camera, session)),
            Kind::Stream { watch: None, .. } => {
                actions.extend(self.start_share(ShareTarget::Screen, session));
            }
            Kind::Stream { .. } => {}
        }
        actions
    }

    /// New wishes from the UI: focus, panel size, camera.
    fn set_video(&mut self, video: VideoCtl, session: &VoiceSession) -> Vec<VoiceAction> {
        let old = std::mem::replace(&mut self.video, video);
        if let Some(rx) = &mut self.rx
            && old.panel != video.panel
        {
            rx.set_panel(video.panel);
        }
        // A new size goes in op 15 too: the SFU picks the layer with it.
        let mut actions = self.refocus(session, old.panel != video.panel);
        // Only a new wish from the user (re)starts or stops the camera.
        if self.kind == Kind::Voice
            && (old.camera != video.camera || old.camera_wish != video.camera_wish)
        {
            actions.extend(self.set_camera(video.camera, session));
        }
        actions
    }

    fn set_camera(&mut self, on: bool, session: &VoiceSession) -> Vec<VoiceAction> {
        let mut active = self.out.is_some() || self.starting.is_some();
        // Another camera was chosen: the helper opens it from scratch.
        if on && active && self.camera_used != crate::cameras::chosen() {
            self.starting = None;
            self.out = None;
            active = false;
        }
        if on == active || !self.connected {
            return Vec::new();
        }
        if on {
            return self.start_share(ShareTarget::Camera, session);
        }
        // A launch still running is dropped: its helper dies with it.
        self.starting = None;
        self.out = None;
        (self.emit)(UiUpdate::Sharing {
            target: ShareTarget::Camera,
            on: false,
        });
        session.set_video(false).into_iter().collect()
    }

    /// Starts the capture helper  and op 12.
    fn start_share(&mut self, target: ShareTarget, session: &VoiceSession) -> Vec<VoiceAction> {
        // One helper per share: a launch already running or done stays.
        if self.starting.is_some() || self.out.is_some() {
            return Vec::new();
        }
        let Some(stream) = session.local_video() else {
            (self.emit)(UiUpdate::Error(
                t!("Discord no asignó un canal de vídeo a esta llamada.").into(),
            ));
            return self.share_failed(target);
        };
        let kind = match target {
            ShareTarget::Screen => ShareKind::Screen,
            ShareTarget::Camera => {
                self.camera_used = crate::cameras::chosen();
                ShareKind::Camera
            }
        };
        let Some(codec) = session.encoder() else {
            (self.emit)(UiUpdate::Error(
                t!("Discord eligió un códec que no se puede enviar con DAVE.").into(),
            ));
            return self.share_failed(target);
        };
        self.starting = Some(Starting {
            codec,
            target,
            stream,
            shown: Shown::wanted(),
            audio_on: crate::video_quality::audio_on(),
            task: Box::pin(Sharing::start_codec(kind, codec as u8)),
        });
        // Shown as on while it starts, so the next click can cancel it.
        (self.emit)(UiUpdate::Sharing { target, on: true });
        Vec::new()
    }

    /// The helper launch finished: send from now on, or report it.
    fn started(
        &mut self,
        share: Result<Sharing, StartFailed>,
        session: &VoiceSession,
    ) -> Vec<VoiceAction> {
        let Some(Starting {
            codec,
            target,
            stream,
            shown,
            audio_on,
            ..
        }) = self.starting.take()
        else {
            return Vec::new();
        };
        let share = match share {
            Ok(share) => share,
            Err(why) => {
                let text = match why {
                    StartFailed::Failed(reason) => {
                        tf!("No se pudo iniciar el auxiliar de vídeo: {}.", reason)
                    }
                };
                vlog::line(&format!("vídeo: no arrancó ({text})"));
                (self.emit)(UiUpdate::Error(text));
                return self.share_failed(target);
            }
        };
        let quality = shown.quality;
        let mut window = None;
        let asked = match target {
            ShareTarget::Screen => {
                window = shown.window();
                vlog::line(&format!(
                    "vídeo: {} a {}",
                    if window.is_some() {
                        "ventana"
                    } else {
                        "pantalla"
                    },
                    quality.label()
                ));
                quality.effective().fps
            }
            ShareTarget::Camera => 30,
        };
        let mut sender = Sender::new(stream);
        sender.codec = codec;
        self.out = Some(VideoOut {
            ssrc: stream.ssrc,
            report: None,
            sample_at: std::time::Instant::now(),
            frames: 0,
            bytes: 0,
            blocked: false,
            info: None,
            share,
            sender,
            target,
            meter: crate::video_quality::Meter::new(asked),
            window,
            minimized: false,
            shown,
            asked: None,
            paused: false,
            wait_for_idr: false,
            next_audio_seq: 0,
            audio_on,
            audio: None,
        });
        // Something changed while the helper was starting.
        if target == ShareTarget::Screen {
            crate::video_quality::apply_live();
        }
        // El op 12 usa los mismos límites que el auxiliar.
        let limits = match target {
            ShareTarget::Screen => announced(quality),
            ShareTarget::Camera => dl_voice::protocol::VideoLimits::default(),
        };
        session.set_video_limits(limits);
        session.set_video(true).into_iter().collect()
    }

    /// Sends the helper what changed. One source order at a time: the next
    /// one goes out when the helper has answered.
    fn share_change(&mut self) -> Vec<VoiceAction> {
        let Some(out) = self.out.as_mut() else {
            return Vec::new();
        };
        let paused = crate::video_quality::paused();
        if paused != out.paused {
            if paused {
                crate::video_quality::SENDING.store(false, std::sync::atomic::Ordering::Relaxed);
            }
            out.paused = paused;
            out.share.set_paused(paused);
            if !paused {
                out.wait_for_idr = true;
                out.share.request_keyframe();
                out.meter = crate::video_quality::Meter::new(out.shown.quality.effective().fps);
            }
        }
        if let Some(audio) = &mut out.audio {
            audio.update_quality();
        }
        let wanted = Shown::wanted();
        if out.asked.is_none()
            && (wanted.source, wanted.quality) != (out.shown.source, out.shown.quality)
            && let Some(order) = wanted.order()
            && out.share.set_source(&order)
        {
            out.asked = Some(wanted);
        }
        let on = !paused && crate::video_quality::audio_on();
        if on == out.audio_on || !out.share.set_audio(on) {
            return Vec::new();
        }
        out.audio_on = on;
        vlog::line(if on {
            "vídeo: con audio"
        } else {
            "vídeo: sin audio"
        });
        if on { Vec::new() } else { self.end_audio() }
    }

    /// The shared sound stops: silence frames and op 5 off.
    fn end_audio(&mut self) -> Vec<VoiceAction> {
        let (Some(out), Some(transport), Some(udp)) =
            (&mut self.out, &mut self.transport, &self.udp)
        else {
            return Vec::new();
        };
        let Some(mut audio) = out.audio.take() else {
            return Vec::new();
        };
        let speaking = audio.finish(transport, &mut self.e2ee, |p| {
            let _ = udp.try_send(p);
        });
        // Conserva la secuencia del mismo SSRC y libera Opus durante la pausa.
        out.next_audio_seq = audio.next_sequence();
        speaking
            .map(|on| protocol::sharing_sound(self.ssrc, on))
            .into_iter()
            .collect()
    }

    /// 20 ms of the shared sound, on the Go Live connection.
    fn share_audio(&mut self, ts: u32, pcm: &[u8]) -> Option<VoiceAction> {
        let (Some(out), Some(transport), Some(udp)) =
            (&mut self.out, &mut self.transport, &self.udp)
        else {
            return None;
        };
        if !out.audio_on
            || out.target != ShareTarget::Screen
            || out.paused
            || crate::video_quality::paused()
        {
            return None;
        }
        if out.audio.is_none() {
            out.audio = ShareAudio::new(self.ssrc, out.next_audio_seq);
        }
        out.audio
            .as_mut()?
            .push(
                ts,
                pcm,
                crate::video_quality::volume(),
                transport,
                &mut self.e2ee,
                |p| {
                    let _ = udp.try_send(p);
                },
            )
            .map(|on| protocol::sharing_sound(self.ssrc, on))
    }

    /// What the helper tells while it goes on capturing.
    fn share_note(&mut self, note: Note, session: &VoiceSession) -> Vec<VoiceAction> {
        use crate::video_quality as vq;
        let Some(out) = self.out.as_mut() else {
            return Vec::new();
        };
        let mut actions = Vec::new();
        let text = match note {
            Note::Switched | Note::Kept => {
                let Some(asked) = out.asked.take() else {
                    return Vec::new();
                };
                let switched = matches!(note, Note::Switched);
                if switched {
                    vlog::line(&format!("vídeo: cambia a {}", asked.quality.label()));
                    out.window = asked.window();
                    out.minimized = false;
                    if asked.quality != out.shown.quality {
                        out.meter = vq::Meter::new(asked.quality.effective().fps);
                        session.set_video_limits(announced(asked.quality));
                        actions.extend(session.set_video(true));
                    }
                    vq::NETWORK_REDUCED.store(false, std::sync::atomic::Ordering::Relaxed);
                    out.shown = asked;
                } else {
                    vlog::line("vídeo: no se pudo cambiar de fuente");
                    // Back to what is really sent, unless the user already
                    // chose something else.
                    if Shown::wanted() == asked {
                        vq::set_source(out.shown.source);
                        vq::set_name(out.shown.name.clone());
                        vq::choose(out.shown.quality);
                    }
                }
                // Anything chosen meanwhile goes out now.
                vq::apply_live();
                // The bar shows again what is being shared.
                (self.emit)(UiUpdate::Sharing {
                    target: ShareTarget::Screen,
                    on: true,
                });
                if switched {
                    return actions;
                }
                t!(KEPT)
            }
            Note::AudioFailed => t!(AUDIO_FAILED),
            Note::Black if vq::may_be_protected(out.shown.source, &out.shown.name) => t!(PROTECTED),
            Note::Black => return actions,
            Note::Hidden => t!(HIDDEN),
            Note::Border => {
                vlog::line("vídeo: Windows no permitió quitar el borde de captura");
                return actions;
            }
        };
        vlog::line(&format!("vídeo: {text}"));
        (self.emit)(UiUpdate::Error(text.into()));
        actions
    }

    /// I8: Discord moved the call to a video codec the helper cannot make.
    fn codec_refused(&mut self, session: &VoiceSession) -> Vec<VoiceAction> {
        let target = self
            .out
            .as_ref()
            .map(|o| o.target)
            .or(self.starting.as_ref().map(|s| s.target));
        self.starting = None;
        self.out = None;
        let Some(target) = target else {
            return Vec::new();
        };
        (self.emit)(UiUpdate::Error(
            t!("La llamada cambió a un formato de vídeo no compatible; se dejó de compartir.")
                .into(),
        ));
        let mut actions = self.share_failed(target);
        actions.extend(session.set_video(false));
        actions
    }

    fn share_failed(&mut self, target: ShareTarget) -> Vec<VoiceAction> {
        (self.emit)(UiUpdate::Sharing { target, on: false });
        Vec::new()
    }

    /// The helper ended (closed window, unplugged screen or a crash): stop
    /// sending; the call goes on.
    fn share_stopped(&mut self, reason: &str, session: &VoiceSession) -> Vec<VoiceAction> {
        let Some(out) = self.out.take() else {
            return Vec::new();
        };
        vlog::line(&format!("vídeo: se dejó de compartir ({reason})"));
        // Never silent: the toast says why.
        (self.emit)(UiUpdate::Error(stopped_text(reason)));
        (self.emit)(UiUpdate::Sharing {
            target: out.target,
            on: false,
        });
        session.set_video(false).into_iter().collect()
    }

    /// One encoded frame from the helper: DAVE, RTP, transport, UDP.
    fn send_frame(&mut self, ts: u32, data: &[u8], keyframe: bool) {
        let (Some(out), Some(transport), Some(udp)) =
            (&mut self.out, &mut self.transport, &self.udp)
        else {
            return;
        };
        // También descarta lo que ya venía por el pipe al pulsar «Pausar».
        if out.target == ShareTarget::Screen {
            if out.paused || crate::video_quality::paused() {
                out.wait_for_idr = true;
                return;
            }
            if out.wait_for_idr && !keyframe {
                out.share.request_keyframe();
                return;
            }
            out.wait_for_idr = false;
        }
        #[cfg(windows)]
        if out.target == ShareTarget::Camera && out.meter.asked != out.share.camera_fps() {
            out.meter = crate::video_quality::Meter::new(out.share.camera_fps());
        }
        if !(out.target == ShareTarget::Screen
            && out.shown.quality.mode == crate::video_quality::Mode::Text)
            && let Some(m) = out.meter.frame(std::time::Instant::now())
        {
            let asked = out.meter.asked;
            vlog::line(&format!("vídeo: {:.1} fps reales de {asked}", m.fps));
            if m.warn {
                (self.emit)(UiUpdate::Error(crate::video_quality::slow_notice(m, asked)));
            }
        }
        // E01: no frame leaves without DAVE (dl-voice refuses it too); the
        // next one starts at an IDR once protection is back.
        if !self.e2ee.is_e2ee_active() {
            out.share.request_keyframe();
            return;
        }
        out.blocked |= out.share.queued();
        let sent = out
            .sender
            .send(ts, data, keyframe, transport, &mut self.e2ee, |p| {
                // Lossy anyway: a full socket buffer drops the packet.
                if udp.try_send(p).is_err() {
                    out.blocked = true;
                }
            });
        if sent && out.target == ShareTarget::Screen && !out.blocked {
            crate::video_quality::SENDING.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        if sent && call_stats::watching_video() {
            out.frames += 1;
            out.bytes += data.len() as u64;
        }
        if !sent {
            // No DAVE key yet or a frame DAVE refused: start again at an IDR.
            out.share.request_keyframe();
        }
    }

    /// Every 500 ms while decoding or sharing a window: PLI if a keyframe
    /// is missing, and RR; whether the shared window is minimized.
    fn video_tick(&mut self) {
        if let Some(out) = &mut self.out {
            out.sample(self.ping_ms);
        }
        if let Some(out) = &mut self.out
            && let Some((hwnd, pid)) = out.window
        {
            let now = crate::video_quality::minimized(hwnd, pid);
            if now && !std::mem::replace(&mut out.minimized, now) {
                vlog::line("vídeo: la ventana compartida está minimizada");
                (self.emit)(UiUpdate::Error(t!(MINIMIZED).into()));
            }
            out.minimized = now;
        }
        if let (Some(rx), Some(transport), Some(udp)) =
            (&mut self.rx, &mut self.transport, &self.udp)
        {
            rx.poll_rtcp(std::time::Instant::now(), transport, |p| {
                let _ = udp.try_send(p);
            });
        }
    }

    /// Every 20 ms: capture, playback, device loss and the speaking ring.
    /// Returns our new speaking state when it changed.
    fn tick(&mut self) -> Option<bool> {
        let mut changed = None;
        if let Some(lost) = self.devices.poll_lost() {
            (self.emit)(UiUpdate::Error(t!(&lost.to_string()).to_owned()));
            if self.devices.playback.is_none() {
                self.output = None;
            }
            if self.devices.capture.is_none()
                && let Some(out) = &mut self.outgoing
                && out.set_format(None)
            {
                changed = Some(false);
            }
        }
        if let (Some(capture), Some(out), Some(transport), Some(udp)) = (
            &mut self.devices.capture,
            &mut self.outgoing,
            &mut self.transport,
            &self.udp,
        ) {
            let e2ee = &mut self.e2ee;
            if let Some(speaking) = out.pull(&mut capture.ring, transport, Some(e2ee), |p| {
                // UDP is lossy anyway: a full socket buffer drops the packet.
                let _ = udp.try_send(p);
            }) {
                changed = Some(speaking);
            }
        }
        let deaf = self.flags.deaf;
        match (&mut self.output, &mut self.devices.playback) {
            (Some(output), Some(playback)) => {
                let cue_gain = if self.cues.playing() {
                    audio_prefs::cue_gain()
                } else {
                    None
                };
                for _ in 0..output.wanted(playback) {
                    let mut mix = self.incoming.mix(deaf);
                    if self.kind == Kind::Voice {
                        crate::soundboard::mix_into(&mut mix, deaf);
                        if let Some((_, sound)) = &mut *self.shared.stream_sound.borrow_mut() {
                            sound.mix_stream_into(&mut mix, deaf);
                        }
                    }
                    match cue_gain {
                        Some(gain) => {
                            self.cues.mix_into(&mut mix, gain);
                        }
                        None => self.cues.stop(),
                    }
                    if let Some(out) = &mut self.outgoing {
                        out.reference(&mix);
                    }
                    output.push(&mix, playback);
                }
                // Deafened, the speakers stayed open only for its sound.
                if deaf && !self.cues.playing() {
                    self.devices.close_output_after(CUE_TAIL);
                    self.output = None;
                }
            }
            // No speakers: keep the jitter buffers moving.
            _ => {
                self.incoming.mix(true);
                if let Some((_, sound)) = &mut *self.shared.stream_sound.borrow_mut() {
                    sound.mix(true);
                }
                self.cues.stop();
            }
        }
        self.publish_stats();
        self.publish_levels();
        // The store's member list changed: send it again with the rings.
        let force = self.shared.dirty.take();
        self.publish_speaking(force);
        changed
    }

    /// Sends VoiceStates for our channel when the speaking set changed.
    fn publish_speaking(&mut self, force: bool) {
        if self.kind != Kind::Voice {
            return;
        }
        self.scratch.clear();
        self.scratch.extend(self.incoming.speaking());
        if self.outgoing.as_ref().is_some_and(Outgoing::speaking) {
            self.scratch.push(self.me);
        }
        self.scratch.sort_unstable();
        if !force && self.scratch == self.speaking {
            return;
        }
        std::mem::swap(&mut self.speaking, &mut self.scratch);
        let users: Vec<(u64, bool, bool, bool)> = {
            let store = self.store.lock().unwrap_or_else(|p| p.into_inner());
            store
                .voice()
                .in_channel(self.channel)
                .map(|v| (v.user, self.speaking.contains(&v.user), v.mute, v.deaf))
                .collect()
        };
        let others = users.iter().map(|u| u.0).filter(|&u| u != self.me);
        self.count_peers(others.collect());
        crate::duck::speaking(!self.flags.deaf && self.speaking.iter().any(|&u| u != self.me));
        (self.emit)(UiUpdate::VoiceStates {
            channel: self.channel,
            users,
        });
    }

    /// Someone else came in (with their own sound, if they have one) or
    /// left our channel: its sound. The first
    /// count after connecting only sets the baseline.
    fn count_peers(&mut self, others: Vec<u64>) {
        if !self.connected {
            return;
        }
        if let Some(seen) = self.peers_seen.take() {
            if let Some(&who) = others.iter().find(|u| !seen.contains(u)) {
                self.peer_joined(who);
            } else if others.len() < seen.len() {
                self.cue(Cue::PeerLeave);
            }
        }
        self.peers_seen = Some(others);
    }

    fn peer_joined(&mut self, who: u64) {
        use crate::sounds::{Choice, Kind as Of};
        match crate::sounds::get(Of::Join, who) {
            None => self.cue(Cue::PeerJoin),
            Some(Choice::Silent) => {}
            Some(Choice::Factory(i)) => self.cue(Cue::Chime(i)),
            Some(Choice::File(hash, _)) => {
                if self.kind == Kind::Voice
                    && let Some(gain) = audio_prefs::cue_gain()
                {
                    let gain = gain * calls::join_gain();
                    if gain == 0. {
                        return;
                    }
                    // Suena en la mezcla de la llamada, como el soundboard.
                    tokio::task::spawn_blocking(move || {
                        if let Some(data) = crate::sounds::data(hash) {
                            crate::soundboard::play(hash, data, gain);
                        }
                    });
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "../examples/support/voice_mock.rs"]
mod voice_mock;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flag_changes_pick_their_sound() {
        let f = |mute, deaf| Flags { mute, deaf };
        assert_eq!(flags_cue(f(false, false), f(true, false)), Some(Cue::Mute));
        assert_eq!(
            flags_cue(f(true, false), f(false, false)),
            Some(Cue::Unmute)
        );
        assert_eq!(flags_cue(f(false, false), f(true, true)), Some(Cue::Deafen));
        assert_eq!(
            flags_cue(f(true, true), f(false, false)),
            Some(Cue::Undeafen)
        );
        assert_eq!(flags_cue(f(true, true), f(false, true)), None);
        assert_eq!(flags_cue(f(true, false), f(true, false)), None);
    }

    /// Every end of a screen share tells the user why.
    #[test]
    fn share_end_is_never_silent() {
        assert_eq!(
            stopped_text("la pantalla elegida ya no está conectada"),
            "Se dejó de compartir: la pantalla elegida ya no está conectada."
        );
    }

    /// I6: with someone else in the call, DAVE must make progress; a
    /// group that never forms within the deadline is a failed attempt
    /// (the audio could not go out), never an endless «Conectado».
    #[test]
    fn stalled_dave_with_others_reconnects() {
        let late = DAVE_PROGRESS + Duration::from_secs(1);
        assert!(dave_stalled(false, true, Some(late)));
        assert!(!dave_stalled(false, true, Some(Duration::from_secs(1))));
        // Alone, or already protected, or no transport yet: nothing to wait for.
        assert!(!dave_stalled(false, false, Some(late)));
        assert!(!dave_stalled(true, true, Some(late)));
        assert!(!dave_stalled(false, true, None));
    }

    #[test]
    fn discovery_checks_ssrc() {
        use dl_voice::parse_ip_discovery;
        let mut reply = ip_discovery_request(0x0102_0304);
        reply[1] = 2;
        reply[8..20].copy_from_slice(b"162.159.1.10");
        reply[72..].copy_from_slice(&5000u16.to_be_bytes());
        assert_eq!(
            discovery_reply(&reply, 0x0102_0304, parse_ip_discovery),
            Some(("162.159.1.10".parse().unwrap(), 5000))
        );
        assert_eq!(
            discovery_reply(&reply, 0x0102_0305, parse_ip_discovery),
            None
        );
        assert_eq!(
            discovery_reply(&reply[..6], 0x0102_0304, parse_ip_discovery),
            None
        );
        // E17: a local address is refused outside the fake server.
        reply[8..20].copy_from_slice(b"127.0.0.1\0\0\0");
        assert_eq!(
            discovery_reply(&reply, 0x0102_0304, parse_ip_discovery),
            None
        );
    }

    #[test]
    fn keepalive_is_8_bytes_with_counter() {
        assert_eq!(keepalive_packet(0x0102_0304), [4, 3, 2, 1, 0, 0, 0, 0]);
    }

    #[test]
    fn heartbeat_ack_measures_ping() {
        let sent = now_ms() - 40;
        let ack = format!(r#"{{"op":6,"d":{{"t":{sent}}}}}"#);
        // E08: an op 6 for no beat of ours, or for another one, is ignored.
        assert_eq!(heartbeat_ack(&ack, &mut None), None);
        assert_eq!(heartbeat_ack(&ack, &mut Some(sent + 1)), None);
        let mut pending = Some(sent);
        let ping = heartbeat_ack(&ack, &mut pending).unwrap();
        assert!((40..1000).contains(&ping));
        assert_eq!(pending, None);
        // The same ack again changes nothing.
        assert_eq!(heartbeat_ack(&ack, &mut pending), None);
        assert_eq!(heartbeat_ack(r#"{"op":2,"d":{}}"#, &mut Some(sent)), None);
        assert_eq!(heartbeat_ack("nope", &mut Some(sent)), None);
    }

    mod e2e {
        use std::cell::RefCell;
        use std::time::Instant;

        use rtrb::RingBuffer;
        use zeroize::Zeroizing;

        use std::future::Future;
        use std::sync::Arc;

        use super::super::voice_mock::{CAMERA_SSRC, ECHO_USER, Options, Stats, VoiceMock};
        use super::super::*;
        use crate::audio::{Capture, Playback};

        const RATE: usize = 48_000;
        const TONE_HZ: f64 = 440.;
        /// One 20 ms mix frame at 48 kHz.
        const WINDOW: usize = RATE / 50;

        fn start(options: &Options) -> Start {
            Start {
                guild: Some(options.server_id),
                channel: options.channel,
                user_id: options.user_id,
                session_id: Zeroizing::new(options.session_id.clone()),
                token: Zeroizing::new(options.token.clone()),
                // Passes the release check; the test seam redirects it.
                endpoint: "mock.discord.media".into(),
                kind: Kind::Voice,
                retries: dl_voice::RetryBudget::default(),
                decode: crate::video::DecodeQuota::default(),
            }
        }

        fn video_ctl() -> watch::Receiver<VideoCtl> {
            watch::channel(VideoCtl::default()).1
        }

        fn tone(n: usize) -> f32 {
            (0.5 * (std::f64::consts::TAU * TONE_HZ * n as f64 / RATE as f64).sin()) as f32
        }

        /// SNR of the heard tone. The echo restarts after each jitter
        /// underrun, so every 20 ms window is fitted on its own (free
        /// amplitude and phase at 440 Hz). Windows with a gap (a run of
        /// exact zeros), silence, and the first and last frames of the
        /// talk spurt (codec ramp) are left out.
        fn tone_snr(heard: &[f32]) -> (f64, usize) {
            let w = std::f64::consts::TAU * TONE_HZ / RATE as f64;
            let windows: Vec<&[f32; WINDOW]> = heard
                .as_chunks::<WINDOW>()
                .0
                .iter()
                .filter(|x| {
                    let rms = (x.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>()
                        / WINDOW as f64)
                        .sqrt();
                    let gap = x.windows(8).any(|r| r.iter().all(|&v| v == 0.));
                    rms > 0.1 && !gap
                })
                .collect();
            let kept = windows.len().saturating_sub(5);
            let (mut signal, mut noise) = (0., 0.);
            for x in windows.iter().skip(3).take(kept) {
                let (mut ss, mut cc, mut sc, mut ys, mut yc) = (0., 0., 0., 0., 0.);
                for (n, &y) in x.iter().enumerate() {
                    let (s, c) = (w * n as f64).sin_cos();
                    let y = f64::from(y);
                    ss += s * s;
                    cc += c * c;
                    sc += s * c;
                    ys += y * s;
                    yc += y * c;
                }
                let det = ss * cc - sc * sc;
                let a = (ys * cc - yc * sc) / det;
                let b = (yc * ss - ys * sc) / det;
                for (n, &y) in x.iter().enumerate() {
                    let (s, c) = (w * n as f64).sin_cos();
                    let fit = a * s + b * c;
                    signal += fit * fit;
                    noise += (f64::from(y) - fit).powi(2);
                }
            }
            (10. * (signal / noise).log10(), kept)
        }

        /// E01: a voice server that offers DAVE v0 (transport only) is
        /// refused: the session ends and no media leaves.
        #[tokio::test]
        async fn dave_v0_is_refused() {
            let options = Options {
                dave_version: 0,
                ..Options::default()
            };
            let mock = VoiceMock::bind(options.clone()).await.unwrap();
            let stats = mock.stats();
            seam::URL.set(Some(mock.url()));
            let shared = Shared::default();
            let store = Mutex::new(Store::new());
            let emit = |_: UiUpdate| {};
            let flags = watch::channel(Flags::default()).1;
            let end = tokio::time::timeout(Duration::from_secs(20), async {
                tokio::select! {
                    () = mock.run() => unreachable!(),
                    end = run(start(&options), flags, video_ctl(), &shared, &store, &emit) => end,
                }
            })
            .await
            .expect("the session accepted DAVE v0");
            seam::URL.set(None);
            assert!(matches!(end, End::Fatal(..)), "{end:?}");
            assert_eq!(Stats::get(&stats.echoed), 0);
            assert_eq!(Stats::get(&stats.video_packets), 0);
        }

        /// The call sounds really reach the speakers, through the output
        /// already open: join, mute, unmute, deafen (the speakers close
        /// after it), undeafen and leave.
        #[tokio::test]
        async fn call_sounds_reach_the_speakers() {
            crate::audio_prefs::TEST_CUES.set(true);
            let options = Options {
                channel: 77,
                ..Options::default()
            };
            let mock = VoiceMock::bind(options.clone()).await.unwrap();
            seam::URL.set(Some(mock.url()));
            let silent_mic = || {
                seam::CAPTURE.set(Some(Capture {
                    ring: RingBuffer::new(8).1,
                    rate: RATE as u32,
                    channels: 1,
                }));
            };
            let speakers = || {
                let (ring, speaker) = RingBuffer::new(2 * WINDOW * 10);
                seam::PLAYBACK.set(Some(Playback {
                    ring,
                    rate: RATE as u32,
                    channels: 2,
                }));
                speaker
            };
            silent_mic();
            let mut speaker = speakers();
            let shared = Shared::default();
            let store = Mutex::new(Store::new());
            let emit = |_: UiUpdate| {};
            let (flags_tx, flags) = watch::channel(Flags::default());

            // Plays in real time for `ms` and returns the loudest sample.
            async fn listen(speaker: &mut rtrb::Consumer<f32>, ms: u64) -> f32 {
                let end = Instant::now() + Duration::from_millis(ms);
                let mut peak = 0f32;
                let mut clock = tokio::time::interval(Duration::from_millis(5));
                while Instant::now() < end {
                    clock.tick().await;
                    for _ in 0..2 * RATE / 200 {
                        peak = peak.max(speaker.pop().map_or(0., f32::abs));
                    }
                }
                peak
            }
            let send = |mute, deaf| flags_tx.send(Flags { mute, deaf }).unwrap();
            let user = async {
                while shared.active.get() != 77 {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                assert!(listen(&mut speaker, 1900).await > 0.05, "join");
                assert_eq!(listen(&mut speaker, 200).await, 0., "silence");
                send(true, false);
                assert!(listen(&mut speaker, 500).await > 0.05, "mute");
                silent_mic();
                send(false, false);
                assert!(listen(&mut speaker, 500).await > 0.05, "unmute");
                send(false, true);
                assert!(listen(&mut speaker, 600).await > 0.05, "deafen");
                assert!(speaker.is_abandoned(), "deafened with the speakers open");
                silent_mic();
                speaker = speakers();
                send(false, false);
                assert!(listen(&mut speaker, 600).await > 0.05, "undeafen");
                assert_eq!(listen(&mut speaker, 200).await, 0., "silence");
            };
            tokio::time::timeout(Duration::from_secs(20), async {
                tokio::select! {
                    () = mock.run() => unreachable!(),
                    end = run(start(&options), flags, video_ctl(), &shared, &store, &emit) => {
                        panic!("the session ended: {end:?}")
                    }
                    () = user => {}
                }
            })
            .await
            .expect("the call never connected");
            // Hung up (the session was dropped): its sound is in the ring.
            assert!(listen(&mut speaker, 300).await > 0.05, "leave");
            seam::URL.set(None);
            crate::audio_prefs::TEST_CUES.set(false);
        }

        /// The same call with DAVE v1: the mock is the MLS external sender,
        /// the echo user commits our key package and we join by Welcome.
        /// The echo comes back DAVE-encrypted by the other member.
        #[tokio::test]
        async fn voice_session_e2e_dave_v1() {
            let (snr, privacy) = echo_call(1).await;
            assert!(snr >= 20., "SNR {snr:.1} dB");
            let code = privacy.expect("no privacy code");
            assert!(!code.is_empty());
        }

        /// Runs a call against the mock and returns the echo's SNR and the
        /// privacy code announced when the tone started.
        async fn echo_call(dave_version: u16) -> (f64, Option<String>) {
            // A steady tone is what the noise gate removes: this call
            // measures transport and DAVE, so suppression stays off.
            crate::denoise::set(crate::denoise::Prefs {
                level: crate::denoise::Level::Off,
                threshold_db: crate::denoise::DEFAULT_THRESHOLD_DB,
            });
            let options = Options {
                dave_version,
                ..Options::default()
            };
            let mock = VoiceMock::bind(options.clone()).await.unwrap();
            let stats = mock.stats();
            seam::URL.set(Some(mock.url()));
            let (mut mic, ring) = RingBuffer::new(RATE);
            seam::CAPTURE.set(Some(Capture {
                ring,
                rate: RATE as u32,
                channels: 1,
            }));
            let (ring, mut speaker) = RingBuffer::new(2 * WINDOW * 16);
            seam::PLAYBACK.set(Some(Playback {
                ring,
                rate: RATE as u32,
                channels: 2,
            }));
            let shared = Shared::default();
            let store = Mutex::new(Store::new());
            let updates = RefCell::new(Vec::new());
            let emit = |u: UiUpdate| updates.borrow_mut().push(u);
            let (_flags_tx, flags) = watch::channel(Flags::default());
            // Connected, and with DAVE v1 the group is ready (our own
            // packets are dropped until then).
            let connected = || {
                updates.borrow().iter().any(|u| {
                    matches!(u, UiUpdate::VoiceConnected { privacy_code, .. }
                        if privacy_code.is_some() == (dave_version == 1))
                })
            };

            // A real-time microphone and speaker on a 5 ms clock.
            let devices = async {
                let mut clock = tokio::time::interval(Duration::from_millis(5));
                let mut since: Option<Instant> = None;
                let (mut fed, mut drained) = (0, 0);
                let mut heard = Vec::new();
                loop {
                    clock.tick().await;
                    let Some(t0) = since else {
                        if connected() {
                            since = Some(Instant::now());
                        }
                        continue;
                    };
                    let elapsed = t0.elapsed().as_secs_f64();
                    if elapsed > 2.5 {
                        return heard;
                    }
                    // One second of tone, then silence.
                    let due = (elapsed * RATE as f64) as usize;
                    while fed < due && mic.push(if fed < RATE { tone(fed) } else { 0. }).is_ok() {
                        fed += 1;
                    }
                    let due = 2 * (elapsed * RATE as f64) as usize;
                    let take = speaker.slots().min(due.saturating_sub(drained));
                    if let Ok(chunk) = speaker.read_chunk(take) {
                        let (a, b) = chunk.as_slices();
                        // Left channel (the mix is the same on both sides).
                        heard.extend(a.iter().chain(b).step_by(2));
                        chunk.commit_all();
                        drained += take;
                    }
                }
            };
            let heard = tokio::time::timeout(Duration::from_secs(15), async {
                tokio::select! {
                    () = mock.run() => unreachable!(),
                    end = run(start(&options), flags, video_ctl(), &shared, &store, &emit) => {
                        panic!("the session ended: {end:?}")
                    }
                    heard = devices => heard,
                }
            })
            .await
            .expect("the session never connected");

            assert_eq!(Stats::get(&stats.identified), 1);
            assert_eq!(Stats::get(&stats.rejected), 0);
            assert!(Stats::get(&stats.discoveries) >= 1);
            assert_eq!(Stats::get(&stats.selected), 1);
            assert!(Stats::get(&stats.speaking_on) >= 1);
            assert!(Stats::get(&stats.heartbeats) >= 1);
            let echoed = Stats::get(&stats.echoed);
            assert!(echoed >= 40, "{echoed} packets echoed");
            if dave_version == 1 {
                assert_eq!(Stats::get(&stats.key_packages), 1);
                assert_eq!(Stats::get(&stats.dave_executed), 1);
                assert_eq!(Stats::get(&stats.dave_invalid), 0);
            }
            let privacy = updates.borrow().iter().rev().find_map(|u| match u {
                UiUpdate::VoiceConnected {
                    channel: 2,
                    privacy_code,
                    ..
                } => Some(privacy_code.clone().map(|c| c.0)),
                _ => None,
            });
            let (snr, windows) = tone_snr(&heard);
            eprintln!(
                "eco (DAVE v{dave_version}): {echoed} paquetes, {windows} ventanas, SNR {snr:.1} dB"
            );
            assert!(windows >= 20, "only {windows} windows of echo heard");
            (snr, privacy.expect("never connected"))
        }

        /// The mock closes with 4015 after Session Description: the same
        /// session resumes (op 7 → op 9) instead of identifying again.
        #[tokio::test]
        async fn mock_reconnect_resume() {
            let options = Options {
                close_after_description: Some(4015),
                ..Options::default()
            };
            let mock = VoiceMock::bind(options.clone()).await.unwrap();
            let stats = mock.stats();
            seam::URL.set(Some(mock.url()));
            let shared = Shared::default();
            let store = Mutex::new(Store::new());
            let emit = |_: UiUpdate| {};
            // Muted and deafened: no device is opened.
            let (_flags_tx, flags) = watch::channel(Flags {
                mute: true,
                deaf: true,
            });
            let watch = async {
                // Resumed, then one heartbeat answered on the new socket.
                loop {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    if Stats::get(&stats.resumed) == 1 && Stats::get(&stats.heartbeats) >= 1 {
                        let beats = Stats::get(&stats.heartbeats);
                        while Stats::get(&stats.heartbeats) == beats {
                            tokio::time::sleep(Duration::from_millis(20)).await;
                        }
                        // Still the connected call (dropping it clears this).
                        assert_eq!(shared.active.get(), 2);
                        return;
                    }
                }
            };
            tokio::time::timeout(Duration::from_secs(15), async {
                tokio::select! {
                    () = mock.run() => unreachable!(),
                    end = run(start(&options), flags, video_ctl(), &shared, &store, &emit) => {
                        panic!("the session ended: {end:?}")
                    }
                    () = watch => {}
                }
            })
            .await
            .expect("the session never resumed");

            assert_eq!(Stats::get(&stats.connections), 2);
            assert_eq!(Stats::get(&stats.identified), 1);
            assert_eq!(Stats::get(&stats.resumed), 1);
            assert_eq!(Stats::get(&stats.selected), 1);
            assert_eq!(Stats::get(&stats.rejected), 0);
        }

        /// Video against the mock: everything muted (no audio devices),
        /// `ctl` drives focus and camera; returns once `done` holds.
        struct VideoRun {
            options: Options,
            /// Everything but the frames, which only leave their user and
            /// size: holding them would starve the decoder's pool.
            updates: RefCell<Vec<UiUpdate>>,
            frames: RefCell<Vec<(u64, u32, u32)>>,
        }

        impl VideoRun {
            fn new(options: Options) -> Self {
                Self {
                    options,
                    updates: RefCell::new(Vec::new()),
                    frames: RefCell::new(Vec::new()),
                }
            }

            /// Sizes of the frames of `user` that reached the UI.
            fn frames_of(&self, user: u64) -> Vec<(u32, u32)> {
                self.frames
                    .borrow()
                    .iter()
                    .filter(|f| f.0 == user)
                    .map(|f| (f.1, f.2))
                    .collect()
            }

            fn sharing(&self, target: ShareTarget) -> Vec<bool> {
                self.updates
                    .borrow()
                    .iter()
                    .filter_map(|u| match u {
                        UiUpdate::Sharing { target: t, on } if *t == target => Some(*on),
                        _ => None,
                    })
                    .collect()
            }

            fn errors(&self) -> Vec<String> {
                self.updates
                    .borrow()
                    .iter()
                    .filter_map(|u| match u {
                        UiUpdate::Error(e) => Some(e.clone()),
                        _ => None,
                    })
                    .collect()
            }

            /// Runs `start` until `script` returns; the session must not end.
            async fn drive<F: Future<Output = ()>>(
                &self,
                start: Start,
                ctl: watch::Receiver<VideoCtl>,
                script: impl FnOnce(Arc<Stats>) -> F,
            ) -> Arc<Stats> {
                let mock = VoiceMock::bind(self.options.clone()).await.unwrap();
                let stats = mock.stats();
                let script = script(Arc::clone(&stats));
                seam::URL.set(Some(mock.url()));
                let shared = Shared::default();
                let store = Mutex::new(Store::new());
                let emit = |u: UiUpdate| match u {
                    UiUpdate::VideoFrame { user, frame, .. } => {
                        let size = (frame.0.width(), frame.0.height());
                        self.frames.borrow_mut().push((user, size.0, size.1));
                    }
                    other => self.updates.borrow_mut().push(other),
                };
                let (_flags_tx, flags) = watch::channel(Flags {
                    mute: true,
                    deaf: true,
                });
                tokio::time::timeout(Duration::from_secs(20), async {
                    tokio::select! {
                        () = mock.run() => unreachable!(),
                        end = run(start, flags, ctl, &shared, &store, &emit) => {
                            panic!("the session ended: {end:?}")
                        }
                        () = script => {}
                    }
                })
                .await
                .expect("timed out");
                stats
            }
        }

        async fn until(mut done: impl FnMut() -> bool) {
            while !done() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }

        fn wants(stats: &Stats) -> Option<serde_json::Value> {
            stats.wants.lock().unwrap().clone()
        }

        /// A camera through DAVE v1: op 12 from the other user, op 15 for
        /// it, H.264 over RTP, DAVE decrypt, openh264 and the UI update.
        #[tokio::test]
        async fn camera_frames_reach_ui() {
            let options = Options {
                dave_version: 1,
                cameras: true,
                ..Options::default()
            };
            let v = &VideoRun::new(options.clone());
            let (_ctl_tx, ctl) = watch::channel(VideoCtl {
                focus: Some(ECHO_USER),
                ..VideoCtl::default()
            });
            let stats = v
                .drive(start(&options), ctl, |stats| async move {
                    let enough = until(|| v.frames_of(ECHO_USER).len() >= 20);
                    if tokio::time::timeout(Duration::from_secs(8), enough)
                        .await
                        .is_err()
                    {
                        panic!(
                            "{} frames in the UI; mock: {} sent, {} PLI, wants {:?}, errors {:?}",
                            v.frames_of(ECHO_USER).len(),
                            Stats::get(&stats.video_sent),
                            Stats::get(&stats.plis_received),
                            wants(&stats),
                            v.errors()
                        );
                    }
                })
                .await;
            let frames = v.frames_of(ECHO_USER);
            assert!(frames.iter().all(|&size| size == (1280, 720)), "{frames:?}");
            assert!(
                !v.updates
                    .borrow()
                    .iter()
                    .any(|u| matches!(u, UiUpdate::VideoUnsupported { .. }))
            );
            assert_eq!(wants(&stats), Some(asked(CAMERA_SSRC, None)));
            eprintln!(
                "cámara: {} fotogramas enviados, {} en la interfaz, {} PLI",
                Stats::get(&stats.video_sent),
                frames.len(),
                Stats::get(&stats.plis_received)
            );
        }

        /// Op 15 for `on` at the default panel, with `off` muted and the
        /// rest (the sound) untouched.
        fn asked(on: u32, off: Option<u32>) -> serde_json::Value {
            let mut d = serde_json::json!({
                "any": 100,
                on.to_string(): 100,
                "pixelCounts": { on.to_string(): 1280 * 720 },
            });
            if let Some(off) = off {
                d[off.to_string()] = 0.into();
            }
            d
        }

        /// Op 15 asks for the focused camera only (100) and mutes the
        /// rest (0); a new focus swaps them and its frames arrive.
        #[tokio::test]
        async fn media_sink_wants_focus() {
            const SECOND: u64 = 4343;
            let options = Options {
                cameras: true,
                second_echo: Some(SECOND),
                ..Options::default()
            };
            let v = &VideoRun::new(options.clone());
            let (ctl_tx, ctl) = watch::channel(VideoCtl {
                focus: Some(ECHO_USER),
                ..VideoCtl::default()
            });
            let script = |stats: Arc<Stats>| async move {
                until(|| v.frames_of(ECHO_USER).len() >= 3).await;
                assert_eq!(
                    wants(&stats),
                    Some(asked(CAMERA_SSRC, Some(CAMERA_SSRC + 2)))
                );
                ctl_tx.send_modify(|c| c.focus = Some(SECOND));
                until(|| v.frames_of(SECOND).len() >= 3).await;
            };
            let got = v.drive(start(&options), ctl, script).await;
            assert_eq!(wants(&got), Some(asked(CAMERA_SSRC + 2, Some(CAMERA_SSRC))));
        }

        fn fake_helper(
            mode: &str,
        ) -> std::io::Result<(
            crate::share::ShareManager,
            tokio::sync::mpsc::Receiver<crate::share::ShareFrame>,
        )> {
            // The test binary itself, as in share::tests.
            let mut cmd = std::process::Command::new(std::env::current_exe()?);
            cmd.args([
                "--exact",
                "share::tests::helper_crash_stops_share",
                "--nocapture",
                "--",
            ]);
            cmd.stdout(std::process::Stdio::null());
            cmd.env("DL_FAKE_HELPER", mode);
            crate::share::seam::launch(cmd, crate::share::ShareKind::Window, 1250, 24)
        }

        /// Our screen in a Go Live session with DAVE v1: the fixture from
        /// the fake helper is DAVE-encrypted, packetized (the IDR needs
        /// several packets), sealed, and the other member decrypts the
        /// very access units the helper sent.
        #[tokio::test]
        async fn go_live_emit_packetizes_and_encrypts() {
            let _one = crate::video_quality::TEST.lock().await;
            crate::share::seam::LAUNCH.set(Some(|_| fake_helper("fixture")));
            let options = Options {
                server_id: 100,
                // DAVE group of a Go Live: rtc_server_id − 1.
                channel: 99,
                dave_version: 1,
                ..Options::default()
            };
            let v = &VideoRun::new(options.clone());
            let mut start = start(&options);
            start.kind = Kind::Stream {
                server_id: 100,
                watch: None,
            };
            let ctl = watch::channel(VideoCtl::default()).1;
            let got = v
                .drive(start, ctl, |stats| async move {
                    until(|| Stats::get(&stats.video_received) >= 20).await;
                })
                .await;
            let received = Stats::get(&got.video_received);
            let packets = Stats::get(&got.video_packets);
            eprintln!(
                "Go Live: {packets} paquetes, {received} fotogramas, {} cifrados, {} idénticos",
                Stats::get(&got.video_encrypted),
                Stats::get(&got.video_matched)
            );
            assert!(received >= 20, "{received} frames");
            assert!(
                packets > received,
                "{packets} packets for {received} frames"
            );
            assert_eq!(Stats::get(&got.video_encrypted), received);
            assert_eq!(Stats::get(&got.video_matched), received);
            // On, then off when the session is dropped.
            assert_eq!(v.sharing(ShareTarget::Screen).first(), Some(&true));
            crate::share::seam::LAUNCH.set(None);
        }

        /// The same share, changed while it runs: its sound starts and
        /// stops (op 5 with flag 2, Opus and DAVE on the Go Live SSRC),
        /// another source and quality apply without a cut, and a source
        /// that cannot be opened leaves the previous one.
        #[tokio::test]
        async fn go_live_changes_sound_and_source_while_running() {
            use crate::video_quality::{self as vq, Quality, Resolution, Source};
            let _one = vq::TEST.lock().await;
            crate::share::seam::LAUNCH.set(Some(|_| fake_helper("fixture")));
            let options = Options {
                server_id: 100,
                channel: 99,
                dave_version: 1,
                ..Options::default()
            };
            let v = &VideoRun::new(options.clone());
            let mut start = start(&options);
            start.kind = Kind::Stream {
                server_id: 100,
                watch: None,
            };
            vq::choose(Quality::default());
            vq::set_source(Some(Source::Screen(5, 5)));
            vq::set_name("Pantalla 1".into());
            vq::set_audio(false, 100);
            let ctl = watch::channel(VideoCtl::default()).1;
            let got = v
                .drive(start, ctl, |stats| async move {
                    let video = || Stats::get(&stats.video_received);
                    let sound = || Stats::get(&stats.echoed);
                    until(|| video() >= 10).await;
                    assert_eq!(sound(), 0, "sound while off");
                    vq::set_audio(true, 100);
                    until(|| sound() >= 25).await;
                    assert_eq!(Stats::get(&stats.soundshare), 1);

                    // El auxiliar falso también manda audio hasta recibir
                    // AudioOff, incluso si el vídeo está detenido.
                    vq::set_paused(true);
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    let frozen = (video(), sound());
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    assert_eq!((video(), sound()), frozen);
                    assert!(vq::audio_on(), "la pausa no cambia la preferencia");
                    vq::set_paused(false);
                    until(|| video() >= frozen.0 + 5 && sound() >= frozen.1 + 10).await;

                    let window = Source::Window { hwnd: 9, pid: 9 };
                    vq::set_source(Some(window));
                    vq::set_name("brave · Vídeo".into());
                    vq::choose(Quality::new(Resolution::P1440, 90));
                    vq::apply_live();
                    until(|| v.sharing(ShareTarget::Screen) == [true, true]).await;
                    assert!(v.errors().is_empty(), "{:?}", v.errors());

                    vq::set_source(Some(Source::Screen(-5, 5)));
                    vq::set_name("Pantalla 2".into());
                    vq::apply_live();
                    until(|| v.errors() == [KEPT]).await;
                    assert_eq!(vq::source(), Some(window));
                    assert_eq!(vq::name(), "brave · Vídeo");

                    vq::set_audio(false, 100);
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    let (muted, frames) = (sound(), video());
                    until(|| video() >= frames + 10).await;
                    assert_eq!(sound(), muted, "sound after turning it off");
                })
                .await;
            assert_eq!(
                Stats::get(&got.video_encrypted),
                Stats::get(&got.video_received)
            );
            vq::set_source(None);
            vq::set_name(String::new());
            vq::choose(Quality::default());
            vq::set_audio(true, 100);
            crate::share::seam::LAUNCH.set(None);
        }

        /// E06: a voice server that opens the WebSocket and then says
        /// nothing (no Hello) is left after a fixed setup deadline.
        #[tokio::test(start_paused = true)]
        async fn silent_server_hits_setup_deadline() {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            seam::URL.set(Some(format!("ws://{}", listener.local_addr().unwrap())));
            let server = async {
                let (tcp, _) = listener.accept().await.unwrap();
                let ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
                std::future::pending::<()>().await;
                drop(ws);
            };
            let options = Options::default();
            let shared = Shared::default();
            let store = Mutex::new(Store::new());
            let emit = |_: UiUpdate| {};
            let flags = watch::channel(Flags::default()).1;
            let began = tokio::time::Instant::now();
            let end = tokio::time::timeout(Duration::from_secs(600), async {
                tokio::select! {
                    () = server => unreachable!(),
                    end = run(start(&options), flags, video_ctl(), &shared, &store, &emit) => end,
                }
            })
            .await
            .expect("the session waited for Hello forever");
            seam::URL.set(None);
            assert_eq!(end, End::Reconnect { counted: false });
            assert!(began.elapsed() <= SETUP_TIMEOUT + Duration::from_secs(1));
        }

        /// E04: a repeated Session Description neither installs a second
        /// transport (nonces from 1 again) nor launches a second helper.
        #[tokio::test]
        async fn repeated_description_launches_one_helper() {
            // A second share would take the live change meant for another.
            let _one = crate::video_quality::TEST.lock().await;
            static LAUNCHES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            crate::share::seam::LAUNCH.set(Some(|_| {
                LAUNCHES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                fake_helper("fixture")
            }));
            let options = Options {
                server_id: 100,
                channel: 99,
                repeat_description: true,
                ..Options::default()
            };
            let v = &VideoRun::new(options.clone());
            let mut start = start(&options);
            start.kind = Kind::Stream {
                server_id: 100,
                watch: None,
            };
            let ctl = watch::channel(VideoCtl::default()).1;
            let got = v
                .drive(start, ctl, |stats| async move {
                    until(|| Stats::get(&stats.video_received) >= 5).await;
                    tokio::time::sleep(Duration::from_millis(500)).await;
                })
                .await;
            assert!(Stats::get(&got.video_received) >= 5);
            assert_eq!(LAUNCHES.load(std::sync::atomic::Ordering::SeqCst), 1);
            crate::share::seam::LAUNCH.set(None);
        }

        /// The helper dies (exit 42) at its first keyframe request (the peer's
        /// PLI, or ours while DAVE is not active yet): sharing stops
        /// with a message, op 12 goes off, and the call itself goes on.
        #[tokio::test]
        async fn helper_crash_stops_share_keeps_call() {
            // The launch runs on the blocking pool: count across threads.
            static LAUNCHES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            crate::share::seam::LAUNCH.set(Some(|_| {
                LAUNCHES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                fake_helper("crash")
            }));
            let options = Options {
                pli_every: Some(Duration::from_millis(300)),
                ..Options::default()
            };
            let v = &VideoRun::new(options.clone());
            let (ctl_tx, ctl) = watch::channel(VideoCtl::default());
            let ctl_tx = &ctl_tx;
            let stats = v
                .drive(start(&options), ctl, |_| async move {
                    // The camera starts once DAVE protects the call, so the
                    // keyframe request that kills the helper is the peer's
                    // PLI, not the one sent while waiting for DAVE.
                    until(|| {
                        v.updates.borrow().iter().any(|u| {
                            matches!(u, UiUpdate::VoiceConnected { privacy_code, .. }
                                if privacy_code.is_some())
                        })
                    })
                    .await;
                    ctl_tx.send_modify(|c| {
                        c.camera = true;
                        c.camera_wish = c.camera_wish.wrapping_add(1);
                    });
                    until(|| v.sharing(ShareTarget::Camera) == [true, false]).await;
                    // A new panel size or focus is not a new camera wish:
                    // the dead helper must not start again by itself.
                    ctl_tx.send_modify(|c| c.panel = (640, 360));
                    ctl_tx.send_modify(|c| c.focus = Some(ECHO_USER));
                    // The call must outlive the helper.
                    tokio::time::sleep(Duration::from_millis(2500)).await;
                })
                .await;
            assert_eq!(LAUNCHES.load(std::sync::atomic::Ordering::SeqCst), 1);
            assert_eq!(v.sharing(ShareTarget::Camera), [true, false]);
            // Review: the PLI path is covered again.
            assert!(Stats::get(&stats.plis_sent) >= 1);
            assert!(Stats::get(&stats.heartbeats) >= 2);
            let errors = v.errors();
            assert!(errors.iter().any(|e| e.contains("42")), "{errors:?}");
            crate::share::seam::LAUNCH.set(None);
        }

        /// N2: while the helper is still starting the camera already shows
        /// as on, so the next click turns it off; the launch is dropped
        /// and nothing is ever sent.
        #[tokio::test]
        async fn camera_start_can_be_cancelled() {
            use std::sync::atomic::{AtomicBool, Ordering};
            static RELEASE: AtomicBool = AtomicBool::new(false);
            // A failed assert must still free the blocked launch, or the
            // runtime waits for it forever on shutdown.
            struct Release;
            impl Drop for Release {
                fn drop(&mut self) {
                    RELEASE.store(true, Ordering::SeqCst);
                }
            }
            let _release = Release;
            crate::share::seam::LAUNCH.set(Some(|_| {
                while !RELEASE.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(10));
                }
                fake_helper("fixture")
            }));
            let options = Options::default();
            let v = &VideoRun::new(options.clone());
            let (ctl_tx, ctl) = watch::channel(VideoCtl {
                camera: true,
                ..VideoCtl::default()
            });
            let ctl_tx = &ctl_tx;
            let stats = v
                .drive(start(&options), ctl, |_| async move {
                    let shown = until(|| v.sharing(ShareTarget::Camera) == [true]);
                    tokio::time::timeout(Duration::from_secs(3), shown)
                        .await
                        .expect("the camera does not show as on while it starts");
                    // The user's next click: off (a new wish).
                    ctl_tx.send_modify(|c| {
                        c.camera = false;
                        c.camera_wish = c.camera_wish.wrapping_add(1);
                    });
                    until(|| v.sharing(ShareTarget::Camera) == [true, false]).await;
                    RELEASE.store(true, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_secs(1)).await;
                })
                .await;
            assert_eq!(v.sharing(ShareTarget::Camera), [true, false]);
            assert_eq!(Stats::get(&stats.video_received), 0);
            crate::share::seam::LAUNCH.set(None);
        }

        /// A PLI from the other side reaches the helper as a keyframe
        /// request: in `commands` mode it only sends a frame when asked.
        #[tokio::test]
        async fn pli_from_peer_requests_keyframe() {
            crate::share::seam::LAUNCH.set(Some(|_| fake_helper("commands")));
            let options = Options {
                pli_every: Some(Duration::from_millis(300)),
                ..Options::default()
            };
            let v = &VideoRun::new(options.clone());
            let (_ctl_tx, ctl) = watch::channel(VideoCtl {
                camera: true,
                ..VideoCtl::default()
            });
            let stats = v
                .drive(start(&options), ctl, |stats| async move {
                    until(|| Stats::get(&stats.video_received) >= 1).await;
                })
                .await;
            assert!(Stats::get(&stats.plis_sent) >= 1);
            let received = Stats::get(&stats.video_received);
            assert!(
                received >= 1,
                "no keyframe after {} PLIs",
                Stats::get(&stats.plis_sent)
            );
            crate::share::seam::LAUNCH.set(None);
        }
    }
}

/// Registro de diagnóstico de la voz (`voz.log`).
#[path = "voice_log.rs"]
pub(crate) mod vlog;

/// Prueba real con la cuenta guardada (ignorada por defecto).
#[cfg(test)]
#[path = "voice_live.rs"]
mod live;
