//! Voice orchestration on the network thread.
//!
//! [`Manager`] is the pure state machine: op 4 out, then our own
//! VOICE_STATE_UPDATE (session id) plus VOICE_SERVER_UPDATE (endpoint and
//! token) in, and only then a dl-voice session ([`crate::voice_session`]).
//! [`run`] drives it: it owns the active session future, so leaving (or
//! a stop) drops the session together with its sockets and audio devices.
//!
//! Secrets: the voice token and our voice session id only live in
//! [`Manager`] and [`Start`] (both `Zeroizing`, with a redacted `Debug`)
//! until the session copies them into its `VoiceSession`.

use std::cell::Cell;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use dl_core::gateway::protocol::voice_state_update_video;
use dl_core::store::Store;
use dl_voice::stream::{self, StreamCreate, StreamKey, StreamServerUpdate};
use dl_voice::{RetryBudget, VoiceFatal};
use tokio::sync::{mpsc, watch};
use zeroize::Zeroizing;

use crate::bridge::{ShareTarget, UiUpdate};

/// Longest wait for Discord's answer to our op 4 before it counts as a
/// failed attempt.
pub const SIGNAL_TIMEOUT: Duration = Duration::from_secs(10);
/// At most one op 4 for mute/deaf per this period (the gateway allows
/// 120 payloads per minute); the last state wins.
pub const FLAGS_INTERVAL: Duration = Duration::from_millis(500);
/// Our own «leave» op 4s whose null voice state has not arrived yet.
const MAX_PENDING_LEAVES: usize = 4;

/// I7: when the next attempt may start, from the call's one budget. A
/// counted end was reserved by the voice session itself; any other
/// failure reserves its attempt here. None: give up.
fn retry_time(budget: &RetryBudget, counted: bool, now: Instant) -> Option<Instant> {
    if counted && let Some(at) = budget.retry_at() {
        return Some(at);
    }
    budget.schedule_reconnect(now)
}

/// Into the voice loop, from the command loop and the gateway dispatch.
pub enum VoiceEvent {
    Join {
        guild: Option<u64>,
        channel: u64,
    },
    Leave,
    /// CALL_DELETE: the private call in this DM channel is over.
    CallEnded(u64),
    Mute(bool),
    Deaf(bool),
    /// A new READY: Discord dropped any voice connection of the old session.
    /// `session_id`: the gateway session, also found in our voice states.
    GatewayReady {
        me: u64,
        session_id: Zeroizing<String>,
        /// The gateway's READY count, stamped on Go Live ops (E14, I1).
        generation: u32,
    },
    /// Our own VOICE_STATE_UPDATE.
    OwnState {
        guild: Option<u64>,
        channel: Option<u64>,
        session_id: Zeroizing<String>,
    },
    /// VOICE_SERVER_UPDATE. `endpoint: None` means «wait for another one».
    Server {
        guild: Option<u64>,
        channel: Option<u64>,
        token: Zeroizing<String>,
        endpoint: Option<String>,
    },
    FocusCamera(Option<u64>),
    WatchStream(u64),
    StopWatching,
    Share {
        target: ShareTarget,
        on: bool,
        channel: Option<u64>,
    },
    VideoPanel {
        w: u32,
        h: u32,
    },
    /// STREAM_CREATE, STREAM_SERVER_UPDATE and STREAM_DELETE (Go Live).
    StreamCreate(StreamCreate),
    StreamServer(StreamServerUpdate),
    StreamDelete(StreamKey),
}

impl fmt::Debug for VoiceEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Join { guild, channel } => write!(f, "Join({guild:?}, {channel})"),
            Self::Leave => f.write_str("Leave"),
            Self::CallEnded(channel) => write!(f, "CallEnded({channel})"),
            Self::Mute(m) => write!(f, "Mute({m})"),
            Self::Deaf(d) => write!(f, "Deaf({d})"),
            Self::GatewayReady { .. } => f.write_str("GatewayReady"),
            Self::OwnState { channel, .. } => write!(f, "OwnState({channel:?})"),
            Self::Server { endpoint, .. } => write!(f, "Server(endpoint: {})", endpoint.is_some()),
            Self::FocusCamera(user) => write!(f, "FocusCamera({user:?})"),
            Self::WatchStream(user) => write!(f, "WatchStream({user})"),
            Self::StopWatching => f.write_str("StopWatching"),
            Self::Share { target, on, .. } => write!(f, "Share({target:?}, {on})"),
            Self::VideoPanel { w, h } => write!(f, "VideoPanel({w}×{h})"),
            Self::StreamCreate(c) => write!(f, "StreamCreate({})", c.stream_key),
            Self::StreamServer(u) => write!(
                f,
                "StreamServer({}, endpoint: {})",
                u.stream_key,
                u.endpoint.is_some()
            ),
            Self::StreamDelete(key) => write!(f, "StreamDelete({key})"),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Flags {
    pub mute: bool,
    pub deaf: bool,
}

/// Video wishes of the UI, for every session of the call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoCtl {
    /// Whose camera the voice session decodes (`None` while watching a
    /// Go Live: one decoder at a time).
    pub focus: Option<u64>,
    /// The video panel in physical pixels.
    pub panel: (u32, u32),
    /// Our camera is on.
    pub camera: bool,
    /// Bumped on every camera wish from the user, so a click after a
    /// failed start retries while other changes (focus, panel) never do.
    pub camera_wish: u32,
}

impl Default for VideoCtl {
    fn default() -> Self {
        Self {
            focus: None,
            panel: (1280, 720),
            camera: false,
            camera_wish: 0,
        }
    }
}

/// Which session: the call itself or one of its Go Live streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Voice,
    /// A second session against the stream server `server_id`: watching
    /// `watch`'s Go Live, or sending our screen (`None`).
    Stream {
        server_id: u64,
        watch: Option<u64>,
    },
}

/// What a session needs to connect.
pub struct Start {
    pub guild: Option<u64>,
    pub channel: u64,
    pub user_id: u64,
    pub session_id: Zeroizing<String>,
    pub token: Zeroizing<String>,
    pub endpoint: String,
    pub kind: Kind,
    /// One per call, shared by the voice session and its Go Live sessions
    /// across every reconnect (E07).
    pub retries: RetryBudget,
    /// The call's video decode quota, shared the same way (E10).
    pub decode: crate::video::DecodeQuota,
}

impl Start {
    /// The voice `server_id`: the guild, or the channel of a private call;
    /// for a Go Live, the stream's `rtc_server_id`.
    pub fn server_id(&self) -> u64 {
        match self.kind {
            Kind::Voice => self.guild.unwrap_or(self.channel),
            Kind::Stream { server_id, .. } => server_id,
        }
    }

    /// The DAVE group: the channel, or `rtc_server_id − 1` for a Go Live.
    pub fn dave_channel(&self) -> Option<u64> {
        match self.kind {
            Kind::Voice => Some(self.channel),
            Kind::Stream { server_id, .. } => stream::stream_dave_channel_id(server_id),
        }
    }
}

impl fmt::Debug for Start {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Start")
            .field("guild", &self.guild)
            .field("channel", &self.channel)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

/// How a session ended. `counted`: the voice session already reserved
/// this attempt in the call's `RetryBudget` (its own WebSocket retries);
/// otherwise the manager reserves it. One budget, each attempt counted
/// once (I7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    Reconnect {
        counted: bool,
    },
    /// The reason and, when Discord closed the WebSocket, its close code
    /// (`None`: we stopped it ourselves, e.g. on a malformed answer).
    Fatal(VoiceFatal, Option<u16>),
    /// A Go Live session finished for good (our capture stopped).
    Closed,
}

/// The two Go Live sessions a call can have at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// The stream we watch.
    Watch,
    /// Our own screen.
    Own,
}

#[derive(Debug)]
pub enum Step {
    /// A gateway payload (op 4) for the main gateway.
    Gateway(String),
    Start(Start),
    /// Drop the running session.
    Stop,
    Emit(UiUpdate),
    /// Call [`Manager::on_retry`] after this wait.
    Retry(Duration),
    /// Call [`Manager::on_deadline`] after this wait (replaces the last one).
    Deadline(Duration),
    /// Call [`Manager::on_flags_due`] after this wait.
    FlagsLater(Duration),
    /// New local mute/deaf for the running session.
    Flags(Flags),
    /// New video wishes for the running sessions.
    Video(VideoCtl),
    /// A Go Live payload (ops 18–20) for the main gateway, in order.
    StreamOp(String),
    StartStream(Role, Start),
    StopStream(Role),
    /// Call [`Manager::on_stream_timer`] after this wait (replaces the
    /// last one; it is always the earliest Go Live deadline).
    StreamTimer(Duration),
}

/// One Go Live: its key and, once Discord answered, its server.
struct GoLive {
    key: StreamKey,
    server_id: Option<u64>,
    server: Option<(Zeroizing<String>, String)>,
    running: bool,
    /// Discord must answer op 18 or op 20 with a server by then.
    answer_by: Option<Instant>,
    /// The watched stream's session dropped: try again then.
    retry_at: Option<Instant>,
}

impl GoLive {
    fn new(key: StreamKey, now: Instant) -> Self {
        Self {
            key,
            server_id: None,
            server: None,
            running: false,
            answer_by: Some(now + SIGNAL_TIMEOUT),
            retry_at: None,
        }
    }

    fn next_due(&self) -> Option<Instant> {
        match (self.answer_by, self.retry_at) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Target {
    guild: Option<u64>,
    channel: u64,
}

#[derive(Default)]
pub struct Manager {
    me: u64,
    /// Gateway session id from READY: only voice states carrying it are ours.
    gateway_session: Option<Zeroizing<String>>,
    target: Option<Target>,
    flags: Flags,
    session_id: Option<Zeroizing<String>>,
    server: Option<(Zeroizing<String>, String)>,
    running: bool,
    /// Waiting for the backoff timer before sending op 4 again.
    retrying: bool,
    /// When the last mute/deaf op 4 went out, and whether a newer state
    /// waits for [`FLAGS_INTERVAL`].
    flags_sent: Option<Instant>,
    flags_pending: bool,
    /// Guild (`None`: a DM) of each «leave» op 4 we sent whose null voice
    /// state may still arrive; it must not cancel a newer join.
    pending_leaves: Vec<Option<u64>>,
    video: VideoCtl,
    /// The Go Live we watch, and ours.
    watching: Option<GoLive>,
    streaming: Option<GoLive>,
    /// The call's reconnect budget (E07): new per join.
    retries: RetryBudget,
    /// The call's video decode quota (E10): new per join.
    decode: crate::video::DecodeQuota,
}

impl Manager {
    pub fn handle(&mut self, event: VoiceEvent) -> Vec<Step> {
        self.handle_at(event, Instant::now())
    }

    pub fn handle_at(&mut self, event: VoiceEvent, now: Instant) -> Vec<Step> {
        match event {
            VoiceEvent::Join { guild, channel } => self.join(guild, channel),
            VoiceEvent::Leave => self.leave(),
            VoiceEvent::CallEnded(channel) => self.call_ended(channel),
            VoiceEvent::Mute(mute) => self.set_flags(Flags { mute, ..self.flags }, now),
            VoiceEvent::Deaf(deaf) => self.set_flags(Flags { deaf, ..self.flags }, now),
            VoiceEvent::GatewayReady { me, session_id, .. } => {
                self.on_gateway_ready(me, session_id)
            }
            VoiceEvent::OwnState {
                guild,
                channel,
                session_id,
            } => self.on_own_state(guild, channel, session_id, now),
            VoiceEvent::Server {
                guild,
                channel,
                token,
                endpoint,
            } => self.on_server(guild, channel, token, endpoint),
            VoiceEvent::FocusCamera(user) => self.focus_camera(user),
            VoiceEvent::WatchStream(user) => self.watch_stream(user, now),
            // N5: an empty view stops both receivers.
            VoiceEvent::StopWatching => {
                let mut steps = Vec::new();
                self.stop_watching(&mut steps, true);
                if self.video.focus.take().is_some() {
                    steps.push(Step::Video(self.video));
                }
                steps
            }
            VoiceEvent::Share {
                target,
                on,
                channel,
            } => self.share(target, on, channel, now),
            VoiceEvent::VideoPanel { w, h } => {
                self.video.panel = (w, h);
                vec![Step::Video(self.video)]
            }
            VoiceEvent::StreamCreate(c) => self.on_stream_create(c),
            VoiceEvent::StreamServer(u) => self.on_stream_server(u, now),
            VoiceEvent::StreamDelete(key) => self.on_stream_delete(key),
        }
    }

    #[cfg(test)]
    pub fn in_voice(&self) -> Option<u64> {
        self.target.map(|t| t.channel)
    }

    fn op4(&self, channel: Option<u64>) -> Step {
        let guild = self.target.and_then(|t| t.guild);
        // Discord shows a deafened user as muted too.
        let mute = self.flags.mute || self.flags.deaf;
        // Other clients show our camera from `self_video`.
        Step::Gateway(voice_state_update_video(
            guild,
            channel,
            mute,
            self.flags.deaf,
            self.video.camera,
        ))
    }

    /// The «leave» op 4 for the current target.
    fn leave_op4(&mut self) -> Step {
        let guild = self.target.and_then(|t| t.guild);
        if self.pending_leaves.len() >= MAX_PENDING_LEAVES {
            self.pending_leaves.remove(0);
        }
        self.pending_leaves.push(guild);
        self.op4(None)
    }

    fn forget_connection(&mut self, steps: &mut Vec<Step>) {
        // A join or leave op 4 already carries the current flags.
        self.flags_pending = false;
        if std::mem::take(&mut self.running) {
            steps.push(Step::Stop);
        }
        self.session_id = None;
        self.server = None;
        self.retrying = false;
        // Video belongs to the call: Discord ends its streams with it.
        // I10: the UI hears that what it showed is gone.
        if self.watching.is_some() || self.video.focus.is_some() {
            steps.push(Step::Emit(UiUpdate::FocusCleared));
        }
        self.stop_watching(steps, false);
        self.stop_streaming(steps, false);
        if self.video.camera || self.video.focus.is_some() {
            if self.video.camera {
                steps.push(Step::Emit(UiUpdate::Sharing {
                    target: ShareTarget::Camera,
                    on: false,
                }));
            }
            self.video.camera = false;
            self.video.focus = None;
            steps.push(Step::Video(self.video));
        }
    }

    /// The Go Live key of `user` in the current call.
    fn stream_key(&self, user: u64) -> Option<StreamKey> {
        let t = self.target?;
        Some(match t.guild {
            Some(guild_id) => StreamKey::Guild {
                guild_id,
                channel_id: t.channel,
                user_id: user,
            },
            None => StreamKey::Call {
                channel_id: t.channel,
                user_id: user,
            },
        })
    }

    fn slot(&mut self, role: Role) -> &mut Option<GoLive> {
        match role {
            Role::Watch => &mut self.watching,
            Role::Own => &mut self.streaming,
        }
    }

    fn focus_camera(&mut self, user: Option<u64>) -> Vec<Step> {
        let mut steps = Vec::new();
        // One view at a time; «none» (N5) stops a Go Live too.
        self.stop_watching(&mut steps, true);
        if self.video.focus != user {
            self.video.focus = user;
            steps.push(Step::Video(self.video));
        }
        steps
    }

    fn watch_stream(&mut self, user: u64, now: Instant) -> Vec<Step> {
        let Some(key) = self.stream_key(user).filter(|_| user != self.me) else {
            return Vec::new();
        };
        if self.watching.as_ref().is_some_and(|w| w.key == key) {
            return Vec::new();
        }
        let mut steps = Vec::new();
        self.stop_watching(&mut steps, true);
        // One decoder: the camera in focus lets go first.
        if self.video.focus.take().is_some() {
            steps.push(Step::Video(self.video));
        }
        self.watching = Some(GoLive::new(key, now));
        steps.push(Step::StreamOp(stream::watch(key).to_string()));
        steps.extend(self.stream_timer(now));
        steps
    }

    /// Stop the stream we watch; `delete`: tell Discord (op 19).
    fn stop_watching(&mut self, steps: &mut Vec<Step>, delete: bool) {
        if let Some(w) = self.watching.take() {
            if w.running {
                steps.push(Step::StopStream(Role::Watch));
            }
            if delete {
                steps.push(Step::StreamOp(stream::delete(w.key).to_string()));
            }
        }
    }

    fn stop_streaming(&mut self, steps: &mut Vec<Step>, delete: bool) {
        if let Some(s) = self.streaming.take() {
            if s.running {
                steps.push(Step::StopStream(Role::Own));
            }
            if delete {
                steps.push(Step::StreamOp(stream::delete(s.key).to_string()));
            }
            steps.push(Step::Emit(UiUpdate::Sharing {
                target: ShareTarget::Screen,
                on: false,
            }));
        }
    }

    fn share(
        &mut self,
        target: ShareTarget,
        on: bool,
        channel: Option<u64>,
        now: Instant,
    ) -> Vec<Step> {
        let mut steps = Vec::new();
        // A1 review N3 and E03: a start needs a running voice session (not
        // a reconnect) in the very channel the click was made in. A
        // refusal turns the UI's button off again.
        let here = self.target.map(|t| t.channel);
        if on && (!self.running || self.retrying || channel.is_some_and(|c| Some(c) != here)) {
            if target == ShareTarget::Camera && self.video.camera {
                // Already on in this call: nothing to undo.
                return steps;
            }
            steps.push(Step::Emit(UiUpdate::Sharing { target, on: false }));
            steps.push(Step::Emit(UiUpdate::Error(
                t!(
                    "No se puede compartir todavía: la llamada se está conectando. \
                 Espera a «Conectado» y vuelve a intentarlo."
                )
                .into(),
            )));
            return steps;
        }
        match (target, on) {
            (ShareTarget::Camera, on) => {
                let changed = self.video.camera != on;
                // Siempre avisar: tras un fallo la interfaz puede reintentar
                // con el mismo valor y la sesión debe volver a intentarlo.
                if self.target.is_some() {
                    self.video.camera = on;
                    self.video.camera_wish = self.video.camera_wish.wrapping_add(1);
                    steps.push(Step::Video(self.video));
                    if changed {
                        steps.extend(self.announce(now));
                    }
                }
            }
            (ShareTarget::Screen, true) => {
                let (Some(t), Some(key)) = (self.target, self.stream_key(self.me)) else {
                    return steps;
                };
                if self.streaming.is_none() {
                    self.streaming = Some(GoLive::new(key, now));
                    steps.push(Step::StreamOp(
                        stream::create(t.guild, t.channel, None).to_string(),
                    ));
                    // Discord's client follows op 18 with op 22 «not
                    // paused»: a stream
                    // left paused shows nothing to the viewers.
                    steps.push(Step::StreamOp(stream::set_paused(key, false).to_string()));
                    steps.extend(self.stream_timer(now));
                }
            }
            (ShareTarget::Screen, false) => self.stop_streaming(&mut steps, true),
        }
        steps
    }

    fn on_stream_create(&mut self, c: StreamCreate) -> Vec<Step> {
        let mut steps = Vec::new();
        for role in [Role::Watch, Role::Own] {
            if let Some(live) = self.slot(role).as_mut()
                && live.key == c.stream_key
            {
                live.server_id = Some(c.rtc_server_id);
                steps.extend(self.try_start_stream(role));
            }
        }
        steps
    }

    fn on_stream_server(&mut self, u: StreamServerUpdate, now: Instant) -> Vec<Step> {
        let mut steps = Vec::new();
        let mut rearmed = false;
        for role in [Role::Watch, Role::Own] {
            let Some(live) = self.slot(role).as_mut() else {
                continue;
            };
            if live.key != u.stream_key {
                continue;
            }
            let server = match &u.endpoint {
                Some(endpoint) if !endpoint.is_empty() => Some((u.token.clone(), endpoint.clone())),
                _ => None,
            };
            // A repeated update must not restart our capture.
            if live.running && server == live.server {
                continue;
            }
            // A new server (or a null endpoint while it moves) replaces
            // the running stream session.
            if std::mem::take(&mut live.running) {
                steps.push(Step::StopStream(role));
            }
            // I8: while it moves, Discord must name the new server in time,
            // or the Go Live ends instead of staying busy for good.
            if server.is_none() && live.answer_by.is_none() {
                live.answer_by = Some(now + SIGNAL_TIMEOUT);
                rearmed = true;
            }
            live.server = server;
            steps.extend(self.try_start_stream(role));
        }
        if rearmed {
            steps.extend(self.stream_timer(now));
        }
        steps
    }

    fn on_stream_delete(&mut self, key: StreamKey) -> Vec<Step> {
        let mut steps = Vec::new();
        if self.watching.as_ref().is_some_and(|w| w.key == key) {
            self.stop_watching(&mut steps, false);
            steps.push(Step::Emit(UiUpdate::StreamEnded {
                user: stream_user(key),
            }));
        }
        // Our own stop already cleared `streaming`: this one is Discord's.
        if self.streaming.as_ref().is_some_and(|s| s.key == key) {
            self.stop_streaming(&mut steps, false);
            crate::voice_session::vlog::line("Discord cerró nuestro Go Live (STREAM_DELETE)");
            steps.push(Step::Emit(UiUpdate::Error(
                t!("Discord cerró tu transmisión de pantalla.").into(),
            )));
        }
        steps
    }

    fn try_start_stream(&mut self, role: Role) -> Vec<Step> {
        let (Some(target), me) = (self.target, self.me) else {
            return Vec::new();
        };
        // The stream session goes with the main voice session id.
        let Some(session_id) = self.session_id.clone().or(self.gateway_session.clone()) else {
            return Vec::new();
        };
        // E03: the key must still name our channel, and our own stream
        // (or someone else's for watching). A stale one is dropped.
        let Some(key) = self.slot(role).as_ref().map(|l| l.key) else {
            return Vec::new();
        };
        let user = stream_user(key);
        // N3: our Go Live goes only beside a running voice session.
        let orphan = role == Role::Own && (!self.running || self.retrying);
        if orphan || self.stream_key(user) != Some(key) || (user == me) != (role == Role::Own) {
            eprintln!("voz: clave de Go Live ajena al canal; se descarta");
            let mut steps = Vec::new();
            match role {
                Role::Watch => self.stop_watching(&mut steps, true),
                Role::Own => self.stop_streaming(&mut steps, true),
            }
            return steps;
        }
        let retries = self.retries.clone();
        let decode = self.decode.clone();
        let Some(live) = self.slot(role).as_mut() else {
            return Vec::new();
        };
        let (Some(server_id), Some((token, endpoint))) = (live.server_id, &live.server) else {
            return Vec::new();
        };
        // E07: during a backoff only the stream timer starts it again.
        if live.running || live.retry_at.is_some() {
            return Vec::new();
        }
        live.running = true;
        live.answer_by = None;
        live.retry_at = None;
        let watch = (role == Role::Watch).then(|| stream_user(live.key));
        vec![Step::StartStream(
            role,
            Start {
                guild: target.guild,
                channel: target.channel,
                user_id: me,
                session_id,
                token: token.clone(),
                endpoint: endpoint.clone(),
                kind: Kind::Stream { server_id, watch },
                retries,
                decode,
            },
        )]
    }

    /// A Go Live session finished by itself. A network drop of the stream
    /// we watch is retried with backoff; anything else ends it for us.
    pub fn on_stream_end(&mut self, role: Role, end: End) -> Vec<Step> {
        self.on_stream_end_at(role, end, Instant::now())
    }

    pub fn on_stream_end_at(&mut self, role: Role, end: End, now: Instant) -> Vec<Step> {
        let retries = self.retries.clone();
        if let Some(live) = self.slot(role).as_mut() {
            live.running = false;
            if role == Role::Watch
                && let End::Reconnect { counted } = end
                && let Some(at) = retry_time(&retries, counted, now)
            {
                live.retry_at = Some(at);
                return self.stream_timer(now).into_iter().collect();
            }
        }
        let mut steps = Vec::new();
        if end != End::Closed {
            crate::voice_session::vlog::line(&format!("terminó la sesión de Go Live ({end:?})"));
        }
        match role {
            Role::Watch => {
                if let Some(user) = self.watching.as_ref().map(|w| stream_user(w.key)) {
                    self.stop_watching(&mut steps, true);
                    steps.push(Step::Emit(UiUpdate::StreamEnded { user }));
                }
            }
            Role::Own => {
                let was_on = self.streaming.is_some();
                self.stop_streaming(&mut steps, true);
                // `Closed`: the capture ended and already said why.
                if was_on && end != End::Closed {
                    steps.push(Step::Emit(UiUpdate::Error(
                        t!(
                            "Se cortó la transmisión de pantalla: se perdió la conexión \
                         con el servidor de Discord."
                        )
                        .into(),
                    )));
                }
            }
        }
        steps
    }

    /// The earliest Go Live deadline, as a [`Step::StreamTimer`].
    fn stream_timer(&self, now: Instant) -> Option<Step> {
        let next = [&self.watching, &self.streaming]
            .into_iter()
            .flatten()
            .filter_map(GoLive::next_due)
            .min()?;
        Some(Step::StreamTimer(next.saturating_duration_since(now)))
    }

    /// A Go Live deadline passed: Discord never answered op 18 or op 20
    /// (no permission, a refusal, a lost op), or a retry is due.
    pub fn on_stream_timer(&mut self, now: Instant) -> Vec<Step> {
        let mut steps = Vec::new();
        let late = |live: &Option<GoLive>| {
            live.as_ref()
                .is_some_and(|l| !l.running && l.answer_by.is_some_and(|t| t <= now))
        };
        if late(&self.streaming) {
            self.stop_streaming(&mut steps, true);
            steps.push(Step::Emit(UiUpdate::Error(
                t!("Discord no respondió al intentar compartir la pantalla.").into(),
            )));
        }
        if late(&self.watching) {
            let user = self.watching.as_ref().map(|w| stream_user(w.key));
            self.stop_watching(&mut steps, true);
            if let Some(user) = user {
                steps.push(Step::Emit(UiUpdate::StreamEnded { user }));
            }
        }
        if let Some(w) = self.watching.as_mut()
            && w.retry_at.is_some_and(|t| t <= now)
        {
            w.retry_at = None;
            steps.extend(self.try_start_stream(Role::Watch));
        }
        steps.extend(self.stream_timer(now));
        steps
    }

    fn join(&mut self, guild: Option<u64>, channel: u64) -> Vec<Step> {
        let mut steps = Vec::new();
        self.forget_connection(&mut steps);
        self.target = Some(Target { guild, channel });
        self.retries = RetryBudget::default();
        self.decode = crate::video::DecodeQuota::default();
        steps.push(self.op4(Some(channel)));
        steps.push(Step::Deadline(SIGNAL_TIMEOUT));
        steps
    }

    fn leave(&mut self) -> Vec<Step> {
        if self.target.is_none() {
            return Vec::new();
        }
        let mut steps = Vec::new();
        self.forget_connection(&mut steps);
        steps.push(self.leave_op4());
        self.target = None;
        steps.push(Step::Emit(UiUpdate::VoiceDisconnected {
            reason: t!("Has salido de la llamada.").into(),
        }));
        steps
    }

    /// Feature 10: Discord ended the private call we are in.
    fn call_ended(&mut self, channel: u64) -> Vec<Step> {
        match self.target {
            Some(t) if t.guild.is_none() && t.channel == channel => {
                self.drop_call(t!("La llamada ha terminado."), true)
            }
            _ => Vec::new(),
        }
    }

    /// Ends the call for a reason the user must see.
    fn drop_call(&mut self, reason: &str, send_leave: bool) -> Vec<Step> {
        let mut steps = Vec::new();
        self.forget_connection(&mut steps);
        if send_leave {
            steps.push(self.leave_op4());
        }
        self.target = None;
        steps.push(Step::Emit(UiUpdate::VoiceDisconnected {
            reason: reason.into(),
        }));
        steps
    }

    fn set_flags(&mut self, flags: Flags, now: Instant) -> Vec<Step> {
        if flags == self.flags {
            return Vec::new();
        }
        self.flags = flags;
        // Local mute/deaf applies at once; Discord hears the last state.
        let mut steps = vec![Step::Flags(flags)];
        steps.extend(self.announce(now));
        steps
    }

    /// Mute, deaf or camera changed: op 4 now, or after [`FLAGS_INTERVAL`]
    /// since the last one (the last state wins).
    fn announce(&mut self, now: Instant) -> Vec<Step> {
        if self.target.is_none() || self.flags_pending {
            return Vec::new();
        }
        let wait = self.flags_sent.map_or(Duration::ZERO, |sent| {
            FLAGS_INTERVAL.saturating_sub(now.saturating_duration_since(sent))
        });
        if wait.is_zero() {
            self.flags_op4(now).into_iter().collect()
        } else {
            self.flags_pending = true;
            vec![Step::FlagsLater(wait)]
        }
    }

    fn flags_op4(&mut self, now: Instant) -> Option<Step> {
        let t = self.target?;
        self.flags_sent = Some(now);
        Some(self.op4(Some(t.channel)))
    }

    /// The [`FLAGS_INTERVAL`] wait ended: send the latest mute/deaf.
    pub fn on_flags_due(&mut self, now: Instant) -> Vec<Step> {
        if !std::mem::take(&mut self.flags_pending) {
            return Vec::new();
        }
        self.flags_op4(now).into_iter().collect()
    }

    fn on_gateway_ready(&mut self, me: u64, session_id: Zeroizing<String>) -> Vec<Step> {
        self.me = me;
        // C2: a new gateway session answers no leave of the old one.
        self.pending_leaves.clear();
        self.gateway_session = Some(session_id);
        let Some(t) = self.target else {
            return Vec::new();
        };
        // The old gateway session took its voice connection with it.
        let mut steps = Vec::new();
        self.forget_connection(&mut steps);
        steps.push(self.op4(Some(t.channel)));
        steps.push(Step::Deadline(SIGNAL_TIMEOUT));
        steps
    }

    fn on_own_state(
        &mut self,
        guild: Option<u64>,
        channel: Option<u64>,
        session_id: Zeroizing<String>,
        now: Instant,
    ) -> Vec<Step> {
        // Another client of this account (phone, browser): never ours, and
        // never the answer to one of our leaves (A1 review N4).
        if self
            .gateway_session
            .as_ref()
            .is_some_and(|ours| ours.as_str() != session_id.as_str())
        {
            return match (self.target, channel) {
                // Our voice moved to that device: Discord already dropped
                // us, and an op 4 «leave» would kick the other device.
                (Some(_), Some(_)) => {
                    self.drop_call(t!("Has entrado a la voz desde otro dispositivo."), false)
                }
                _ => Vec::new(),
            };
        }
        let Some(target) = self.target else {
            // C2: the answer to a leave may come after it; use it up now,
            // or a later real disconnect would be taken for it.
            if channel.is_none() {
                self.use_up_leave(guild);
            }
            return Vec::new();
        };
        match channel {
            // The null state of a voice we left: switching guilds (used up
            // here too, C2), or leaving and joining again quickly. Not
            // about the new join.
            None if guild != target.guild => {
                self.use_up_leave(guild);
                Vec::new()
            }
            None if self.use_up_leave(guild) => Vec::new(),
            // Disconnected by a moderator or by Discord, also while waiting
            // for a retry or for the answer to our op 4.
            None => self.drop_call(t!("Te desconectaron del canal de voz."), false),
            Some(channel) => {
                if guild != target.guild {
                    return Vec::new();
                }
                let pending = self.pending_leaves.contains(&guild);
                if channel != target.channel && pending {
                    // N4: a state of the channel we left, sent before our
                    // leave: neither a move nor our join's answer.
                    return Vec::new();
                }
                if channel == target.channel {
                    // C2: Discord handles op 4s in order, so a confirmed
                    // join comes after the answers to every earlier leave
                    // of this guild (or private calls).
                    self.pending_leaves.retain(|&g| g != guild);
                }
                // Moved by a moderator: follow. A running session restarts
                // with the new channel (B-2): its DAVE group and the member
                // list it sends belong to the channel.
                let mut steps = Vec::new();
                let moved = channel != target.channel;
                let mut camera = false;
                if moved {
                    if std::mem::take(&mut self.running) {
                        steps.push(Step::Stop);
                    }
                    let watched = self.watching.is_some();
                    // E03: what we shared was for the old channel. The new
                    // one needs a new click; the camera is off before the
                    // new session reads its wishes.
                    self.stop_watching(&mut steps, true);
                    self.stop_streaming(&mut steps, true);
                    camera = std::mem::take(&mut self.video.camera);
                    if camera {
                        steps.push(Step::Emit(UiUpdate::Sharing {
                            target: ShareTarget::Camera,
                            on: false,
                        }));
                    }
                    // Taken first: `camera || take()` would skip it (M2).
                    let focused = self.video.focus.take().is_some();
                    if camera || focused {
                        steps.push(Step::Video(self.video));
                    }
                    // I10: one owner for the focus; the UI drops its own.
                    if focused || watched {
                        steps.push(Step::Emit(UiUpdate::FocusCleared));
                    }
                }
                self.target = Some(Target { guild, channel });
                self.session_id = Some(session_id);
                if camera {
                    // Others see our camera from `self_video`.
                    steps.extend(self.announce(now));
                }
                steps.extend(self.try_start());
                steps
            }
        }
    }

    /// Uses up one pending leave of `guild`; `true` if there was one.
    fn use_up_leave(&mut self, guild: Option<u64>) -> bool {
        match self.pending_leaves.iter().position(|&g| g == guild) {
            Some(pos) => {
                self.pending_leaves.remove(pos);
                true
            }
            None => false,
        }
    }

    fn on_server(
        &mut self,
        guild: Option<u64>,
        channel: Option<u64>,
        token: Zeroizing<String>,
        endpoint: Option<String>,
    ) -> Vec<Step> {
        let Some(target) = self.target else {
            return Vec::new();
        };
        let ours = match target.guild {
            Some(g) => guild == Some(g),
            None => guild.is_none() && channel.is_none_or(|c| c == target.channel),
        };
        if !ours || self.retrying {
            return Vec::new();
        }
        let mut steps = Vec::new();
        // A new server (migration) replaces the running session.
        let was_running = std::mem::take(&mut self.running);
        if was_running {
            steps.push(Step::Stop);
        }
        match endpoint {
            Some(endpoint) if !endpoint.is_empty() => {
                // C4 (A1 review): a server replaced while running is a
                // reconnect too, null or not in between.
                if was_running {
                    self.suspend(&mut steps, target.channel);
                }
                self.server = Some((token, endpoint));
                steps.extend(self.try_start());
            }
            // The server is being allocated: wait for another update, but
            // not forever (C3).
            _ => {
                let had = self.server.take().is_some();
                if was_running || had {
                    self.suspend(&mut steps, target.channel);
                    steps.push(Step::Deadline(SIGNAL_TIMEOUT));
                }
            }
        }
        steps
    }

    /// C3: the voice connection is gone for now. Nothing keeps sending or
    /// watching on its behalf, and the UI shows that we are reconnecting.
    fn suspend(&mut self, steps: &mut Vec<Step>, channel: u64) {
        self.stop_streaming(steps, true);
        self.stop_watching(steps, true);
        // C4: the next session must not start the camera by itself before
        // the UI hears of this; turning it on again takes a new click. N6:
        // nor ask again for a camera the UI no longer shows.
        let camera = std::mem::take(&mut self.video.camera);
        let focused = self.video.focus.take().is_some();
        if focused {
            steps.push(Step::Emit(UiUpdate::FocusCleared));
        }
        if camera {
            steps.push(Step::Emit(UiUpdate::Sharing {
                target: ShareTarget::Camera,
                on: false,
            }));
        }
        if camera || focused {
            steps.push(Step::Video(self.video));
        }
        // N8: Discord hears «camera off» too.
        if camera {
            steps.extend(self.announce(Instant::now()));
        }
        steps.push(Step::Emit(UiUpdate::VoiceReconnecting { channel }));
    }

    fn try_start(&mut self) -> Vec<Step> {
        let (Some(target), Some(session_id), Some((token, endpoint))) =
            (self.target, &self.session_id, &self.server)
        else {
            return Vec::new();
        };
        if self.running || self.retrying {
            return Vec::new();
        }
        self.running = true;
        vec![
            Step::Start(Start {
                guild: target.guild,
                channel: target.channel,
                user_id: self.me,
                session_id: session_id.clone(),
                token: token.clone(),
                endpoint: endpoint.clone(),
                kind: Kind::Voice,
                retries: self.retries.clone(),
                decode: self.decode.clone(),
            }),
            Step::Flags(self.flags),
        ]
    }

    /// The running session finished by itself.
    pub fn on_session_end(&mut self, end: End) -> Vec<Step> {
        self.running = false;
        if self.target.is_none() {
            return Vec::new();
        }
        match end {
            // Disconnected: Discord already took us out; an op 4 «leave»
            // could only hit another session of this account.
            End::Fatal(reason, code) => {
                let text = fatal_text(reason, code);
                crate::voice_session::vlog::line(&format!("llamada terminada: {text}"));
                self.drop_call(&text, reason != VoiceFatal::Disconnected)
            }
            // Only Go Live sessions close by themselves: a voice session
            // never returns this, and it must not read as a server close.
            End::Closed => self.drop_call(t!("La llamada terminó."), true),
            End::Reconnect { counted } => {
                let now = Instant::now();
                let Some(at) = retry_time(&self.retries, counted, now) else {
                    return self.drop_call(t!("No se pudo reconectar a la voz."), true);
                };
                // VoiceAction::Reconnect ends that session for good: new op 4,
                // new VOICE_STATE_UPDATE + VOICE_SERVER_UPDATE, new session.
                self.session_id = None;
                self.server = None;
                self.retrying = true;
                let mut steps = Vec::new();
                if let Some(t) = self.target {
                    self.suspend(&mut steps, t.channel);
                }
                steps.push(Step::Retry(at.saturating_duration_since(now)));
                steps
            }
        }
    }

    pub fn on_retry(&mut self) -> Vec<Step> {
        if !std::mem::take(&mut self.retrying) {
            return Vec::new();
        }
        match self.target {
            Some(t) => vec![self.op4(Some(t.channel)), Step::Deadline(SIGNAL_TIMEOUT)],
            None => Vec::new(),
        }
    }

    /// No session started within [`SIGNAL_TIMEOUT`] of our op 4: counts as
    /// a failed attempt.
    pub fn on_deadline(&mut self) -> Vec<Step> {
        if self.target.is_none() || self.running || self.retrying {
            return Vec::new();
        }
        self.on_session_end(End::Reconnect { counted: false })
    }
}

fn stream_user(key: StreamKey) -> u64 {
    match key {
        StreamKey::Guild { user_id, .. } | StreamKey::Call { user_id, .. } => user_id,
    }
}

/// What the user reads when a call ends for good. Discord's close code is
/// included so a failure can be reported and looked up.
fn fatal_text(reason: VoiceFatal, code: Option<u16>) -> String {
    let base = match reason {
        VoiceFatal::Authentication => t!("Discord rechazó la conexión de voz"),
        VoiceFatal::Disconnected => t!("Te desconectaron del canal de voz"),
        VoiceFatal::RateLimited => t!("Demasiados intentos de conexión de voz. Espera un poco"),
        VoiceFatal::DaveRequired | VoiceFatal::UnsupportedDaveVersion => {
            t!("La llamada exige un cifrado de extremo a extremo no compatible")
        }
        VoiceFatal::UnknownEncryptionMode if code.is_none() => {
            t!("El servidor de voz pidió un cifrado no compatible")
        }
        VoiceFatal::BadRequest if code.is_none() => {
            t!("Discord envió datos de voz que DisCol no entiende")
        }
        VoiceFatal::UnknownProtocol
        | VoiceFatal::UnknownEncryptionMode
        | VoiceFatal::BadRequest => t!("El servidor de voz cerró la conexión"),
    };
    match code {
        Some(code) => tf!("{} (código {}).", base, code),
        None => format!("{base}."),
    }
}

/// State shared by the gateway dispatch and the voice session. Both run
/// on the network thread, so plain `Cell`s are enough.
#[derive(Default)]
pub struct Shared {
    /// Channel of the connected call (0: none). Its member list is sent by
    /// the voice session, which knows who is speaking.
    pub active: Cell<u64>,
    /// The store's members of `active` changed: send them again.
    pub dirty: Cell<bool>,
    /// The sound of the Go Live we watch (and its `server_id`): its session
    /// fills it and the call's mixes it, the one with the speakers.
    pub stream_sound: std::cell::RefCell<Option<(u64, crate::audio::Incoming)>>,
}

type Emit<'a> = &'a dyn Fn(UiUpdate);
type Session<'a> = Pin<Box<dyn Future<Output = End> + 'a>>;

/// Go Live payloads waiting for the main gateway, in order (unlike op 4,
/// where only the last state matters).
pub const STREAM_OPS: usize = 16;

/// A Go Live payload and the gateway READY it was made after (E14): the
/// gateway drops one from before its latest READY, even if it was still
/// in the backlog when that READY came.
pub type StreamOp = (u32, String);

/// Go Live payloads that did not fit in the channel. When this fills too,
/// the oldest op that is not a delete (op 19) goes: a lost delete leaves a
/// watch hanging on Discord's side, a lost create or watch only fails.
#[derive(Default)]
struct StreamBacklog(std::collections::VecDeque<StreamOp>);

const STREAM_BACKLOG: usize = 32;

impl StreamBacklog {
    fn is_delete(payload: &str) -> bool {
        serde_json::from_str::<serde_json::Value>(payload)
            .is_ok_and(|v| v.get("op").and_then(serde_json::Value::as_u64) == Some(19))
    }

    /// Queues `payload` behind what is already waiting, keeping the order.
    fn push(&mut self, payload: StreamOp, channel: &mpsc::Sender<StreamOp>) {
        let payload = if self.0.is_empty() {
            match channel.try_send(payload) {
                Ok(()) => return,
                Err(mpsc::error::TrySendError::Closed(_)) => return,
                Err(mpsc::error::TrySendError::Full(payload)) => payload,
            }
        } else {
            payload
        };
        self.0.push_back(payload);
        if self.0.len() > STREAM_BACKLOG {
            let victim = self
                .0
                .iter()
                .position(|(_, p)| !Self::is_delete(p))
                .unwrap_or(0);
            self.0.remove(victim);
            eprintln!("voz: cola de Go Live llena, se descarta una orden");
        }
    }

    /// Moves what fits into the channel, in order.
    fn flush(&mut self, channel: &mpsc::Sender<StreamOp>) {
        while let Some(payload) = self.0.pop_front() {
            match channel.try_send(payload) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Closed(_)) => self.0.clear(),
                Err(mpsc::error::TrySendError::Full(payload)) => {
                    self.0.push_front(payload);
                    return;
                }
            }
        }
    }
}

/// The voice loop. Never returns; it is dropped with the network task.
pub async fn run(
    events: &mut mpsc::UnboundedReceiver<VoiceEvent>,
    gateway: &watch::Sender<Option<String>>,
    stream_ops: &mpsc::Sender<StreamOp>,
    shared: &Shared,
    store: &Mutex<Store>,
    emit: Emit<'_>,
) {
    let mut manager = Manager::default();
    let (flags_tx, flags_rx) = watch::channel(Flags::default());
    let (video_tx, video_rx) = watch::channel(VideoCtl::default());
    let mut session: Option<Session<'_>> = None;
    // Go Live: the stream we watch and our own screen.
    let mut watching: Option<Session<'_>> = None;
    let mut streaming: Option<Session<'_>> = None;
    let retry = tokio::time::sleep(Duration::from_secs(86_400));
    tokio::pin!(retry);
    let mut armed = false;
    let deadline = tokio::time::sleep(Duration::from_secs(86_400));
    tokio::pin!(deadline);
    let mut deadline_armed = false;
    let flags_later = tokio::time::sleep(Duration::from_secs(86_400));
    tokio::pin!(flags_later);
    let mut flags_armed = false;
    let stream_timer = tokio::time::sleep(Duration::from_secs(86_400));
    tokio::pin!(stream_timer);
    let mut stream_armed = false;
    let mut backlog = StreamBacklog::default();
    // READYs seen, matching the gateway's count (E14).
    let mut readies = 0u32;
    loop {
        let steps = tokio::select! {
            event = events.recv() => match event {
                Some(event) => {
                    // A new connection: what waited is stale (net.rs
                    // drains the channel on READY for the same reason).
                    if let VoiceEvent::GatewayReady { generation, .. } = event {
                        backlog.0.clear();
                        readies = generation;
                    }
                    manager.handle(event)
                }
                None => return std::future::pending().await,
            },
            Ok(permit) = stream_ops.reserve(), if !backlog.0.is_empty() => {
                if let Some(payload) = backlog.0.pop_front() {
                    permit.send(payload);
                }
                backlog.flush(stream_ops);
                Vec::new()
            }
            end = async { session.as_mut().expect("guarded").await }, if session.is_some() => {
                session = None;
                manager.on_session_end(end)
            }
            end = async { watching.as_mut().expect("guarded").await }, if watching.is_some() => {
                watching = None;
                manager.on_stream_end(Role::Watch, end)
            }
            end = async { streaming.as_mut().expect("guarded").await }, if streaming.is_some() => {
                streaming = None;
                manager.on_stream_end(Role::Own, end)
            }
            () = &mut retry, if armed => {
                armed = false;
                manager.on_retry()
            }
            () = &mut deadline, if deadline_armed => {
                deadline_armed = false;
                manager.on_deadline()
            }
            () = &mut flags_later, if flags_armed => {
                flags_armed = false;
                manager.on_flags_due(Instant::now())
            }
            () = &mut stream_timer, if stream_armed => {
                stream_armed = false;
                manager.on_stream_timer(Instant::now())
            }
        };
        for step in steps {
            match step {
                // Only the last op 4 matters: it carries the whole state.
                Step::Gateway(payload) => {
                    gateway.send_replace(Some(payload));
                }
                Step::StreamOp(payload) => backlog.push((readies, payload), stream_ops),
                Step::Start(start) => {
                    session = Some(Box::pin(crate::voice_session::run(
                        start,
                        flags_rx.clone(),
                        video_rx.clone(),
                        shared,
                        store,
                        emit,
                    )));
                }
                Step::StartStream(role, start) => {
                    let run = Box::pin(crate::voice_session::run(
                        start,
                        flags_rx.clone(),
                        video_rx.clone(),
                        shared,
                        store,
                        emit,
                    ));
                    match role {
                        Role::Watch => watching = Some(run),
                        Role::Own => streaming = Some(run),
                    }
                }
                Step::Stop => session = None,
                Step::StopStream(Role::Watch) => watching = None,
                Step::StopStream(Role::Own) => streaming = None,
                Step::Emit(update) => emit(update),
                Step::Retry(wait) => {
                    // The budget already spreads it (E07, I7).
                    retry.as_mut().reset(tokio::time::Instant::now() + wait);
                    armed = true;
                }
                Step::Deadline(wait) => {
                    deadline.as_mut().reset(tokio::time::Instant::now() + wait);
                    deadline_armed = true;
                }
                Step::FlagsLater(wait) => {
                    flags_later
                        .as_mut()
                        .reset(tokio::time::Instant::now() + wait);
                    flags_armed = true;
                }
                Step::StreamTimer(wait) => {
                    stream_timer
                        .as_mut()
                        .reset(tokio::time::Instant::now() + wait);
                    stream_armed = true;
                }
                Step::Flags(flags) => {
                    flags_tx.send_replace(flags);
                }
                Step::Video(video) => {
                    video_tx.send_replace(video);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// M7: a full channel no longer drops ops silently; past the backlog
    /// the deletes (op 19) survive and order is kept.
    #[test]
    fn stream_ops_overflow_keeps_deletes() {
        let (tx, mut rx) = mpsc::channel(STREAM_OPS);
        let mut backlog = StreamBacklog::default();
        let op = |n: u64, i: usize| (0, serde_json::json!({"op": n, "d": {"i": i}}).to_string());
        for i in 0..STREAM_OPS {
            backlog.push(op(20, i), &tx);
        }
        backlog.push(op(19, 100), &tx);
        for i in 0..STREAM_BACKLOG + 8 {
            backlog.push(op(20, 200 + i), &tx);
        }
        assert_eq!(backlog.0.len(), STREAM_BACKLOG);
        // The gateway takes everything over time.
        let mut seen = Vec::new();
        loop {
            while let Ok((_, p)) = rx.try_recv() {
                seen.push(serde_json::from_str::<serde_json::Value>(&p).unwrap());
            }
            if backlog.0.is_empty() {
                break;
            }
            backlog.flush(&tx);
        }
        let ids: Vec<u64> = seen.iter().map(|v| v["d"]["i"].as_u64().unwrap()).collect();
        assert!(ids.contains(&100), "the delete was dropped: {ids:?}");
        assert!(ids.windows(2).all(|w| w[0] < w[1]), "order lost: {ids:?}");
        assert_eq!(ids.len(), STREAM_OPS + STREAM_BACKLOG);
    }

    const ME: u64 = 1;
    const GUILD: u64 = 9;
    const CHANNEL: u64 = 5;
    /// The gateway session; our voice states carry the same id.
    const SESSION: &str = "voice-session";

    fn op4(step: &Step) -> serde_json::Value {
        match step {
            Step::Gateway(s) => serde_json::from_str(s).unwrap(),
            other => panic!("not op 4: {other:?}"),
        }
    }

    fn ready() -> Manager {
        let mut m = Manager::default();
        let ready = VoiceEvent::GatewayReady {
            me: ME,
            session_id: Zeroizing::new(SESSION.into()),
            generation: 1,
        };
        assert!(m.handle(ready).is_empty());
        m
    }

    fn state(m: &mut Manager, channel: Option<u64>) -> Vec<Step> {
        m.handle(VoiceEvent::OwnState {
            guild: Some(GUILD),
            channel,
            session_id: Zeroizing::new("voice-session".into()),
        })
    }

    fn server(m: &mut Manager, endpoint: Option<&str>) -> Vec<Step> {
        m.handle(VoiceEvent::Server {
            guild: Some(GUILD),
            channel: None,
            token: Zeroizing::new("voice-token".into()),
            endpoint: endpoint.map(str::to_owned),
        })
    }

    fn joined() -> Manager {
        let mut m = ready();
        m.handle(VoiceEvent::Join {
            guild: Some(GUILD),
            channel: CHANNEL,
        });
        state(&mut m, Some(CHANNEL));
        let steps = server(&mut m, Some("x.discord.media"));
        assert!(matches!(steps[0], Step::Start(_)));
        m
    }

    /// Final review C3: losing the voice server stops our Go Live and the
    /// one we watch, tells the UI we are reconnecting and arms the signal
    /// deadline again; when it passes, it counts as a failed attempt.
    #[test]
    fn lost_voice_server_stops_streams_and_rearms_deadline() {
        let mut m = joined();
        let own = m.stream_key(ME).unwrap();
        m.handle(VoiceEvent::Share {
            target: ShareTarget::Screen,
            on: true,
            channel: None,
        });
        m.handle(stream_create(own, 200));
        m.handle(stream_server(own, Some("s.discord.media")));
        assert!(m.streaming.is_some());
        m.handle(VoiceEvent::Share {
            target: ShareTarget::Camera,
            on: true,
            channel: None,
        });
        let steps = server(&mut m, None);
        // C4: the camera does not come back by itself with the new session.
        assert!(!m.video.camera);
        assert!(
            steps
                .iter()
                .any(|s| matches!(s, Step::Video(v) if !v.camera)),
            "{steps:?}"
        );
        assert!(steps.iter().any(|s| matches!(s, Step::Stop)), "{steps:?}");
        assert!(
            steps
                .iter()
                .any(|s| matches!(s, Step::StopStream(Role::Own))),
            "{steps:?}"
        );
        assert!(m.streaming.is_none());
        assert!(
            steps
                .iter()
                .any(|s| matches!(s, Step::Emit(UiUpdate::VoiceReconnecting { .. }))),
            "{steps:?}"
        );
        assert!(
            steps.iter().any(|s| matches!(s, Step::Deadline(_))),
            "{steps:?}"
        );
        // No replacement in time: a failed attempt, retried.
        let steps = m.on_deadline();
        assert!(
            steps.iter().any(|s| matches!(s, Step::Retry(_))),
            "{steps:?}"
        );
    }

    /// Final review I8: a Go Live whose server goes away (null endpoint)
    /// and never comes back ends after the signal deadline instead of
    /// keeping the slot busy; §5: op 18 is followed by op 22 «not paused».
    #[test]
    fn own_stream_lost_server_times_out() {
        let mut m = joined();
        let own = m.stream_key(ME).unwrap();
        let t0 = Instant::now();
        let steps = m.handle_at(
            VoiceEvent::Share {
                target: ShareTarget::Screen,
                on: true,
                channel: None,
            },
            t0,
        );
        let ops: Vec<_> = steps
            .iter()
            .filter(|s| matches!(s, Step::StreamOp(_)))
            .map(stream_op)
            .collect();
        assert_eq!(ops[0]["op"], 18);
        assert_eq!(ops[1]["op"], 22);
        assert_eq!(ops[1]["d"]["paused"], false);
        m.handle_at(stream_create(own, 200), t0);
        m.handle_at(stream_server(own, Some("s.discord.media")), t0);
        assert!(m.streaming.as_ref().is_some_and(|s| s.running));
        let t1 = t0 + Duration::from_secs(60);
        let steps = m.handle_at(stream_server(own, None), t1);
        assert!(
            steps
                .iter()
                .any(|s| matches!(s, Step::StopStream(Role::Own))),
            "{steps:?}"
        );
        assert!(m.streaming.is_some());
        let steps = m.on_stream_timer(t1 + SIGNAL_TIMEOUT);
        assert!(m.streaming.is_none(), "{steps:?}");
        assert!(steps.iter().any(|s| matches!(
            s,
            Step::Emit(UiUpdate::Sharing {
                target: ShareTarget::Screen,
                on: false
            })
        )));
    }

    fn emitted(steps: &[Step], what: impl Fn(&UiUpdate) -> bool) -> bool {
        steps.iter().any(|s| matches!(s, Step::Emit(u) if what(u)))
    }

    /// A1 review N3: no capture starts while the voice connection is
    /// being set up again; the refusal turns the UI's button off.
    #[test]
    fn no_share_starts_while_reconnecting() {
        let mut m = joined();
        server(&mut m, None);
        for target in [ShareTarget::Screen, ShareTarget::Camera] {
            let steps = m.handle(VoiceEvent::Share {
                target,
                on: true,
                channel: Some(CHANNEL),
            });
            assert!(
                !steps.iter().any(|s| matches!(s, Step::StreamOp(_))),
                "{steps:?}"
            );
            assert!(
                emitted(
                    &steps,
                    |u| matches!(u, UiUpdate::Sharing { target: t, on: false } if *t == target)
                ),
                "{steps:?}"
            );
            // Never silent: the toast says why.
            assert!(
                emitted(&steps, |u| matches!(u, UiUpdate::Error(_))),
                "{steps:?}"
            );
        }
        assert!(m.streaming.is_none() && !m.video.camera);
    }

    /// Our Go Live cut from outside (network, Discord) tells the user; a
    /// capture that ended by itself already did.
    #[test]
    fn own_stream_cut_is_reported_once() {
        let live = || {
            let mut m = joined();
            let own = m.stream_key(ME).unwrap();
            m.handle(VoiceEvent::Share {
                target: ShareTarget::Screen,
                on: true,
                channel: None,
            });
            m.handle(stream_create(own, 200));
            m.handle(stream_server(own, Some("s.discord.media")));
            (m, own)
        };
        let error = |s: &[Step]| emitted(s, |u| matches!(u, UiUpdate::Error(_)));
        let (mut m, _) = live();
        assert!(error(
            &m.on_stream_end(Role::Own, End::Reconnect { counted: true })
        ));
        let (mut m, _) = live();
        assert!(!error(&m.on_stream_end(Role::Own, End::Closed)));
        let (mut m, own) = live();
        assert!(error(&m.handle(VoiceEvent::StreamDelete(own))));
        assert!(!error(&m.handle(VoiceEvent::StreamDelete(own))));
    }

    /// A1 review E03: a share clicked in one channel is not used in
    /// another one we were moved to before it arrived.
    #[test]
    fn share_click_is_bound_to_its_channel() {
        let mut m = joined();
        state(&mut m, Some(CHANNEL + 1));
        server(&mut m, Some("x.discord.media"));
        let steps = m.handle(VoiceEvent::Share {
            target: ShareTarget::Screen,
            on: true,
            channel: Some(CHANNEL),
        });
        assert!(m.streaming.is_none(), "{steps:?}");
        let steps = m.handle(VoiceEvent::Share {
            target: ShareTarget::Camera,
            on: true,
            channel: Some(CHANNEL),
        });
        assert!(!m.video.camera, "{steps:?}");
    }

    /// Feature 10: CALL_DELETE of the private call we are in ends the
    /// session (leave op 4 and a reason for the UI); any other is ignored.
    #[test]
    fn call_delete_ends_private_call() {
        const DM: u64 = 4242;
        let mut m = ready();
        m.handle(VoiceEvent::Join {
            guild: None,
            channel: DM,
        });
        assert!(m.handle(VoiceEvent::CallEnded(DM + 1)).is_empty());
        let steps = m.handle(VoiceEvent::CallEnded(DM));
        assert!(m.target.is_none(), "{steps:?}");
        assert!(
            steps.iter().any(|s| matches!(s, Step::Gateway(_))),
            "{steps:?}"
        );
        assert!(
            steps.iter().any(
                |s| matches!(s, Step::Emit(UiUpdate::VoiceDisconnected { reason }) if reason == "La llamada ha terminado.")
            ),
            "{steps:?}"
        );
        // A guild channel is never a private call.
        let mut m = joined();
        assert!(m.handle(VoiceEvent::CallEnded(CHANNEL)).is_empty());
        assert!(m.target.is_some());
    }

    /// A1 review N4: a positive state of the old channel still in flight
    /// after «leave A, join B» (same guild) is neither a move nor the
    /// join's answer; A's null after it is our leave, not a kick.
    #[test]
    fn stale_positive_state_does_not_cancel_join() {
        let mut m = joined();
        m.handle(VoiceEvent::Leave);
        m.handle(VoiceEvent::Join {
            guild: Some(GUILD),
            channel: CHANNEL + 1,
        });
        assert!(state(&mut m, Some(CHANNEL)).is_empty());
        let steps = state(&mut m, None);
        assert!(m.target.is_some(), "{steps:?}");
        state(&mut m, Some(CHANNEL + 1));
        let steps = server(&mut m, Some("x.discord.media"));
        assert!(
            steps.iter().any(|s| matches!(s, Step::Start(_))),
            "{steps:?}"
        );
    }

    /// A1 review C2: leave A (guild 9), join B in another guild; A's null
    /// arrives while B is the target. It is used up there, so a later
    /// kick in A after rejoining is seen.
    #[test]
    fn leave_answer_from_other_guild_is_used_up() {
        let mut m = joined();
        m.handle(VoiceEvent::Leave);
        m.handle(VoiceEvent::Join {
            guild: Some(GUILD + 1),
            channel: 77,
        });
        state(&mut m, None);
        assert!(m.pending_leaves.is_empty());
        // A null from another device of this account never uses one up.
        let mut m = joined();
        m.handle(VoiceEvent::Leave);
        m.handle(VoiceEvent::OwnState {
            guild: Some(GUILD),
            channel: None,
            session_id: Zeroizing::new("other-device".into()),
        });
        assert_eq!(m.pending_leaves.len(), 1);
    }

    /// A1 review N5: «no focus» stops whatever we watch, and stopping a
    /// Go Live drops a camera focus too.
    #[test]
    fn empty_view_stops_both_receivers() {
        let mut m = joined();
        m.handle(VoiceEvent::WatchStream(42));
        let steps = m.handle(VoiceEvent::FocusCamera(None));
        assert!(m.watching.is_none(), "{steps:?}");
        let mut m = joined();
        m.handle(VoiceEvent::FocusCamera(Some(42)));
        let steps = m.handle(VoiceEvent::StopWatching);
        assert!(m.video.focus.is_none(), "{steps:?}");
        assert!(
            steps
                .iter()
                .any(|s| matches!(s, Step::Video(v) if v.focus.is_none()))
        );
    }

    /// A1 review N6, N8 and I10: losing the server also forgets the
    /// focused camera (the next session must not ask for it again), tells
    /// the UI, and says «camera off» to Discord.
    #[test]
    fn suspend_forgets_focus_and_announces_camera_off() {
        let mut m = joined();
        m.handle(VoiceEvent::FocusCamera(Some(42)));
        m.handle(VoiceEvent::Share {
            target: ShareTarget::Camera,
            on: true,
            channel: Some(CHANNEL),
        });
        let steps = server(&mut m, None);
        assert!(m.video.focus.is_none());
        assert!(
            emitted(&steps, |u| matches!(u, UiUpdate::FocusCleared)),
            "{steps:?}"
        );
        let announced = steps
            .iter()
            .filter(|s| matches!(s, Step::Gateway(_)))
            .any(|s| op4(s)["d"]["self_video"] == false);
        let later = steps.iter().any(|s| matches!(s, Step::FlagsLater(_)));
        assert!(announced || later, "{steps:?}");
    }

    /// A1 review C4: a server replaced directly (no null between) is a
    /// reconnect too: the camera needs a new click.
    #[test]
    fn direct_server_change_suspends() {
        let mut m = joined();
        m.handle(VoiceEvent::Share {
            target: ShareTarget::Camera,
            on: true,
            channel: Some(CHANNEL),
        });
        let steps = server(&mut m, Some("y.discord.media"));
        assert!(!m.video.camera, "{steps:?}");
        assert!(
            steps.iter().any(|s| matches!(s, Step::Start(_))),
            "{steps:?}"
        );
    }

    /// I10: a move tells the UI that the focused video is gone.
    #[test]
    fn move_clears_ui_focus() {
        let mut m = joined();
        m.handle(VoiceEvent::FocusCamera(Some(42)));
        let steps = state(&mut m, Some(CHANNEL + 1));
        assert!(
            emitted(&steps, |u| matches!(u, UiUpdate::FocusCleared)),
            "{steps:?}"
        );
        let mut m = joined();
        let steps = state(&mut m, Some(CHANNEL + 1));
        assert!(!emitted(&steps, |u| matches!(u, UiUpdate::FocusCleared)));
    }

    /// Final review C2: the answer to our leave that arrives after the
    /// leave is used up then, and a later real disconnect is not taken
    /// for it.
    #[test]
    fn late_leave_answer_does_not_hide_a_kick() {
        let mut m = joined();
        m.handle(VoiceEvent::Leave);
        // Discord's answer to our leave, with no call left.
        assert!(state(&mut m, None).is_empty());
        m.handle(VoiceEvent::Join {
            guild: Some(GUILD),
            channel: CHANNEL,
        });
        state(&mut m, Some(CHANNEL));
        server(&mut m, Some("x.discord.media"));
        // A moderator disconnects us.
        let steps = state(&mut m, None);
        assert!(
            steps
                .iter()
                .any(|s| matches!(s, Step::Emit(UiUpdate::VoiceDisconnected { .. }))),
            "{steps:?}"
        );
        assert!(m.target.is_none());
    }

    /// C2: a confirmed join or a new READY ends older pending leaves.
    #[test]
    fn confirmed_join_clears_older_leaves() {
        let mut m = joined();
        m.handle(VoiceEvent::Leave);
        m.handle(VoiceEvent::Join {
            guild: Some(GUILD),
            channel: CHANNEL,
        });
        // The leave's answer never came; the join is confirmed.
        state(&mut m, Some(CHANNEL));
        assert!(m.pending_leaves.is_empty());
        let steps = state(&mut m, None);
        assert!(m.target.is_none(), "{steps:?}");
    }

    /// B-2: a moderator moves us without a new VOICE_SERVER_UPDATE. The
    /// session restarts with the new channel (DAVE groups and the UI's
    /// member lists are per channel); the same channel changes nothing.
    #[test]
    fn channel_move_updates_session() {
        let mut m = joined();
        assert!(state(&mut m, Some(CHANNEL)).is_empty());
        let steps = state(&mut m, Some(CHANNEL + 1));
        assert!(matches!(steps[0], Step::Stop), "{steps:?}");
        let Step::Start(start) = &steps[1] else {
            panic!("{steps:?}");
        };
        assert_eq!(start.channel, CHANNEL + 1);
        assert_eq!(start.server_id(), GUILD);
        assert_eq!(m.in_voice(), Some(CHANNEL + 1));
        // Leaving afterwards leaves the new channel's guild.
        let steps = m.handle(VoiceEvent::Leave);
        assert!(steps.iter().any(|s| matches!(s, Step::Gateway(_))));
    }

    /// E03: a move ends our screen share (op 19 for the old channel's
    /// key), the stream we watch and the camera, before the new session
    /// starts; the new channel needs a new click.
    #[test]
    fn move_revokes_shares() {
        let mut m = joined();
        let own = m.stream_key(ME).unwrap();
        m.handle(VoiceEvent::Share {
            target: ShareTarget::Screen,
            on: true,
            channel: None,
        });
        m.handle(stream_create(own, 200));
        m.handle(stream_server(own, Some("s.discord.media")));
        m.handle(VoiceEvent::WatchStream(42));
        m.handle(VoiceEvent::Share {
            target: ShareTarget::Camera,
            on: true,
            channel: None,
        });
        let steps = state(&mut m, Some(CHANNEL + 1));
        assert!(
            steps
                .iter()
                .any(|s| matches!(s, Step::StopStream(Role::Own))),
            "{steps:?}"
        );
        assert!(m.streaming.is_none() && m.watching.is_none());
        let deletes = steps
            .iter()
            .filter(|s| matches!(s, Step::StreamOp(_)))
            .map(stream_op)
            .filter(|op| op["op"] == 19)
            .count();
        assert_eq!(deletes, 2, "{steps:?}");
        // The camera is off before the new session reads its wishes.
        let video = steps
            .iter()
            .position(|s| matches!(s, Step::Video(v) if !v.camera));
        let start = steps.iter().position(|s| matches!(s, Step::Start(_)));
        assert!(video.is_some() && video < start, "{steps:?}");
        assert!(!m.video.camera);
        assert!(steps.iter().any(|s| matches!(
            s,
            Step::Emit(UiUpdate::Sharing {
                target: ShareTarget::Camera,
                on: false
            })
        )));
        // Discord hears that our camera is off (now, or after the op 4
        // interval).
        let later = steps.iter().any(|s| matches!(s, Step::FlagsLater(_)));
        let now = steps
            .iter()
            .filter(|s| matches!(s, Step::Gateway(_)))
            .any(|s| op4(s)["d"]["self_video"] == false && op4(s)["d"]["channel_id"] == "6");
        assert!(later || now, "{steps:?}");
    }

    /// Review M2: a move with our camera on also clears the focus.
    #[test]
    fn move_with_camera_on_clears_focus() {
        let mut m = joined();
        m.handle(VoiceEvent::Share {
            target: ShareTarget::Camera,
            on: true,
            channel: None,
        });
        m.handle(VoiceEvent::FocusCamera(Some(42)));
        assert!(m.video.focus.is_some());
        let steps = state(&mut m, Some(CHANNEL + 1));
        assert!(m.video.focus.is_none(), "focus survived the move");
        let video = steps.iter().find_map(|s| match s {
            Step::Video(v) => Some(*v),
            _ => None,
        });
        assert!(
            video.is_some_and(|v| !v.camera && v.focus.is_none()),
            "{steps:?}"
        );
    }

    #[test]
    fn join_flow_emits_op4() {
        let mut m = ready();
        let steps = m.handle(VoiceEvent::Join {
            guild: Some(GUILD),
            channel: CHANNEL,
        });
        assert_eq!(steps.len(), 2);
        assert!(matches!(steps[1], Step::Deadline(SIGNAL_TIMEOUT)));
        let d = &op4(&steps[0])["d"];
        assert_eq!(op4(&steps[0])["op"], 4);
        assert_eq!(d["guild_id"], "9");
        assert_eq!(d["channel_id"], "5");
        assert_eq!(d["self_mute"], false);

        // Nothing starts until both halves arrived; a null endpoint waits.
        assert!(server(&mut m, None).is_empty());
        assert!(state(&mut m, Some(CHANNEL)).is_empty());
        // Another guild's server update is not ours.
        assert!(
            m.handle(VoiceEvent::Server {
                guild: Some(77),
                channel: None,
                token: Zeroizing::new("t".into()),
                endpoint: Some("y.discord.media".into()),
            })
            .is_empty()
        );
        let steps = server(&mut m, Some("x.discord.media"));
        let Step::Start(start) = &steps[0] else {
            panic!("{steps:?}");
        };
        assert_eq!(start.server_id(), GUILD);
        assert_eq!(start.user_id, ME);
        assert_eq!(start.endpoint, "x.discord.media");
        assert_eq!(start.session_id.as_str(), "voice-session");
        assert_eq!(start.token.as_str(), "voice-token");
        // Debug never shows the secrets.
        let shown = format!("{steps:?}");
        assert!(!shown.contains("voice-token") && !shown.contains("voice-session"));

        // Mute and deaf resend op 4 with the flags.
        let steps = m.handle(VoiceEvent::Deaf(true));
        assert!(matches!(steps[0], Step::Flags(Flags { deaf: true, .. })));
        let d = &op4(&steps[1])["d"];
        assert_eq!(
            (d["self_mute"].as_bool(), d["self_deaf"].as_bool()),
            (Some(true), Some(true))
        );
        assert!(m.handle(VoiceEvent::Deaf(true)).is_empty());

        // A private call: no guild, the channel is the server id.
        let mut m = ready();
        let d = &op4(&m.handle(VoiceEvent::Join {
            guild: None,
            channel: 7,
        })[0])["d"];
        assert_eq!(d["guild_id"], serde_json::Value::Null);
        m.handle(VoiceEvent::OwnState {
            guild: None,
            channel: Some(7),
            session_id: Zeroizing::new(SESSION.into()),
        });
        let steps = m.handle(VoiceEvent::Server {
            guild: None,
            channel: Some(7),
            token: Zeroizing::new("t".into()),
            endpoint: Some("z.discord.media".into()),
        });
        let Step::Start(start) = &steps[0] else {
            panic!("{steps:?}");
        };
        assert_eq!(start.server_id(), 7);
    }

    #[test]
    fn leave_clears_state() {
        let mut m = joined();
        assert_eq!(m.in_voice(), Some(CHANNEL));
        let steps = m.handle(VoiceEvent::Leave);
        assert!(matches!(steps[0], Step::Stop));
        let d = &op4(&steps[1])["d"];
        assert_eq!(d["guild_id"], "9");
        assert_eq!(d["channel_id"], serde_json::Value::Null);
        assert!(matches!(
            steps[2],
            Step::Emit(UiUpdate::VoiceDisconnected { .. })
        ));
        assert_eq!(m.in_voice(), None);
        // Nothing is left to start or to leave.
        assert!(server(&mut m, Some("x.discord.media")).is_empty());
        assert!(state(&mut m, Some(CHANNEL)).is_empty());
        assert!(m.handle(VoiceEvent::Leave).is_empty());

        // Disconnected by someone else: stop, tell the UI, no op 4.
        let mut m = joined();
        let steps = state(&mut m, None);
        assert!(matches!(steps[0], Step::Stop));
        assert!(matches!(
            steps[1],
            Step::Emit(UiUpdate::VoiceDisconnected { .. })
        ));
        assert_eq!(steps.len(), 2);
        assert_eq!(m.in_voice(), None);
    }

    /// dl-voice's budget: five attempts per call (I7: the only one).
    const BUDGET: usize = 5;

    /// I7: one retry policy. Every failure the manager sees takes one
    /// attempt from the call's budget, the waits grow, and the sixth gives
    /// up; an attempt dl-voice already reserved is not taken twice.
    #[test]
    fn reconnect_backoff_schedule() {
        let mut m = joined();
        let mut seen = Vec::new();
        for _ in 0..BUDGET {
            let steps = m.on_session_end(End::Reconnect { counted: false });
            let [
                Step::Emit(UiUpdate::VoiceReconnecting { .. }),
                Step::Retry(wait),
            ] = steps.as_slice()
            else {
                panic!("{steps:?}");
            };
            seen.push(wait.as_millis());
            // Late halves of the old session are ignored while waiting.
            assert!(server(&mut m, Some("x.discord.media")).is_empty());
            let steps = m.on_retry();
            assert_eq!(op4(&steps[0])["d"]["channel_id"], "5");
            state(&mut m, Some(CHANNEL));
            assert!(matches!(
                server(&mut m, Some("x.discord.media"))[0],
                Step::Start(_)
            ));
        }
        assert!((700..=1300).contains(&seen[0]), "{seen:?}");
        assert!(seen.windows(2).all(|w| w[0] < w[1]), "{seen:?}");
        // The sixth failure in a row gives up and leaves.
        let steps = m.on_session_end(End::Reconnect { counted: false });
        assert_eq!(op4(&steps[0])["d"]["channel_id"], serde_json::Value::Null);
        assert!(matches!(
            steps[1],
            Step::Emit(UiUpdate::VoiceDisconnected { .. })
        ));
        assert_eq!(m.in_voice(), None);

        // dl-voice reserved its own retries: the manager waits for that
        // time and does not take another attempt for them.
        let mut m = joined();
        let budget = m.retries.clone();
        let mut last = Instant::now();
        for _ in 0..BUDGET - 1 {
            last = budget.schedule_reconnect(Instant::now()).unwrap();
            let steps = m.on_session_end(End::Reconnect { counted: true });
            assert!(retry_wait_ms(&steps) > 0, "{steps:?}");
            m.on_retry();
            state(&mut m, Some(CHANNEL));
            server(&mut m, Some("x.discord.media"));
        }
        assert_eq!(budget.retry_at(), Some(last));
        // One attempt is left for a failure of our own.
        let steps = m.on_session_end(End::Reconnect { counted: false });
        assert!(retry_wait_ms(&steps) > 0, "{steps:?}");

        // Fatal: leave at once.
        let mut m = joined();
        let steps = m.on_session_end(End::Fatal(VoiceFatal::Authentication, Some(4004)));
        assert_eq!(op4(&steps[0])["d"]["channel_id"], serde_json::Value::Null);
        assert_eq!(m.in_voice(), None);
    }

    /// The close code reaches the user; a normal call never reads as a
    /// server close when its session returns `Closed`.
    #[test]
    fn fatal_text_carries_the_close_code() {
        assert_eq!(
            fatal_text(VoiceFatal::BadRequest, Some(4020)),
            "El servidor de voz cerró la conexión (código 4020)."
        );
        assert_eq!(
            fatal_text(VoiceFatal::BadRequest, None),
            "Discord envió datos de voz que DisCol no entiende."
        );
        assert_eq!(
            fatal_text(VoiceFatal::Authentication, Some(4004)),
            "Discord rechazó la conexión de voz (código 4004)."
        );
        let mut m = joined();
        let steps = m.on_session_end(End::Closed);
        let shown: Vec<_> = steps
            .iter()
            .filter_map(|s| match s {
                Step::Emit(UiUpdate::VoiceDisconnected { reason }) => Some(reason.to_string()),
                _ => None,
            })
            .collect();
        assert_eq!(shown, ["La llamada terminó."]);
    }

    fn retry_wait_ms(steps: &[Step]) -> u128 {
        match steps {
            [
                Step::Emit(UiUpdate::VoiceReconnecting { .. }),
                Step::Retry(wait),
            ] => wait.as_millis(),
            other => panic!("{other:?}"),
        }
    }

    fn retry_wait(steps: &[Step]) -> u64 {
        match steps {
            [
                Step::Emit(UiUpdate::VoiceReconnecting { .. }),
                Step::Retry(wait),
            ] => wait.as_secs(),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn op4_timeout_counts_as_reconnect() {
        let mut m = ready();
        m.handle(VoiceEvent::Join {
            guild: Some(GUILD),
            channel: CHANNEL,
        });
        let mut seen = Vec::new();
        for _ in 0..BUDGET {
            // Discord never answers the op 4.
            seen.push(retry_wait_ms(&m.on_deadline()));
            // A stale deadline while waiting for the retry changes nothing.
            assert!(m.on_deadline().is_empty());
            let steps = m.on_retry();
            assert_eq!(op4(&steps[0])["d"]["channel_id"], "5");
            assert!(matches!(steps[1], Step::Deadline(SIGNAL_TIMEOUT)));
        }
        assert!(seen.windows(2).all(|w| w[0] < w[1]), "{seen:?}");
        let steps = m.on_deadline();
        assert_eq!(op4(&steps[0])["d"]["channel_id"], serde_json::Value::Null);
        assert!(matches!(
            steps[1],
            Step::Emit(UiUpdate::VoiceDisconnected { .. })
        ));
        assert_eq!(m.in_voice(), None);

        // Once the session runs, the deadline is ignored.
        let mut m = joined();
        assert!(m.on_deadline().is_empty());
    }

    #[test]
    fn other_session_voice_state_ignored() {
        let mut m = ready();
        m.handle(VoiceEvent::Join {
            guild: Some(GUILD),
            channel: CHANNEL,
        });
        let other = |channel| VoiceEvent::OwnState {
            guild: Some(GUILD),
            channel,
            session_id: Zeroizing::new("phone-session".into()),
        };
        // The phone leaving voice is not about us.
        assert!(m.handle(other(None)).is_empty());
        assert_eq!(m.in_voice(), Some(CHANNEL));
        // Its session id is never adopted: the server update cannot start.
        state(&mut m, Some(CHANNEL));
        let mut m2 = ready();
        m2.handle(VoiceEvent::Join {
            guild: Some(GUILD),
            channel: CHANNEL,
        });
        m2.handle(other(Some(CHANNEL)));
        assert!(server(&mut m2, Some("x.discord.media")).is_empty());

        // The phone joined voice: Discord moved our voice there. Hang up
        // without an op 4 «leave», which would kick the phone.
        let mut m = joined();
        let steps = m.handle(other(Some(6)));
        assert!(matches!(steps[0], Step::Stop));
        assert!(matches!(
            steps[1],
            Step::Emit(UiUpdate::VoiceDisconnected { .. })
        ));
        assert!(!steps.iter().any(|s| matches!(s, Step::Gateway(_))));
        assert_eq!(m.in_voice(), None);

        // Fatal(Disconnected) does not send the «leave» either.
        let mut m = joined();
        let steps = m.on_session_end(End::Fatal(VoiceFatal::Disconnected, Some(4014)));
        assert!(!steps.iter().any(|s| matches!(s, Step::Gateway(_))));
        assert_eq!(m.in_voice(), None);
    }

    #[test]
    fn kicked_while_retrying_cancels() {
        let mut m = joined();
        retry_wait(&m.on_session_end(End::Reconnect { counted: true }));
        // A moderator disconnects us during the backoff.
        let steps = state(&mut m, None);
        assert!(matches!(
            steps[..],
            [Step::Emit(UiUpdate::VoiceDisconnected { .. })]
        ));
        assert!(m.on_retry().is_empty());
        assert_eq!(m.in_voice(), None);

        // Also before Discord answered our op 4.
        let mut m = ready();
        m.handle(VoiceEvent::Join {
            guild: Some(GUILD),
            channel: CHANNEL,
        });
        let steps = state(&mut m, None);
        assert!(matches!(
            steps[..],
            [Step::Emit(UiUpdate::VoiceDisconnected { .. })]
        ));
        assert!(m.on_deadline().is_empty());
    }

    fn own(m: &mut Manager, guild: Option<u64>, channel: Option<u64>) -> Vec<Step> {
        m.handle(VoiceEvent::OwnState {
            guild,
            channel,
            session_id: Zeroizing::new(SESSION.into()),
        })
    }

    #[test]
    fn switch_guild_to_dm_keeps_new_join() {
        let mut m = joined();
        // Join a DM call: Discord then reports that we left the guild.
        m.handle(VoiceEvent::Join {
            guild: None,
            channel: 7,
        });
        assert!(own(&mut m, Some(GUILD), None).is_empty());
        assert_eq!(m.in_voice(), Some(7));
        own(&mut m, None, Some(7));
        let steps = m.handle(VoiceEvent::Server {
            guild: None,
            channel: Some(7),
            token: Zeroizing::new("t".into()),
            endpoint: Some("z.discord.media".into()),
        });
        assert!(matches!(steps[0], Step::Start(_)));

        // And from the DM to another guild.
        m.handle(VoiceEvent::Join {
            guild: Some(77),
            channel: 70,
        });
        assert!(own(&mut m, None, None).is_empty());
        assert_eq!(m.in_voice(), Some(70));
        // A kick in the new guild still hangs up.
        assert!(matches!(
            own(&mut m, Some(77), None)[..],
            [Step::Emit(UiUpdate::VoiceDisconnected { .. })]
        ));
    }

    #[test]
    fn rejoin_quickly_survives_old_leave() {
        let mut m = joined();
        m.handle(VoiceEvent::Leave);
        m.handle(VoiceEvent::Join {
            guild: Some(GUILD),
            channel: CHANNEL,
        });
        // The null state of the leave arrives after the new join.
        assert!(own(&mut m, Some(GUILD), None).is_empty());
        assert_eq!(m.in_voice(), Some(CHANNEL));
        state(&mut m, Some(CHANNEL));
        assert!(matches!(
            server(&mut m, Some("x.discord.media"))[0],
            Step::Start(_)
        ));
        // Only once: a second null state is a real disconnect.
        assert!(matches!(
            own(&mut m, Some(GUILD), None)[..],
            [Step::Stop, Step::Emit(UiUpdate::VoiceDisconnected { .. })]
        ));
    }

    #[test]
    fn mute_toggle_rate_limited() {
        let mut m = joined();
        let t0 = Instant::now();
        let ops = |steps: &[Step]| {
            steps
                .iter()
                .filter(|s| matches!(s, Step::Gateway(_)))
                .count()
        };
        let steps = m.handle_at(VoiceEvent::Mute(true), t0);
        assert_eq!(ops(&steps), 1);
        // Toggling fast: applied locally at once, op 4 waits.
        let steps = m.handle_at(VoiceEvent::Mute(false), t0 + Duration::from_millis(100));
        assert!(matches!(steps[0], Step::Flags(Flags { mute: false, .. })));
        assert_eq!(ops(&steps), 0);
        assert!(matches!(steps[1], Step::FlagsLater(w) if w == Duration::from_millis(400)));
        let steps = m.handle_at(VoiceEvent::Mute(true), t0 + Duration::from_millis(200));
        assert_eq!(steps.len(), 1, "{steps:?}");
        // When the wait ends, one op 4 with the last state.
        let steps = m.on_flags_due(t0 + Duration::from_millis(500));
        assert_eq!(steps.len(), 1);
        assert_eq!(op4(&steps[0])["d"]["self_mute"], true);
        assert!(m.on_flags_due(t0 + Duration::from_millis(600)).is_empty());
        // After the interval, at once again.
        let steps = m.handle_at(VoiceEvent::Deaf(true), t0 + Duration::from_millis(1100));
        assert_eq!(ops(&steps), 1);
    }

    fn stream_create(key: StreamKey, rtc: u64) -> VoiceEvent {
        VoiceEvent::StreamCreate(StreamCreate {
            stream_key: key,
            rtc_server_id: rtc,
            rtc_channel_id: CHANNEL,
            region: None,
            viewer_ids: Vec::new(),
            paused: false,
        })
    }

    fn stream_server(key: StreamKey, endpoint: Option<&str>) -> VoiceEvent {
        VoiceEvent::StreamServer(StreamServerUpdate {
            stream_key: key,
            endpoint: endpoint.map(str::to_owned),
            token: Zeroizing::new("stream-token".into()),
            guild_id: Some(GUILD),
        })
    }

    fn stream_op(step: &Step) -> serde_json::Value {
        match step {
            Step::StreamOp(s) => serde_json::from_str(s).unwrap(),
            other => panic!("not a Go Live op: {other:?}"),
        }
    }

    /// Watching a Go Live: op 20, then STREAM_CREATE and a server with an
    /// endpoint open a second session against `rtc_server_id` with the
    /// call's session id and DAVE group `rtc_server_id − 1`.
    #[test]
    fn stream_watch_opens_second_session() {
        let mut m = joined();
        let key = StreamKey::Guild {
            guild_id: GUILD,
            channel_id: CHANNEL,
            user_id: 42,
        };
        let steps = m.handle(VoiceEvent::WatchStream(42));
        assert_eq!(steps.len(), 2, "{steps:?}");
        assert!(matches!(steps[1], Step::StreamTimer(SIGNAL_TIMEOUT)));
        let op = stream_op(&steps[0]);
        assert_eq!(op["op"], 20);
        assert_eq!(op["d"]["stream_key"], "guild:9:5:42");
        // Watching the same stream again sends nothing.
        assert!(m.handle(VoiceEvent::WatchStream(42)).is_empty());

        assert!(m.handle(stream_create(key, 100)).is_empty());
        // A null endpoint: wait for the next update.
        assert!(m.handle(stream_server(key, None)).is_empty());
        let steps = m.handle(stream_server(key, Some("s.discord.media")));
        let [Step::StartStream(Role::Watch, start)] = &steps[..] else {
            panic!("{steps:?}");
        };
        assert_eq!(
            start.kind,
            Kind::Stream {
                server_id: 100,
                watch: Some(42)
            }
        );
        assert_eq!(start.server_id(), 100);
        assert_eq!(start.dave_channel(), Some(99));
        assert_eq!(start.session_id.as_str(), SESSION);
        assert_eq!(start.token.as_str(), "stream-token");
        assert_eq!(start.endpoint, "s.discord.media");
        // The same server again keeps the running session.
        assert!(
            m.handle(stream_server(key, Some("s.discord.media")))
                .is_empty()
        );

        // Stop watching: drop the session and tell Discord (op 19).
        let steps = m.handle(VoiceEvent::StopWatching);
        assert!(
            matches!(steps[0], Step::StopStream(Role::Watch)),
            "{steps:?}"
        );
        assert_eq!(stream_op(&steps[1])["op"], 19);

        // Focusing a camera while watching ends the watch first.
        m.handle(VoiceEvent::WatchStream(42));
        m.handle(stream_create(key, 100));
        m.handle(stream_server(key, Some("s.discord.media")));
        let steps = m.handle(VoiceEvent::FocusCamera(Some(7)));
        assert!(
            matches!(steps[0], Step::StopStream(Role::Watch)),
            "{steps:?}"
        );
        assert_eq!(stream_op(&steps[1])["op"], 19);
        assert!(
            matches!(steps[2], Step::Video(v) if v.focus == Some(7)),
            "{steps:?}"
        );
        // And watching drops the camera focus: one decoder at a time.
        let steps = m.handle(VoiceEvent::WatchStream(42));
        assert!(
            matches!(steps[0], Step::Video(v) if v.focus.is_none()),
            "{steps:?}"
        );
        assert_eq!(stream_op(&steps[1])["op"], 20);
        // The streamer stops: the UI hears about it.
        let steps = m.handle(VoiceEvent::StreamDelete(key));
        assert!(
            steps
                .iter()
                .any(|s| matches!(s, Step::Emit(UiUpdate::StreamEnded { user: 42 }))),
            "{steps:?}"
        );
    }

    /// Our screen: op 18, then the Own session; stopping sends op 19 and
    /// leaving the call ends the stream without one.
    #[test]
    fn own_go_live_creates_and_deletes() {
        let mut m = joined();
        let key = StreamKey::Guild {
            guild_id: GUILD,
            channel_id: CHANNEL,
            user_id: ME,
        };
        let steps = m.handle(VoiceEvent::Share {
            target: ShareTarget::Screen,
            on: true,
            channel: None,
        });
        let op = stream_op(&steps[0]);
        assert_eq!(op["op"], 18);
        assert_eq!(op["d"]["guild_id"], GUILD.to_string());
        m.handle(stream_create(key, 200));
        let steps = m.handle(stream_server(key, Some("s.discord.media")));
        let [Step::StartStream(Role::Own, start)] = &steps[..] else {
            panic!("{steps:?}");
        };
        assert_eq!(
            start.kind,
            Kind::Stream {
                server_id: 200,
                watch: None
            }
        );

        // The helper stopped by itself: op 19 and the button goes off.
        let steps = m.on_stream_end(Role::Own, End::Closed);
        assert_eq!(stream_op(&steps[0])["op"], 19);
        assert!(matches!(
            steps[1],
            Step::Emit(UiUpdate::Sharing {
                target: ShareTarget::Screen,
                on: false
            })
        ));

        m.handle(VoiceEvent::Share {
            target: ShareTarget::Screen,
            on: true,
            channel: None,
        });
        m.handle(stream_create(key, 200));
        m.handle(stream_server(key, Some("s.discord.media")));
        let steps = m.handle(VoiceEvent::Leave);
        assert!(
            steps
                .iter()
                .any(|s| matches!(s, Step::StopStream(Role::Own)))
        );
        assert!(
            !steps.iter().any(|s| matches!(s, Step::StreamOp(_))),
            "{steps:?}"
        );
    }

    /// The camera wish always reaches the session, so a failed start can
    /// be retried with the same value.
    #[test]
    fn camera_wish_is_always_sent() {
        let mut m = joined();
        for _ in 0..2 {
            let steps = m.handle(VoiceEvent::Share {
                target: ShareTarget::Camera,
                on: true,
                channel: None,
            });
            assert!(matches!(steps[0], Step::Video(v) if v.camera), "{steps:?}");
        }
        let steps = m.handle(VoiceEvent::Leave);
        assert!(steps.iter().any(|s| matches!(
            s,
            Step::Emit(UiUpdate::Sharing {
                target: ShareTarget::Camera,
                on: false
            })
        )));
    }

    /// Our camera reaches op 4 as `self_video`, rate-limited like mute.
    #[test]
    fn camera_is_announced_in_op4() {
        let mut m = joined();
        let t0 = Instant::now();
        let camera = |m: &mut Manager, on, at| {
            m.handle_at(
                VoiceEvent::Share {
                    target: ShareTarget::Camera,
                    on,
                    channel: None,
                },
                at,
            )
        };
        let steps = camera(&mut m, true, t0);
        let op = op4(&steps[1]);
        assert_eq!(op["d"]["self_video"], true);
        assert_eq!(op["d"]["channel_id"], CHANNEL.to_string());
        // Off 100 ms later: after the interval, with the last state.
        let steps = camera(&mut m, false, t0 + Duration::from_millis(100));
        assert!(matches!(steps[1], Step::FlagsLater(_)), "{steps:?}");
        let steps = m.on_flags_due(t0 + Duration::from_millis(500));
        assert_eq!(op4(&steps[0])["d"]["self_video"], false);
        // The same wish again (a retry) sends no op 4.
        let steps = camera(&mut m, false, t0 + Duration::from_secs(2));
        assert_eq!(steps.len(), 1, "{steps:?}");
        // Mute keeps announcing the camera as it is.
        camera(&mut m, true, t0 + Duration::from_secs(3));
        let steps = m.handle_at(VoiceEvent::Mute(true), t0 + Duration::from_secs(4));
        assert_eq!(op4(&steps[1])["d"]["self_video"], true);
    }

    /// Discord never answers op 18: after SIGNAL_TIMEOUT the button works
    /// again (op 19, Sharing off and a message) and a new click retries.
    #[test]
    fn own_go_live_times_out_without_answer() {
        let mut m = joined();
        let t0 = Instant::now();
        let share = |m: &mut Manager, at| {
            m.handle_at(
                VoiceEvent::Share {
                    target: ShareTarget::Screen,
                    on: true,
                    channel: None,
                },
                at,
            )
        };
        let steps = share(&mut m, t0);
        assert_eq!(stream_op(&steps[0])["op"], 18);
        assert_eq!(stream_op(&steps[1])["op"], 22);
        assert!(matches!(steps[2], Step::StreamTimer(SIGNAL_TIMEOUT)));
        // Too early: nothing happens, the timer is armed again.
        let steps = m.on_stream_timer(t0 + Duration::from_secs(5));
        assert!(matches!(steps[..], [Step::StreamTimer(_)]), "{steps:?}");
        let steps = m.on_stream_timer(t0 + SIGNAL_TIMEOUT);
        assert_eq!(stream_op(&steps[0])["op"], 19);
        assert!(matches!(
            steps[1],
            Step::Emit(UiUpdate::Sharing {
                target: ShareTarget::Screen,
                on: false
            })
        ));
        assert!(matches!(steps[2], Step::Emit(UiUpdate::Error(_))));
        assert_eq!(steps.len(), 3, "{steps:?}");
        let steps = share(&mut m, t0 + Duration::from_secs(11));
        assert_eq!(stream_op(&steps[0])["op"], 18);
    }

    /// The watched stream's session drops: retry with backoff (no op 19),
    /// and give up only when the call's one budget is spent (I7).
    #[test]
    fn watch_reconnects_after_network_drop() {
        let mut m = joined();
        let key = StreamKey::Guild {
            guild_id: GUILD,
            channel_id: CHANNEL,
            user_id: 42,
        };
        let t0 = Instant::now();
        m.handle_at(VoiceEvent::WatchStream(42), t0);
        m.handle(stream_create(key, 100));
        let steps = m.handle(stream_server(key, Some("s.discord.media")));
        assert!(matches!(steps[..], [Step::StartStream(Role::Watch, _)]));
        // The answer arrived: the op 20 deadline no longer applies.
        assert!(m.on_stream_timer(t0 + SIGNAL_TIMEOUT).is_empty());

        let mut at = t0;
        for attempt in 1..=BUDGET {
            let steps = m.on_stream_end_at(Role::Watch, End::Reconnect { counted: false }, at);
            assert!(
                matches!(steps[..], [Step::StreamTimer(_)]),
                "{attempt}: {steps:?}"
            );
            let next = m.watching.as_ref().unwrap().retry_at.unwrap();
            assert!(next > at, "{attempt}");
            at = next;
            let steps = m.on_stream_timer(at);
            assert!(
                matches!(steps[..], [Step::StartStream(Role::Watch, _)]),
                "{attempt}: {steps:?}"
            );
        }
        let steps = m.on_stream_end_at(Role::Watch, End::Reconnect { counted: false }, at);
        assert_eq!(stream_op(&steps[0])["op"], 19);
        assert!(matches!(
            steps[1],
            Step::Emit(UiUpdate::StreamEnded { user: 42 })
        ));
    }

    /// E07: a stream server update during the backoff waits for the
    /// retry time instead of reconnecting at once.
    #[test]
    fn stream_server_update_respects_retry_at() {
        let mut m = joined();
        let key = m.stream_key(42).unwrap();
        let t0 = Instant::now();
        m.handle_at(VoiceEvent::WatchStream(42), t0);
        m.handle(stream_create(key, 100));
        m.handle(stream_server(key, Some("s.discord.media")));
        m.on_stream_end_at(Role::Watch, End::Reconnect { counted: false }, t0);
        let at = m.watching.as_ref().unwrap().retry_at.unwrap();
        let steps = m.handle(stream_server(key, Some("t.discord.media")));
        assert!(
            !steps.iter().any(|s| matches!(s, Step::StartStream(..))),
            "{steps:?}"
        );
        let steps = m.on_stream_timer(at);
        assert!(
            steps
                .iter()
                .any(|s| matches!(s, Step::StartStream(Role::Watch, _))),
            "{steps:?}"
        );
    }

    /// E03 (review): a Go Live starts only if its key still names our
    /// channel; a stale one is dropped and deleted instead.
    #[test]
    fn stream_start_revalidates_key() {
        let mut m = joined();
        let key = m.stream_key(42).unwrap();
        m.handle(VoiceEvent::WatchStream(42));
        m.handle(stream_create(key, 100));
        // The channel changed under the slot without the move path.
        m.target = Some(Target {
            guild: Some(GUILD),
            channel: CHANNEL + 9,
        });
        let steps = m.handle(stream_server(key, Some("s.discord.media")));
        assert!(
            !steps.iter().any(|s| matches!(s, Step::StartStream(..))),
            "{steps:?}"
        );
        assert!(m.watching.is_none());
        assert!(
            steps
                .iter()
                .filter(|s| matches!(s, Step::StreamOp(_)))
                .any(|s| stream_op(s)["op"] == 19),
            "{steps:?}"
        );
    }

    /// E07: one reconnect budget per call. The voice session after a
    /// drop and the Go Live sessions of the call share it; a new join
    /// starts a new one.
    #[test]
    fn one_retry_budget_per_call() {
        let budget = |steps: &[Step]| {
            steps
                .iter()
                .find_map(|s| match s {
                    Step::Start(start) | Step::StartStream(_, start) => Some(start.retries.clone()),
                    _ => None,
                })
                .expect("no start")
        };
        let mut m = ready();
        m.handle(VoiceEvent::Join {
            guild: Some(GUILD),
            channel: CHANNEL,
        });
        state(&mut m, Some(CHANNEL));
        let first = budget(&server(&mut m, Some("x.discord.media")));
        assert!(first.schedule_reconnect(Instant::now()).is_some());
        // The watched Go Live shares it.
        let key = m.stream_key(42).unwrap();
        m.handle(VoiceEvent::WatchStream(42));
        m.handle(stream_create(key, 100));
        let stream = budget(&m.handle(stream_server(key, Some("s.discord.media"))));
        assert!(stream.retry_at().is_some());
        // A reconnect of the voice session too.
        m.on_session_end(End::Reconnect { counted: false });
        m.on_retry();
        state(&mut m, Some(CHANNEL));
        let again = budget(&server(&mut m, Some("x.discord.media")));
        assert!(again.retry_at().is_some());
        // A new join: a fresh budget.
        m.handle(VoiceEvent::Leave);
        m.handle(VoiceEvent::Join {
            guild: Some(GUILD),
            channel: CHANNEL,
        });
        state(&mut m, Some(CHANNEL));
        let fresh = budget(&server(&mut m, Some("x.discord.media")));
        assert!(fresh.retry_at().is_none());
    }
}
