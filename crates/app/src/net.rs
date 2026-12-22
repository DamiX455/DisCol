//! Network thread: drives the gateway session, applies dispatches to the
//! shared `Store` and runs the UI's REST commands.
//!
//! One OS thread with a tokio `current_thread` runtime. The gateway and the
//! command loop run concurrently inside one task (`select!`), so a slow REST
//! call never delays heartbeats. Commands are handled one at a time, which
//! serializes requests per route as the rate limiter expects. Uploads run
//! in their own loop beside it (one at a time), with the same client and
//! rate limiter, so a slow upload never holds back the other commands.
//!
//! Session borrows the token. Authorization is constructed directly as a
//! sensitive HTTP header. Never log headers, payloads or credentials.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use compact_str::CompactString;
use dl_core::gateway::protocol::{self, GatewayEvent};
use dl_core::gateway::session::{Action, FatalReason, Session};
use dl_core::gateway::zlib::ZlibStream;
use dl_core::model::Settings;
use dl_core::notify_rules::{NotifyContext, should_notify};
use dl_core::ratelimit::{RateHeaders, RateLimiter};
use dl_core::rest::{self, Method, Request, RestError, UploadError};
use dl_core::store::{self, Change, OpenResult, Store};
use dl_core::text;
use futures_util::{SinkExt, StreamExt};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde::Deserialize;
use serde_json::value::RawValue;
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, WebSocketConfig};
use tokio_tungstenite::tungstenite::{Bytes, Message as WsMessage};
use zeroize::Zeroizing;

use crate::bridge::{UiCommand, UiUpdate};
use crate::images;
use crate::token::{self, Token};
use crate::voice::{self, VoiceEvent};

// Crear y gestionar servidores (`UiCommand::Server`).
#[path = "net_admin.rs"]
mod admin;
#[path = "net_servers.rs"]
mod servers;
// Hilos, foros, búsqueda y salto a un mensaje.
#[path = "net_threads.rs"]
mod threads;
// Mensajes de voz, GIF, stickers y soundboard (`UiCommand::Media`).
#[path = "net_media.rs"]
mod media;
pub use media::{MediaOp, MediaReply};
// Archivos que no caben dentro del mensaje.
#[path = "net_upload.rs"]
mod upload;
pub use upload::cancel as cancel_upload;
// Moderación y editor de roles (`UiCommand::Roles`).
#[path = "net_roles.rs"]
mod roles;
// Amigos, grupos de MD y bandeja (`UiCommand::Social`).
#[path = "net_social.rs"]
mod social;

/// Query appended to the gateway and resume URLs.
pub const GATEWAY_QUERY: &str = "/?v=9&encoding=json&compress=zlib-stream";
/// 2015-01-01T00:00:00Z in Unix milliseconds.
const DISCORD_EPOCH_MS: u64 = 1_420_070_400_000;
/// Longest notification body, in characters.
const NOTIFY_CHARS: usize = 120;
/// Longest balloon title: `szInfoTitle` holds 64 UTF-16 units with the NUL.
const TITLE_CHARS: usize = 63;

pub struct NetConfig {
    /// Full URL including [`GATEWAY_QUERY`].
    pub gateway_url: String,
    /// REST base without trailing slash (`rest::BASE` in production).
    pub api_base: String,
    /// `false` in tests so they never touch the real credential store.
    pub delete_token_on_logout: bool,
    /// Save the token in the credential store after the first good READY
    /// (never before Discord accepted it). `false` in tests.
    pub save_token_on_ready: bool,
    /// Only the mock app: fetch allow-listed CDN images from this local
    /// `http://` base. `None` against Discord.
    pub cdn_base: Option<String>,
    /// Before connecting, present as Discord web in the default browser
    /// with the web's current build number (`webid`). `false` in tests.
    pub web_identity: bool,
}

impl NetConfig {
    pub fn discord() -> Self {
        NetConfig {
            gateway_url: format!("wss://gateway.discord.gg{GATEWAY_QUERY}"),
            api_base: rest::BASE.to_owned(),
            delete_token_on_logout: true,
            save_token_on_ready: true,
            cdn_base: None,
            web_identity: true,
        }
    }
}

/// What the stop signal asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    Run,
    Shutdown,
    Logout,
}

/// Out-of-band stop signal: works even when the command queue is full or a
/// REST call is in flight. Cheap to clone.
#[derive(Clone)]
pub struct StopHandle(Arc<watch::Sender<Stop>>, Arc<Urgent>);

/// The one ordered channel for the wished voice state (E02, M1, final
/// review C1). Every voice command of the UI goes here, never through the
/// command queue, so none can overtake another: hanging up, muting or
/// stopping a share arrives in order even when that queue is full.
#[derive(Default)]
struct Urgent {
    wishes: Mutex<Wishes>,
    wake: tokio::sync::Notify,
}

/// Pending wishes, oldest first. `seq` grows with every wish; a join or
/// a leave opens a new call `generation`, and the wishes of an older call
/// about shares or the view are dropped then (they were for that call).
#[derive(Default)]
struct Wishes {
    list: Vec<Wish>,
    seq: u64,
    generation: u64,
    /// The last `seq` handed to the voice loop: never one older (C1).
    delivered: u64,
    /// The network thread ended (N7).
    closed: bool,
}

struct Wish {
    seq: u64,
    generation: u64,
    cmd: UiCommand,
}

/// Where a UI command went.
#[derive(Debug, PartialEq, Eq)]
pub enum Routed {
    Sent,
    /// The command queue is full; the command was not sent.
    Full,
    /// The network thread is gone.
    Closed,
}

/// The UI's only way to send a command: voice ones to the ordered wish
/// channel, the rest to the command queue (C1).
pub fn route(stop: &StopHandle, commands: &mpsc::Sender<UiCommand>, cmd: UiCommand) -> Routed {
    let mut cmd = match stop.voice(cmd) {
        Ok(routed) => return routed,
        Err(cmd) => cmd,
    };
    // I13: the ring belongs to the call it was asked in.
    if let UiCommand::RingCall { generation, .. } = &mut cmd {
        *generation = stop.generation();
    }
    match commands.try_send(cmd) {
        Ok(()) => Routed::Sent,
        Err(mpsc::error::TrySendError::Full(_)) => Routed::Full,
        Err(mpsc::error::TrySendError::Closed(_)) => Routed::Closed,
    }
}

/// Wishes kept at most while the network thread is busy. Past it only
/// stops go in (see [`is_stop`]): they must always arrive.
const MAX_WISHES: usize = 64;

/// A1 review: a stop (hang up, mute, a share or a view off) is a barrier.
/// It is never dropped or merged, and later wishes never overtake it.
fn is_stop(cmd: &UiCommand) -> bool {
    matches!(
        cmd,
        UiCommand::LeaveVoice
            | UiCommand::SetMute(true)
            | UiCommand::SetDeaf(true)
            | UiCommand::Share { on: false, .. }
            | UiCommand::StopWatching
            | UiCommand::FocusCamera(None)
    )
}

/// Voice commands that are about the call itself: kept across a join or
/// a leave. Shares and views belong to one call.
fn is_global(cmd: &UiCommand) -> bool {
    matches!(
        cmd,
        UiCommand::JoinVoice { .. }
            | UiCommand::LeaveVoice
            | UiCommand::SetMute(_)
            | UiCommand::SetDeaf(_)
            | UiCommand::VideoPanel { .. }
    )
}

/// What a voice wish is about (A2-08): later wishes for the same
/// resource make earlier ones moot.
#[derive(PartialEq, Eq)]
enum Resource {
    Call,
    Mute,
    Deaf,
    Share(crate::bridge::ShareTarget),
    Watch,
    Focus,
    Panel,
    Other,
}

fn resource(cmd: &UiCommand) -> Resource {
    match cmd {
        UiCommand::JoinVoice { .. } | UiCommand::LeaveVoice => Resource::Call,
        UiCommand::SetMute(_) => Resource::Mute,
        UiCommand::SetDeaf(_) => Resource::Deaf,
        UiCommand::Share { target, .. } => Resource::Share(*target),
        UiCommand::WatchStream(_) | UiCommand::StopWatching => Resource::Watch,
        UiCommand::FocusCamera(_) => Resource::Focus,
        UiCommand::VideoPanel { .. } => Resource::Panel,
        _ => Resource::Other,
    }
}

fn is_voice(cmd: &UiCommand) -> bool {
    is_global(cmd)
        || matches!(
            cmd,
            UiCommand::Share { .. }
                | UiCommand::StopWatching
                | UiCommand::FocusCamera(_)
                | UiCommand::WatchStream(_)
        )
}

impl StopHandle {
    fn new() -> Self {
        StopHandle(
            Arc::new(watch::Sender::new(Stop::Run)),
            Arc::new(Urgent::default()),
        )
    }

    /// I13: the call generation (a join or leave starts a new one).
    fn generation(&self) -> u64 {
        let wishes = self.1.wishes.lock().unwrap_or_else(|p| p.into_inner());
        wishes.generation
    }

    /// I13: whether `generation` is still the current call.
    fn current(&self, generation: u64) -> bool {
        self.generation() == generation
    }

    /// Delivers a voice command beside the command queue. The UI sends
    /// every voice command this way, so none waits behind an older one in
    /// the queue (M1, C1). Every wish is kept, in order (A1 review N1, N2,
    /// N5): only a panel size right after another one, or the same wish
    /// twice in a row, is merged. Other commands are handed back.
    pub fn voice(&self, cmd: UiCommand) -> Result<Routed, UiCommand> {
        if !is_voice(&cmd) {
            return Err(cmd);
        }
        let mut wishes = self.1.wishes.lock().unwrap_or_else(|p| p.into_inner());
        // N7: nobody reads them any more.
        if wishes.closed {
            return Ok(Routed::Closed);
        }
        if let Some(last) = wishes.list.last_mut()
            && (last.cmd == cmd
                || matches!(
                    (&last.cmd, &cmd),
                    (UiCommand::VideoPanel { .. }, UiCommand::VideoPanel { .. })
                ))
        {
            last.cmd = cmd;
            return Ok(Routed::Sent);
        }
        if wishes.list.len() >= MAX_WISHES {
            if !is_stop(&cmd) {
                return Ok(Routed::Full);
            }
            // A2-08: on a full list a stop replaces every earlier wish for
            // its resource: only the last desired state is kept, so a
            // burst of stops stays bounded (one per resource).
            let kind = resource(&cmd);
            wishes.list.retain(|w| resource(&w.cmd) != kind);
        }
        if matches!(cmd, UiCommand::JoinVoice { .. } | UiCommand::LeaveVoice) {
            wishes.generation += 1;
        }
        wishes.seq += 1;
        let (seq, generation) = (wishes.seq, wishes.generation);
        wishes.list.push(Wish {
            seq,
            generation,
            cmd,
        });
        drop(wishes);
        self.1.wake.notify_one();
        Ok(Routed::Sent)
    }

    /// N7: the network thread ended; later voice wishes are refused.
    fn close(&self) {
        let mut wishes = self.1.wishes.lock().unwrap_or_else(|p| p.into_inner());
        wishes.closed = true;
        wishes.list.clear();
    }

    fn request(&self, stop: Stop) {
        // The first request wins.
        self.0.send_if_modified(|s| {
            if *s == Stop::Run {
                *s = stop;
                true
            } else {
                false
            }
        });
    }

    /// Stops the network thread, keeping the token.
    pub fn shutdown(&self) {
        self.request(Stop::Shutdown);
    }

    /// Deletes the saved token, emits `LoggedOut` and stops the thread.
    pub fn logout(&self) {
        self.request(Stop::Logout);
    }
}

/// Everything the UI keeps from the network thread.
pub struct NetHandle {
    pub join: JoinHandle<()>,
    /// Read it after each `UiUpdate`; never hold the lock for long.
    pub store: Arc<Mutex<Store>>,
    pub stop: StopHandle,
}

/// Starts the network thread against Discord.
pub fn spawn(
    token: Token,
    on_update: impl Fn(UiUpdate) + Send + 'static,
    commands: mpsc::Receiver<UiCommand>,
) -> NetHandle {
    spawn_with(NetConfig::discord(), token, on_update, commands)
}

/// Same as [`spawn`] with explicit endpoints (used by tests).
pub fn spawn_with(
    config: NetConfig,
    token: Token,
    on_update: impl Fn(UiUpdate) + Send + 'static,
    commands: mpsc::Receiver<UiCommand>,
) -> NetHandle {
    let store = Arc::new(Mutex::new(Store::new()));
    let stop = StopHandle::new();
    let (thread_store, thread_stop) = (Arc::clone(&store), stop.clone());
    let join = std::thread::Builder::new()
        .name("net".into())
        .spawn(move || {
            // Both reqwest and tungstenite use the process-wide provider.
            // ring: small and builds without cmake/nasm; rustls 0.23.48+
            // deprecates it only for lacking post-quantum key exchange.
            #[allow(deprecated)]
            let _ = rustls::crypto::ring::default_provider().install_default();
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                // One socket and a few REST calls: 2 KB instead of 24.
                .max_io_events_per_tick(64)
                .build();
            match rt {
                Ok(rt) => {
                    rt.block_on(run(
                        config,
                        token,
                        thread_store,
                        thread_stop,
                        &on_update,
                        commands,
                    ));
                    // Async tasks are dropped at once; the one-second grace
                    // only applies to `spawn_blocking` work (reqwest's DNS
                    // lookups), so the thread never hangs on a slow resolver.
                    rt.shutdown_timeout(Duration::from_secs(1));
                }
                Err(_) => on_update(UiUpdate::Error(
                    t!("No se pudo iniciar la conexión de red.").into(),
                )),
            }
            // Final review I3: the UI always learns that the worker ended,
            // so nothing waits on it (logout included).
            on_update(UiUpdate::NetStopped);
        })
        .expect("no se pudo crear el hilo de red");
    NetHandle { join, store, stop }
}

enum Exit {
    /// `requested`: the user asked; otherwise Discord rejected the token.
    LoggedOut {
        requested: bool,
    },
    Shutdown,
}

type Emit<'a> = &'a dyn Fn(UiUpdate);

fn lock(store: &Mutex<Store>) -> MutexGuard<'_, Store> {
    store.lock().unwrap_or_else(|p| p.into_inner())
}

/// Gateway handshake as the browser sends it: its User-Agent and the
/// discord.com origin. A URL that does not parse goes through unchanged and
/// fails in the connect.
fn gateway_request(url: &str) -> tokio_tungstenite::tungstenite::handshake::client::Request {
    browser_request(url).unwrap_or_default()
}

/// WebSocket request with the browser's User-Agent and the discord.com
/// origin (`wss://` only). `None` if the URL does not parse.
pub fn browser_request(
    url: &str,
) -> Option<tokio_tungstenite::tungstenite::handshake::client::Request> {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::http::HeaderValue as WsValue;
    let mut req = url.into_client_request().ok()?;
    if url.starts_with("wss://") {
        let id = dl_core::identity::current();
        if let Ok(v) = WsValue::from_str(id.user_agent) {
            req.headers_mut().insert("User-Agent", v);
        }
        req.headers_mut()
            .insert("Origin", WsValue::from_static("https://discord.com"));
    }
    Some(req)
}

async fn run(
    config: NetConfig,
    token: Token,
    store: Arc<Mutex<Store>>,
    stop: StopHandle,
    emit: Emit<'_>,
    mut commands: mpsc::Receiver<UiCommand>,
) {
    if config.web_identity {
        crate::webid::init().await;
    }
    let Some(mut rest) = Rest::new(&config.api_base, &token) else {
        emit(UiUpdate::Error(
            t!("No se pudo preparar el cliente HTTP.").into(),
        ));
        return;
    };
    let mut session = Session::borrowed(token.expose());
    let save = config.save_token_on_ready.then_some(&token);
    // Without a CDN client, image requests are dropped.
    let loader = images::Loader::new(config.cdn_base.clone());
    if loader.is_none() {
        eprintln!("net: no se pudo preparar el cliente de imágenes");
    }
    let (image_tx, mut image_rx) = mpsc::channel(images::JOB_CAPACITY);
    let (open_tx, open_rx) = watch::channel(None);
    let shared = voice::Shared::default();
    let (media_tx, media_rx) = media::channel();
    let media_loop = media::run(
        rest.sibling(),
        loader.clone(),
        media_rx,
        &store,
        &shared,
        emit,
    );
    let image_loop = async {
        match loader {
            Some(loader) => images::run(loader, &mut image_rx, open_rx, emit).await,
            None => std::future::pending().await,
        }
    };
    let mut images = Images {
        jobs: image_tx,
        open: open_tx,
        media: media_tx.clone(),
    };
    // Voice: UI commands and our voice dispatches in, op 4 payloads out.
    let (voice_tx, mut voice_rx) = mpsc::unbounded_channel();
    // At most one pending op 4, the last one: it carries the whole state.
    let (gw_tx, mut gw_rx) = watch::channel(None);
    // Go Live ops (18–20) go out in order.
    let (stream_tx, mut stream_rx) = mpsc::channel(voice::STREAM_OPS);
    let search_tx = SearchTx::default();
    let link = Link {
        search: Searching {
            tx: search_tx.clone(),
            ..Searching::default()
        },
        voice: voice_tx,
        media: media_tx,
        shared: &shared,
        outgoing: &mut gw_rx,
        stream_ops: &mut stream_rx,
        ready: false,
        readies: 0,
        guilds: Vec::new(),
    };
    let voice_events = link.voice.clone();
    // Uploads run beside the command loop: a slow one never holds back
    // texts, channel opening or read marks.
    let mut upload_rest = rest.sibling();
    let (uploads, mut upload_jobs) = mpsc::channel(UPLOAD_QUEUE);
    let activity = activity_loop(rest.sibling(), &store, &search_tx.presence);
    let exit = tokio::select! {
        e = gateway(&config, &mut session, &store, emit, save, link) => e,
        e = command_loop(&mut rest, &store, emit, &mut commands, &mut images, &voice_events, &uploads, &stop, &search_tx) => e,
        e = upload_loop(&mut upload_rest, emit, &mut upload_jobs) => e,
        e = media_loop => e,
        e = stopped(&stop) => e,
        () = urgent_voice(&stop, &voice_events) => Exit::Shutdown,
        () = image_loop => Exit::Shutdown,
        () = activity => Exit::Shutdown,
        () = voice::run(&mut voice_rx, &gw_tx, &stream_tx, &shared, &store, emit) => Exit::Shutdown,
    };
    // N7: from now on a voice wish has nobody to reach.
    stop.close();
    if let Exit::LoggedOut { requested } = exit {
        // While not deleted, the next start never signs in by itself.
        let token_deleted = !config.delete_token_on_logout || token::forget();
        if !token_deleted {
            eprintln!("net: no se pudo borrar el token del llavero");
        }
        eprintln!("net: sesión cerrada");
        emit(UiUpdate::LoggedOut {
            requested,
            token_deleted,
        });
    }
}

/// Resolves when the UI raises the stop signal. Wins the top-level
/// `select!`, so in-flight REST calls and queued commands are dropped.
/// Forwards the urgent voice commands; never ends.
async fn urgent_voice(stop: &StopHandle, voice: &mpsc::UnboundedSender<VoiceEvent>) {
    loop {
        stop.1.wake.notified().await;
        let mut wishes = stop.1.wishes.lock().unwrap_or_else(|p| p.into_inner());
        let list = std::mem::take(&mut wishes.list);
        for wish in list {
            // In order, each once (C1). The unbounded voice channel keeps
            // that order up to the voice loop.
            if wish.seq <= wishes.delivered {
                continue;
            }
            wishes.delivered = wish.seq;
            // A share or view wish of an earlier call is stale.
            if !is_global(&wish.cmd) && wish.generation < wishes.generation {
                continue;
            }
            if let Ok(event) = as_voice(wish.cmd) {
                let _ = voice.send(event);
            }
        }
    }
}

async fn stopped(stop: &StopHandle) -> Exit {
    let mut rx = stop.0.subscribe();
    // The thread keeps a sender alive, so this only ends on a request.
    match rx.wait_for(|s| *s != Stop::Run).await.map(|s| *s) {
        Ok(Stop::Logout) => Exit::LoggedOut { requested: true },
        _ => Exit::Shutdown,
    }
}

// ---------------------------------------------------------------- gateway

/// Longest wait for the TCP/TLS/WebSocket handshake.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Longest wait for one outgoing frame.
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
/// Upper bound for a server-provided heartbeat interval.
const MAX_HEARTBEAT: Duration = Duration::from_secs(600);
/// Largest decompressed gateway message accepted. `ZlibStream` already
/// stops inflating past 16 MiB (and caps its compressed input at 8 MiB, as
/// `ws_config` does), so this check is only a second guard.
const MAX_GATEWAY_MESSAGE: usize = 16 * 1024 * 1024;
/// Largest REST response body accepted.
const MAX_REST_BODY: usize = 4 * 1024 * 1024;

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// tungstenite reads every frame into one buffer that only grows: after a
/// large READY it would keep 250 KB or more for the whole session. While a
/// frame of it is alive it cannot be reused, so the next read that does not
/// fit takes a new, small one, and letting the frame go frees the old one.
#[derive(Default)]
struct OldBuffer(Option<Bytes>);

impl OldBuffer {
    const LARGE: usize = 64 * 1024;

    /// `frame` was read and is no longer needed.
    fn after(&mut self, frame: Bytes) {
        let same = |old: &Bytes| {
            // The frames that followed the large one in the same buffer.
            let start = old.as_ptr() as usize;
            let end = start + old.len() + 2 * READ_BUFFER;
            (start..end).contains(&(frame.as_ptr() as usize))
        };
        if frame.len() >= Self::LARGE {
            self.0 = Some(frame);
        } else if !self.0.as_ref().is_some_and(same) {
            self.0 = None;
        }
    }
}

const READ_BUFFER: usize = 16 * 1024;

fn ws_config() -> WebSocketConfig {
    // Small socket buffers: frames are zlib-compressed and mostly tiny.
    WebSocketConfig::default()
        .read_buffer_size(READ_BUFFER)
        .write_buffer_size(0)
        // E06: a server that stops reading cannot grow our output past this.
        .max_write_buffer_size(1024 * 1024)
        .max_message_size(Some(8 * 1024 * 1024))
        .max_frame_size(Some(4 * 1024 * 1024))
}

fn resume_target(resume_url: &str) -> String {
    format!("{}{GATEWAY_QUERY}", resume_url.trim_end_matches('/'))
}

/// A member search the UI asked for (op 8 with `query`), latest wins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchReq {
    pub seq: u64,
    pub query: String,
    pub guilds: Vec<u64>,
}

/// Guilds searched at most per query (each one is an op 8).
pub const MAX_SEARCH_GUILDS: usize = 5;

/// The member search between the command loop and the gateway. Also
/// carries our presence (op 3), the other UI-made gateway payload.
#[derive(Default, Clone)]
struct SearchTx {
    wanted: Arc<Mutex<Option<SearchReq>>>,
    wake: Arc<tokio::sync::Notify>,
    presence: PresenceTx,
    /// The member list subscription (op 37 with channels): only the
    /// newest matters, and it is sent again after every READY.
    members: PresenceTx,
}

/// Our latest PRESENCE_UPDATE (op 3): only the newest matters. Sent once
/// the gateway is ready, and again after every READY (a new session
/// starts with the status Discord saved).
#[derive(Default, Clone)]
struct PresenceTx {
    /// (payload, still to send).
    latest: Arc<Mutex<(Option<String>, bool)>>,
    wake: Arc<tokio::sync::Notify>,
}

impl PresenceTx {
    fn set(&self, op: String) {
        *self.latest.lock().unwrap_or_else(|p| p.into_inner()) = (Some(op), true);
        self.wake.notify_one();
    }

    /// Like `set`, but only when the payload differs from the last one.
    fn set_if_new(&self, op: String) {
        let mut l = self.latest.lock().unwrap_or_else(|p| p.into_inner());
        if l.0.as_deref() != Some(op.as_str()) {
            *l = (Some(op), true);
            drop(l);
            self.wake.notify_one();
        }
    }

    /// The payload to send now, if any.
    fn take_due(&self) -> Option<String> {
        let mut l = self.latest.lock().unwrap_or_else(|p| p.into_inner());
        std::mem::take(&mut l.1).then(|| l.0.clone()).flatten()
    }

    /// A new session: send the last presence again.
    fn again(&self) {
        let mut l = self.latest.lock().unwrap_or_else(|p| p.into_inner());
        if l.0.is_some() {
            l.1 = true;
            self.wake.notify_one();
        }
    }
}

impl SearchTx {
    fn ask(&self, req: SearchReq) {
        *self.wanted.lock().unwrap_or_else(|p| p.into_inner()) = Some(req);
        self.wake.notify_one();
    }

    fn take(&self) -> Option<SearchReq> {
        self.wanted.lock().unwrap_or_else(|p| p.into_inner()).take()
    }
}

/// The gateway's open searches: (guild, nonce) of the latest query.
#[derive(Default)]
struct Searching {
    tx: SearchTx,
    seq: u64,
    active: Vec<(u64, u64)>,
    nonce: u64,
}

impl Searching {
    /// op 8 payloads for the latest request, replacing the open ones.
    fn start(&mut self, req: SearchReq) -> Vec<Action> {
        self.seq = req.seq;
        self.active.clear();
        req.guilds
            .iter()
            .take(MAX_SEARCH_GUILDS)
            .filter_map(|&g| {
                self.nonce = self.nonce.wrapping_add(1);
                let op = protocol::search_guild_members(g, &req.query, self.nonce)?;
                self.active.push((g, self.nonce));
                Some(Action::Send(op))
            })
            .collect()
    }

    /// Members of a GUILD_MEMBERS_CHUNK that answer the open search.
    fn answer(&self, data: &RawValue) -> Option<UiUpdate> {
        let found: Vec<(u64, CompactString, Option<CompactString>)> = self
            .active
            .iter()
            .flat_map(|&(g, n)| {
                let found = store::parse_member_search(data, g, n).unwrap_or_default();
                found.into_iter().map(move |m| (g, m))
            })
            .map(|(g, m)| {
                let name = m
                    .nick
                    .clone()
                    .filter(|n| dl_core::text::visible(n))
                    .unwrap_or_else(|| CompactString::from(m.user.display_name()));
                let avatar = match &m.avatar {
                    Some(hash) => Some(dl_core::cdn::member_image_ref(g, hash)),
                    None => m.user.avatar.clone(),
                };
                (m.user.id, name, avatar)
            })
            .collect();
        (!found.is_empty()).then_some(UiUpdate::Members {
            seq: self.seq,
            found,
        })
    }
}

/// The gateway's side of voice.
struct Link<'a> {
    /// Member searches (op 8 with a query) and their answers.
    search: Searching,
    /// Our VOICE_STATE_UPDATE / VOICE_SERVER_UPDATE and READY, to the voice loop.
    voice: mpsc::UnboundedSender<VoiceEvent>,
    /// Soundboard sounds someone plays in our call.
    media: media::Jobs,
    /// Payloads (op 4) to send on the gateway; kept while disconnected.
    outgoing: &'a mut watch::Receiver<Option<String>>,
    /// Go Live payloads (ops 18–20), in order; kept while disconnected.
    stream_ops: &'a mut mpsc::Receiver<voice::StreamOp>,
    shared: &'a voice::Shared,
    /// READY or RESUMED arrived on this connection: op 4 may be sent.
    ready: bool,
    /// READYs so far: a Go Live op made before the latest one is stale.
    readies: u32,
    /// The guilds of the READY being handled, already converted.
    guilds: dl_core::gateway::ready_split::ReadyGuilds,
}

async fn gateway(
    config: &NetConfig,
    session: &mut Session<&str>,
    store: &Mutex<Store>,
    emit: Emit<'_>,
    mut save: Option<&Token>,
    mut link: Link<'_>,
) -> Exit {
    let mut url = config.gateway_url.clone();
    loop {
        let connected = tokio::time::timeout(
            CONNECT_TIMEOUT,
            tokio_tungstenite::connect_async_tls_with_config(
                gateway_request(&url),
                Some(ws_config()),
                true,
                Some(crate::tls::connector()),
            ),
        )
        .await;
        let actions = match connected {
            Ok(Ok((ws, _))) => connection(ws, session, store, emit, &mut save, &mut link).await,
            Ok(Err(_)) | Err(_) => {
                eprintln!("net: no se pudo conectar al gateway");
                session.on_close(None)
            }
        };
        for action in actions {
            match action {
                Action::Fatal(FatalReason::BadToken) => {
                    return Exit::LoggedOut { requested: false };
                }
                Action::Fatal(FatalReason::Protocol(code)) => {
                    emit(UiUpdate::Error(tf!(
                        "Discord cerró la conexión de forma permanente (código {}). \
                         Reinicia la app.",
                        code
                    )));
                    return Exit::Shutdown;
                }
                Action::Reconnect { resume, after } => {
                    eprintln!("net: reconexión en {after:?} (resume: {resume})");
                    tokio::time::sleep(after).await;
                    url = match (resume, session.resume_url()) {
                        (true, Some(u)) => resume_target(u),
                        _ => config.gateway_url.clone(),
                    };
                }
                Action::Send(_) | Action::ScheduleHeartbeat(_) => {}
            }
        }
    }
}

/// The gateway's clock: tokio's, so a paused test clock drives the
/// session's and zlib's deadlines too.
fn clock() -> std::time::Instant {
    tokio::time::Instant::now().into_std()
}

/// Waits until `at`; forever with `None`.
async fn until(at: Option<std::time::Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(tokio::time::Instant::from_std(at)).await,
        None => std::future::pending().await,
    }
}

/// First heartbeat waits `interval * jitter`, jitter in [0, 1).
fn jitter(d: Duration) -> Duration {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |t| t.subsec_nanos());
    d.mul_f64(f64::from(nanos % 1000) / 1000.0)
}

/// Runs one WebSocket connection until it ends. Returns the terminal
/// actions (`Reconnect` or `Fatal`) to execute.
async fn connection(
    mut ws: Ws,
    session: &mut Session<&str>,
    store: &Mutex<Store>,
    emit: Emit<'_>,
    save: &mut Option<&Token>,
    link: &mut Link<'_>,
) -> Vec<Action> {
    let mut zlib = ZlibStream::new();
    let mut old_buffer = OldBuffer::default();
    link.ready = false;
    // HELLO within 15 s of opening; cleared once the session stops
    // expecting it.
    let mut hello_at = Some(session.on_connected(clock()));
    let heartbeat = tokio::time::sleep(Duration::from_secs(86_400));
    tokio::pin!(heartbeat);
    let mut armed = false;
    let mut first_beat = true;
    // Voice members without a profile: op 8 batches (the Store limits
    // them to one per guild every two seconds).
    let mut members = tokio::time::interval(MEMBER_REQUESTS_EVERY);
    let mut member_batches = MemberRequests::default();
    let mut budget = SendBudget::default();
    members.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        // The nearest of HELLO, READY/RESUMED and the compressed message
        // being assembled. Woken even if the socket goes silent.
        let deadline = [hello_at, session.auth_deadline(), zlib.frame_deadline()]
            .into_iter()
            .flatten()
            .min();
        let full = !budget.allows(clock(), VOICE_SENDS);
        let actions = tokio::select! {
            // E14: wake when the voice budget has room again.
            () = until(budget.next_free()), if full => continue,
            () = &mut heartbeat, if armed => {
                armed = false;
                session.on_heartbeat_due()
            }
            _ = members.tick(), if link.ready && budget.allows(clock(), MEMBER_SENDS) => {
                let sends = member_batches.tick(store, std::time::Instant::now());
                for _ in &sends {
                    budget.take(clock());
                }
                sends
            }
            () = link.search.tx.presence.wake.notified(), if link.ready && !full => {
                let Some(op) = link.search.tx.presence.take_due() else { continue };
                budget.take(clock());
                vec![Action::Send(op)]
            }
            () = link.search.tx.members.wake.notified(), if link.ready && budget.allows(clock(), MEMBER_SENDS) => {
                let Some(op) = link.search.tx.members.take_due() else { continue };
                budget.take(clock());
                vec![Action::Send(op)]
            }
            () = link.search.tx.wake.notified(), if link.ready && budget.allows(clock(), MEMBER_SENDS) => {
                let Some(req) = link.search.tx.take() else { continue };
                let sends = link.search.start(req);
                for _ in &sends {
                    budget.take(clock());
                }
                sends
            }
            () = until(deadline) => {
                let now = clock();
                if let Some(action) = session.check_hello_timeout(now) {
                    eprintln!("net: el gateway no envió HELLO, reconectando");
                    vec![action]
                } else if let Some(action) = session.check_auth_timeout(now) {
                    eprintln!("net: el gateway no confirmó la sesión, reconectando");
                    vec![action]
                } else if zlib.check_frame_timeout(now).is_err() {
                    eprintln!("net: mensaje comprimido incompleto, reconectando");
                    session.on_close(None)
                } else {
                    // HELLO arrived: its deadline no longer applies.
                    hello_at = hello_at.filter(|&at| now < at);
                    continue;
                }
            }
            msg = ws.next() => match msg {
                Some(Ok(WsMessage::Binary(frame))) => {
                    let message = zlib.push_at(&frame, clock());
                    old_buffer.after(frame);
                    match message {
                        Ok(Some(json)) if json.len() > MAX_GATEWAY_MESSAGE => {
                            eprintln!("net: mensaje del gateway demasiado grande, reconectando");
                            session.on_close(None)
                        }
                        Ok(Some(json)) => {
                            link.guilds = zlib.take_guilds();
                            on_payload(&json, session, store, emit, save, link)
                        }
                        Ok(None) => continue,
                        // Corrupt, too large or assembled too slowly (Timeout).
                        Err(_) => {
                            eprintln!("net: flujo zlib corrupto, reconectando");
                            session.on_close(None)
                        }
                    }
                }
                Some(Ok(WsMessage::Text(text))) => on_payload(text.as_bytes(), session, store, emit, save, link),
                Some(Ok(WsMessage::Close(frame))) => {
                    let code = frame.map(|f| u16::from(f.code));
                    eprintln!("net: el gateway cerró la conexión ({code:?})");
                    return session.on_close(code);
                }
                Some(Ok(_)) => continue,
                Some(Err(_)) | None => {
                    eprintln!("net: conexión perdida");
                    return session.on_close(None);
                }
            },
            // Only once identified: op 4 before READY would be refused.
            Ok(()) = link.outgoing.changed(), if link.ready && !full => {
                budget.take(clock());
                link.outgoing.borrow_and_update().clone().map(Action::Send).into_iter().collect()
            }
            Some((made, op)) = link.stream_ops.recv(), if link.ready && !full => {
                if made != link.readies {
                    continue;
                }
                budget.take(clock());
                vec![Action::Send(op)]
            }
        };
        for action in actions {
            match action {
                Action::Send(text) => {
                    let sent = tokio::time::timeout(SEND_TIMEOUT, ws.send(WsMessage::text(text)));
                    if !matches!(sent.await, Ok(Ok(()))) {
                        return session.on_close(None);
                    }
                }
                Action::ScheduleHeartbeat(d) => {
                    let d = d.min(MAX_HEARTBEAT);
                    let d = if std::mem::take(&mut first_beat) {
                        jitter(d)
                    } else {
                        d
                    };
                    let now = tokio::time::Instant::now();
                    heartbeat.as_mut().reset(now.checked_add(d).unwrap_or(now));
                    armed = true;
                }
                terminal @ (Action::Reconnect { .. } | Action::Fatal(_)) => {
                    // Not 1000/1001: those would invalidate the session.
                    let frame = CloseFrame {
                        code: CloseCode::from(4000),
                        reason: "".into(),
                    };
                    let _ =
                        tokio::time::timeout(Duration::from_secs(2), ws.close(Some(frame))).await;
                    return vec![terminal];
                }
            }
        }
    }
}

/// E14: Discord allows 120 gateway sends per 60 s. Voice sends (op 4,
/// op 8 and Go Live) share at most [`VOICE_SENDS`] of them, leaving the
/// rest for heartbeats, IDENTIFY and RESUME; op 8 stops at
/// [`MEMBER_SENDS`] so op 4 and Go Live (op 19 included) keep room.
#[derive(Default)]
struct SendBudget(std::collections::VecDeque<std::time::Instant>);

const SEND_WINDOW: Duration = Duration::from_secs(60);
const VOICE_SENDS: usize = 100;
const MEMBER_SENDS: usize = 70;
const _: () = assert!(VOICE_SENDS < 120 && MEMBER_SENDS < VOICE_SENDS);

impl SendBudget {
    fn used(&self, now: std::time::Instant) -> usize {
        self.0
            .iter()
            .filter(|&&t| now.saturating_duration_since(t) < SEND_WINDOW)
            .count()
    }

    fn allows(&self, now: std::time::Instant, limit: usize) -> bool {
        self.used(now) < limit
    }

    fn take(&mut self, now: std::time::Instant) {
        while self
            .0
            .front()
            .is_some_and(|&t| now.saturating_duration_since(t) >= SEND_WINDOW)
        {
            self.0.pop_front();
        }
        self.0.push_back(now);
    }

    /// When the oldest send leaves the window.
    fn next_free(&self) -> Option<std::time::Instant> {
        self.0.front().map(|&t| t + SEND_WINDOW)
    }
}

/// How often the gateway loop asks the Store for op 8 batches.
const MEMBER_REQUESTS_EVERY: Duration = Duration::from_secs(2);

/// Op 8 batches waiting to go out: the Store limits them per guild, not
/// overall, and the gateway allows 120 sends per minute (heartbeats and
/// op 4 included). At most one op 8 per tick (30 per minute); the rest
/// waits here. The Store already caps its queue (500 members), so the
/// backlog stays small; past [`MAX_MEMBER_BATCHES`] the oldest is dropped
/// and those members are asked for again on their next voice state.
#[derive(Default)]
struct MemberRequests(std::collections::VecDeque<(u64, Vec<u64>)>);

const MAX_MEMBER_BATCHES: usize = 256;

impl MemberRequests {
    fn tick(&mut self, store: &Mutex<Store>, now: std::time::Instant) -> Vec<Action> {
        if self.0.is_empty() {
            self.0.extend(lock(store).take_member_requests(now));
            while self.0.len() > MAX_MEMBER_BATCHES {
                self.0.pop_front();
            }
        }
        self.0
            .pop_front()
            .map(|(guild, ids)| Action::Send(protocol::request_guild_members(guild, &ids)))
            .into_iter()
            .collect()
    }
}

fn on_payload(
    bytes: &[u8],
    session: &mut Session<&str>,
    store: &Mutex<Store>,
    emit: Emit<'_>,
    save: &mut Option<&Token>,
    link: &mut Link<'_>,
) -> Vec<Action> {
    let event = match protocol::parse(bytes) {
        Ok(e) => e,
        Err(_) => {
            // The parser error can quote received data: log only the fact.
            eprintln!("net: trama del gateway ignorada");
            return Vec::new();
        }
    };
    let mut actions = session.on_event_at(&event, clock());
    if let GatewayEvent::Dispatch { kind, data, .. } = event {
        if kind == "READY" || kind == "RESUMED" {
            link.ready = true;
        }
        if kind == "READY" {
            // A new session: Discord dropped our Go Lives with the old one
            // and the voice loop starts over. Go Live ops queued while
            // disconnected are stale (a resumed session keeps them).
            while link.stream_ops.try_recv().is_ok() {}
        }
        // A large guild arrives lazily after op 37: its member list
        // subscription only takes once it is there.
        if kind == "GUILD_CREATE" && lazy_guild_is_watched(data, store) {
            link.search.tx.members.again();
        }
        match dispatch(kind, data, session, store, emit, link) {
            Some(true) => {
                if let Some(token) = save.take() {
                    save_token(token, emit);
                }
                link.search.tx.presence.again();
                link.search.tx.members.again();
                // Op 37: large guilds send nothing to a user account that
                // is not subscribed to them.
                let guilds: Vec<u64> = lock(store).guilds().iter().map(|g| g.id).collect();
                if !guilds.is_empty() {
                    actions.push(Action::Send(protocol::guild_subscriptions(&guilds)));
                }
            }
            // Unreadable READY: reconnect with the growing backoff.
            Some(false) => return session.on_close(None),
            None => {}
        }
    }
    actions
}

/// Keeps the token once Discord accepted it.
fn save_token(token: &Token, emit: Emit<'_>) {
    match token::save(token) {
        Ok(()) => token::clear_logout_pending(),
        Err(_) => emit(UiUpdate::Error(
            t!("No se pudo guardar la sesión en el llavero de Windows: \
             tendrás que pegar el token la próxima vez.")
            .into(),
        )),
    }
}

/// `user.premium_type` of a READY (0 when absent): only the Go Live quality
/// limit reads it. Every other field is skipped without being kept.
fn premium_type(data: &RawValue) -> u8 {
    #[derive(serde::Deserialize)]
    struct Ready {
        user: ReadyUser,
    }
    #[derive(serde::Deserialize)]
    struct ReadyUser {
        #[serde(default)]
        premium_type: Option<u8>,
    }
    serde_json::from_str::<Ready>(data.get())
        .ok()
        .and_then(|r| r.user.premium_type)
        .unwrap_or(0)
}

/// `Some(ok)` for READY, `None` for every other event.
fn dispatch(
    kind: &str,
    data: &RawValue,
    session: &mut Session<&str>,
    store: &Mutex<Store>,
    emit: Emit<'_>,
    link: &mut Link<'_>,
) -> Option<bool> {
    match kind {
        "READY" => {
            // I4: parsed and built without the Store lock; only the swap
            // holds it, and the old state is dropped after unlocking.
            let guilds = std::mem::take(&mut link.guilds);
            let applied = Store::prepare_split_ready(data, guilds).map(|(prepared, info)| {
                let (old, guilds) = {
                    let mut s = lock(store);
                    let old = s.replace_ready(prepared);
                    (old, s.guilds().len())
                };
                drop(old);
                (info, guilds)
            });
            match applied {
                Ok((info, guilds)) => {
                    // Go Live quality cap: Nitro tier of this account.
                    crate::video_quality::set_premium(premium_type(data));
                    // Solo la máscara del correo pasa a la vista de ajustes.
                    #[derive(serde::Deserialize)]
                    struct ReadyMail {
                        user: Mail,
                    }
                    #[derive(serde::Deserialize)]
                    struct Mail {
                        email: Option<String>,
                    }
                    let email = serde_json::from_str::<ReadyMail>(data.get())
                        .ok()
                        .and_then(|ready| ready.user.email);
                    crate::plugins::mask_email(email.as_deref());
                    let me = lock(store).me().id;
                    // Counted only here, where the voice loop hears of it
                    // too, with the same number (I1): an unreadable READY
                    // must not put the two counts apart. Any op made before
                    // it is stale.
                    link.readies = link.readies.wrapping_add(1);
                    let _ = link.voice.send(VoiceEvent::GatewayReady {
                        me,
                        session_id: Zeroizing::new(info.session_id.clone()),
                        generation: link.readies,
                    });
                    session.on_ready(info.session_id, info.resume_gateway_url);
                    eprintln!("net: READY, {guilds} servidores");
                    emit(UiUpdate::Ready);
                    Some(true)
                }
                Err(_) => {
                    eprintln!("net: READY ilegible, se reintenta");
                    emit(UiUpdate::Error(
                        t!("Discord envió datos de inicio que no se pudieron leer. \
                         Reintentando la conexión…")
                        .into(),
                    ));
                    Some(false)
                }
            }
        }
        "RESUMED" => {
            eprintln!("net: RESUMED");
            None
        }
        "STREAM_CREATE" | "STREAM_SERVER_UPDATE" | "STREAM_DELETE" => {
            match go_live_event(kind, data) {
                Some(event) => {
                    let _ = link.voice.send(event);
                }
                // The payload can carry the stream token: kind only.
                None => eprintln!("net: evento {kind} ignorado"),
            }
            None
        }
        "VOICE_SERVER_UPDATE" => {
            match serde_json::from_str::<VoiceServer>(data.get()) {
                Ok(VoiceServer {
                    endpoint: Some(endpoint),
                    token,
                    guild_id,
                    channel_id,
                }) => {
                    let _ = link.voice.send(VoiceEvent::Server {
                        guild: guild_id,
                        channel: channel_id,
                        token: Zeroizing::new(token),
                        endpoint,
                    });
                }
                // No endpoint field at all is not «the server moves» (§5).
                Ok(_) => eprintln!("net: {kind} sin endpoint, ignorado"),
                // serde's message could quote the token: kind only.
                Err(_) => eprintln!("net: evento {kind} ignorado"),
            }
            None
        }
        _ => {
            if kind == "VOICE_STATE_UPDATE" {
                own_voice_state(data, store, &link.voice);
            }
            if kind == "VOICE_CHANNEL_EFFECT_SEND" {
                media::effect(data, link.shared.active.get(), &link.media);
                return None;
            }
            if kind == "CALL_DELETE" {
                call_deleted(data, &link.voice);
            }
            if kind == "GUILD_MEMBERS_CHUNK"
                && let Some(found) = link.search.answer(data)
            {
                emit(found);
            }
            let (update, candidate) = {
                let mut s = lock(store);
                let change = match s.apply_dispatch(kind, data) {
                    Ok(c) => c,
                    Err(_) => {
                        // serde's message can quote the payload: kind only.
                        eprintln!("net: evento {kind} ignorado");
                        None
                    }
                };
                let candidate = if kind == "MESSAGE_CREATE" {
                    s.take_incoming().and_then(|(m, _)| notify_candidate(m, &s))
                } else {
                    None
                };
                let updates =
                    change.map_or_else(Vec::new, |c| to_updates(c, data, &s, link.shared));
                (updates, candidate)
            };
            // Formatting happens without the Store lock.
            for u in update {
                emit(u);
            }
            if let Some(c) = candidate {
                emit(c.into_update());
            }
            None
        }
    }
}

/// STREAM_CREATE, STREAM_SERVER_UPDATE and STREAM_DELETE for the voice loop.
/// The Go Live fields the voice loop uses. Anything else (the viewer list
/// above all) is skipped while parsing, never copied (E15).
#[derive(Deserialize)]
struct GoLiveFields {
    stream_key: Option<serde_json::Value>,
    rtc_server_id: Option<serde_json::Value>,
    rtc_channel_id: Option<serde_json::Value>,
    region: Option<serde_json::Value>,
    paused: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "present")]
    endpoint: Option<Option<serde_json::Value>>,
    token: Option<serde_json::Value>,
    guild_id: Option<serde_json::Value>,
}

fn go_live_event(kind: &str, data: &RawValue) -> Option<VoiceEvent> {
    use dl_voice::stream;
    let f: GoLiveFields = serde_json::from_str(data.get()).ok()?;
    if kind == "STREAM_SERVER_UPDATE" && f.endpoint.is_none() {
        return None;
    }
    let mut d = serde_json::Map::new();
    for (name, value) in [
        ("stream_key", f.stream_key),
        ("rtc_server_id", f.rtc_server_id),
        ("rtc_channel_id", f.rtc_channel_id),
        ("region", f.region),
        ("paused", f.paused),
        // A present null endpoint means «wait for the next update».
        (
            "endpoint",
            f.endpoint.map(|e| e.unwrap_or(serde_json::Value::Null)),
        ),
        ("token", f.token),
        ("guild_id", f.guild_id),
    ] {
        if let Some(value) = value {
            d.insert(name.into(), value);
        }
    }
    let d = serde_json::Value::Object(d);
    Some(match kind {
        "STREAM_CREATE" => VoiceEvent::StreamCreate(stream::parse_stream_create(&d)?),
        "STREAM_SERVER_UPDATE" => VoiceEvent::StreamServer(stream::parse_stream_server_update(&d)?),
        _ => VoiceEvent::StreamDelete(d.get("stream_key")?.as_str()?.parse().ok()?),
    })
}

#[derive(Deserialize)]
struct VoiceServer {
    token: String,
    #[serde(
        default,
        deserialize_with = "dl_core::model::snowflake::option::deserialize"
    )]
    guild_id: Option<u64>,
    #[serde(
        default,
        deserialize_with = "dl_core::model::snowflake::option::deserialize"
    )]
    channel_id: Option<u64>,
    /// `None`: missing (ignored); `Some(None)`: null, the server moves.
    #[serde(default, deserialize_with = "present")]
    endpoint: Option<Option<String>>,
}

/// §5 of the final review: tells a missing field (`None`) from a null
/// one (`Some(None)`).
fn present<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

#[derive(Deserialize)]
struct OwnVoiceState {
    #[serde(deserialize_with = "dl_core::model::snowflake::deserialize")]
    user_id: u64,
    #[serde(
        default,
        deserialize_with = "dl_core::model::snowflake::option::deserialize"
    )]
    guild_id: Option<u64>,
    #[serde(
        default,
        deserialize_with = "dl_core::model::snowflake::option::deserialize"
    )]
    channel_id: Option<u64>,
    #[serde(default)]
    session_id: String,
}

/// Feature 10: CALL_DELETE ends our session if we are in that private
/// call; the manager checks it against its target.
fn call_deleted(data: &RawValue, voice: &mpsc::UnboundedSender<VoiceEvent>) {
    #[derive(Deserialize)]
    struct Gone {
        #[serde(deserialize_with = "dl_core::model::snowflake::deserialize")]
        channel_id: u64,
    }
    if let Ok(gone) = serde_json::from_str::<Gone>(data.get()) {
        let _ = voice.send(VoiceEvent::CallEnded(gone.channel_id));
    }
}

/// Our own VOICE_STATE_UPDATE carries the voice session id for dl-voice.
fn own_voice_state(
    data: &RawValue,
    store: &Mutex<Store>,
    voice: &mpsc::UnboundedSender<VoiceEvent>,
) {
    let Ok(state) = serde_json::from_str::<OwnVoiceState>(data.get()) else {
        return;
    };
    if state.user_id != lock(store).me().id {
        return;
    }
    let _ = voice.send(VoiceEvent::OwnState {
        guild: state.guild_id,
        channel: state.channel_id,
        session_id: Zeroizing::new(state.session_id),
    });
}

/// Who is in `channel`, for the UI. Speaking is only known by the voice
/// task, which sends its own updates for the channel we are in.
fn voice_states(store: &Store, channel: u64) -> UiUpdate {
    UiUpdate::VoiceStates {
        channel,
        users: store
            .voice()
            .in_channel(channel)
            .map(|v| (v.user, false, v.mute, v.deaf))
            .collect(),
    }
}

fn to_updates(
    change: Change,
    data: &RawValue,
    store: &Store,
    shared: &voice::Shared,
) -> Vec<UiUpdate> {
    match change {
        Change::Voice { from, to } => {
            let to = to.filter(|&c| Some(c) != from);
            let mut out = Vec::new();
            for channel in from.into_iter().chain(to) {
                if channel == shared.active.get() {
                    // The voice session sends it with the speaking rings.
                    shared.dirty.set(true);
                } else {
                    out.push(voice_states(store, channel));
                }
            }
            out
        }
        Change::Call {
            channel,
            rings: true,
            caller,
        } => vec![UiUpdate::IncomingCall {
            channel,
            from: caller,
        }],
        // `rings` is only true once per ring; a later CALL_UPDATE that
        // still rings for us changes nothing.
        Change::Call { channel, .. } => {
            let me = store.me().id;
            let still = store
                .voice()
                .call(channel)
                .is_some_and(|c| c.ringing.contains(&me) && !c.states.iter().any(|s| s.user == me));
            if still {
                Vec::new()
            } else {
                vec![UiUpdate::CallStopped(channel)]
            }
        }
        other => to_update(other, data, store).into_iter().collect(),
    }
}

fn to_update(change: Change, data: &RawValue, store: &Store) -> Option<UiUpdate> {
    Some(match change {
        Change::Messages(ch) => UiUpdate::Messages(ch),
        Change::Channels(g) => UiUpdate::Channels(g),
        Change::Guilds => UiUpdate::Guilds,
        Change::Typing { channel, user } => {
            if user == store.me().id {
                return None;
            }
            UiUpdate::Typing {
                channel,
                user_id: user,
                user: typing_name(data, store, channel),
            }
        }
        Change::Me => UiUpdate::Me,
        Change::Members => UiUpdate::MemberList,
        Change::Relations => UiUpdate::Social(crate::bridge::SocialReply::Changed),
        Change::Voice { .. } | Change::Call { .. } => return None,
    })
}

#[derive(Deserialize)]
struct NameUser {
    username: CompactString,
    #[serde(default)]
    global_name: Option<CompactString>,
}

impl NameUser {
    fn name(self) -> CompactString {
        self.global_name.unwrap_or(self.username)
    }
}

#[derive(Deserialize)]
struct TypingMember {
    #[serde(default)]
    nick: Option<CompactString>,
    #[serde(default)]
    user: Option<NameUser>,
}

#[derive(Deserialize)]
struct TypingData {
    #[serde(default)]
    member: Option<TypingMember>,
}

/// Guild typing events carry the member; in a DM the channel is named after
/// the other user.
fn typing_name(data: &RawValue, store: &Store, channel: u64) -> CompactString {
    let member = serde_json::from_str::<TypingData>(data.get())
        .ok()
        .and_then(|t| t.member);
    if let Some(m) = member {
        if let Some(nick) = m.nick {
            return nick;
        }
        if let Some(u) = m.user {
            return u.name();
        }
    }
    store.dms().iter().find(|c| c.id == channel).map_or_else(
        || CompactString::const_new(t!("Alguien")),
        |c| c.name.clone(),
    )
}

/// Body of a notification: spoilers hidden, one clean line of at most
/// [`NOTIFY_CHARS`] characters with «…» when cut; a placeholder when there
/// is no text (attachments only).
fn notify_body(content: &str) -> String {
    let line = text::preview(content);
    if line.is_empty() {
        return t!("(archivo adjunto)").into();
    }
    text::cut(&line, NOTIFY_CHARS)
}

/// A message that passed `should_notify`, copied out of the Store so the
/// balloon text is built after the lock is released.
struct Candidate {
    message: dl_core::model::Message,
    guild: Option<u64>,
    /// El autor como se ve en el servidor (su apodo).
    author: CompactString,
    /// «Servidor › #canal», grupo o «Mensaje directo» (`notify::place`).
    channel_name: String,
}

impl Candidate {
    fn into_update(self) -> UiUpdate {
        let m = self.message;
        let (title, body) = if Settings::PRIVATE_NOTIFICATIONS {
            ("DisCol".to_owned(), t!("Mensaje nuevo").to_owned())
        } else {
            (
                crate::notify::title(&self.author, &self.channel_name, TITLE_CHARS),
                notify_body(&m.content),
            )
        };
        UiUpdate::Notify {
            channel: m.channel_id,
            guild: self.guild,
            author: m.author.id,
            mentions: m.mentions,
            title,
            body,
        }
    }
}

pub(crate) fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Whether the already validated message `m` notifies. The channel must be
/// known and visible; DM or guild comes from the Store, not the payload.
/// The focused channel is not known here: the UI drops the notification if
/// the message is in the channel the user is looking at.
fn notify_candidate(m: dl_core::model::Message, store: &Store) -> Option<Candidate> {
    let channel = store.channel_ref(m.channel_id)?;
    if !store.channel_visible(m.channel_id) {
        return None;
    }
    let guild = channel.guild;
    let cx = NotifyContext {
        me: store.me().id,
        focused: None,
        guild,
        guild_default: guild.and_then(|g| store.guild_default_notifications(g)),
        now_ms: now_unix_ms(),
    };
    if !should_notify(&m, store.settings(), cx) {
        return None;
    }
    let guild_name = guild.and_then(|g| store.guilds().iter().find(|x| x.id == g));
    let channel_name = crate::notify::place(
        guild_name.map(|g| g.name.as_str()),
        channel.name,
        channel.kind,
    );
    let author = store
        .incoming_nick()
        .map_or_else(|| m.author.display_name().into(), CompactString::from);
    Some(Candidate {
        message: m,
        author,
        guild,
        channel_name,
    })
}

// ------------------------------------------------------------------- REST

#[derive(Debug, Clone, PartialEq, Eq)]
enum NetError {
    Unauthorized,
    Forbidden,
    NotFound,
    RateLimited,
    Status(u16),
    Network,
    /// The request ran out of time.
    Timeout,
    BadResponse,
    /// A request without a path: never sent.
    BadRequest,
    Invalid(RestError),
    /// Files over the limit of this account or server.
    TooBig,
    /// Attachments refused before any request: the whole notice.
    Files(&'static str),
    /// A 400 whose body Discord explained (profile and status calls):
    /// already Spanish, from `profile::error_text`.
    Discord(String),
    /// Discord asks for a captcha; it is never solved here.
    Captcha,
}

impl NetError {
    fn reason(self) -> String {
        match self {
            NetError::Unauthorized => t!("la sesión ya no es válida.").into(),
            NetError::Forbidden => t!("no tienes permiso.").into(),
            NetError::NotFound => t!("ya no existe.").into(),
            NetError::RateLimited => t!("Discord pide esperar; inténtalo en unos segundos.").into(),
            NetError::Status(code) => tf!("Discord respondió con el error {}.", code),
            NetError::Network => t!("no hay conexión con Discord.").into(),
            NetError::Timeout => t!("Discord tardó demasiado en responder.").into(),
            NetError::BadResponse => t!("la respuesta de Discord no se pudo leer.").into(),
            NetError::BadRequest => t!("la petición no es válida.").into(),
            NetError::Invalid(RestError::InvalidPoll) => t!("la encuesta no es válida.").into(),
            NetError::Invalid(RestError::Empty) => t!("el mensaje está vacío.").into(),
            NetError::Invalid(RestError::TooLong) => {
                t!("el mensaje supera los 2000 caracteres.").into()
            }
            NetError::TooBig => t!("pasan de tu límite de Discord.").into(),
            NetError::Files(text) => text.into(),
            NetError::Discord(text) => text,
            NetError::Captcha => t!("Discord pide un captcha; hazlo desde el navegador.").into(),
        }
    }
}

impl From<RestError> for NetError {
    fn from(e: RestError) -> Self {
        NetError::Invalid(e)
    }
}

/// Moderar en un servidor que exige la verificación en dos pasos.
const TWO_FACTOR: &str = "este servidor pide la verificación en dos pasos para moderar. \
     Hazlo desde discord.com en el navegador.";

struct Rest {
    http: reqwest::Client,
    base: String,
    /// Shared with the upload loop: both run in the network task, and no
    /// borrow is held across an await.
    limiter: Rc<RefCell<RateLimiter>>,
    /// Requests in flight per route, shared with the upload loop.
    turns: Rc<Turns>,
}

/// The limiter expects one request at a time per route, but the command
/// and upload loops may both use one (`POST …/messages`). While the last
/// known window has no spare slot for another request, the next one
/// waits for its turn instead of racing into a 429 (which would resend a
/// whole upload).
/// Routes remembered by [`Turns`] before idle ones are dropped.
const MAX_TURN_ROUTES: usize = 256;

#[derive(Default)]
struct Turns {
    /// (requests in flight, `remaining` from the last answer).
    routes: RefCell<std::collections::HashMap<rest::Route, (u32, Option<u32>)>>,
    done: tokio::sync::Notify,
}

impl Turns {
    async fn take(self: &Rc<Self>, route: &rest::Route) -> Turn {
        loop {
            let done = self.done.notified();
            {
                let mut routes = self.routes.borrow_mut();
                let (busy, remaining) = routes.entry(route.clone()).or_default();
                // `remaining == 0` is the limiter's wait; only spare slots
                // are rationed here, and only while someone holds one.
                let full = *busy > 0 && remaining.is_some_and(|r| *busy >= r);
                if !full {
                    *busy += 1;
                    break;
                }
            }
            done.await;
        }
        Turn {
            turns: Rc::clone(self),
            route: route.clone(),
        }
    }

    fn remaining(&self, route: &rest::Route, remaining: Option<u32>) {
        let mut routes = self.routes.borrow_mut();
        if let Some(entry) = routes.get_mut(route) {
            entry.1 = remaining;
        }
        // Bounded: idle routes are forgotten once there are many.
        if routes.len() > MAX_TURN_ROUTES {
            routes.retain(|_, (busy, _)| *busy > 0);
        }
    }
}

/// A request's slot on its route; freed when dropped (also if cancelled).
struct Turn {
    turns: Rc<Turns>,
    route: rest::Route,
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut routes = self.turns.routes.borrow_mut();
        if let Some(entry) = routes.get_mut(&self.route) {
            entry.0 = entry.0.saturating_sub(1);
            if entry.0 == 0 && entry.1.is_none() {
                routes.remove(&self.route);
            }
        }
        drop(routes);
        self.turns.done.notify_waiters();
    }
}

impl Rest {
    fn new(base: &str, token: &Token) -> Option<Self> {
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, HeaderValue::try_from(token).ok()?);
        for (name, value) in rest::identity_headers(dl_core::identity::current()) {
            let name = HeaderName::from_bytes(name.as_bytes()).ok()?;
            let mut value = HeaderValue::from_str(&value).ok()?;
            value.set_sensitive(true);
            headers.insert(name, value);
        }
        let http = crate::tls::client()
            .default_headers(headers)
            // A redirect could replay a message body elsewhere.
            .redirect(reqwest::redirect::Policy::none())
            .https_only(base.starts_with("https://"))
            .pool_max_idle_per_host(1)
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()
            .ok()?;
        Some(Rest {
            http,
            base: base.trim_end_matches('/').to_owned(),
            limiter: Rc::new(RefCell::new(RateLimiter::new())),
            turns: Rc::default(),
        })
    }

    /// The same client and rate limiter, for the upload loop.
    fn sibling(&self) -> Rest {
        Rest {
            http: self.http.clone(),
            base: self.base.clone(),
            limiter: Rc::clone(&self.limiter),
            turns: Rc::clone(&self.turns),
        }
    }

    /// Sends `req`, honouring the rate limiter; retries once after a 429.
    async fn call(&mut self, req: &Request) -> Result<Vec<u8>, NetError> {
        self.call_as(req, false, None).await
    }

    async fn call_as(
        &mut self,
        req: &Request,
        detailed: bool,
        reason: Option<&str>,
    ) -> Result<Vec<u8>, NetError> {
        let method = match req.method {
            Method::Get => reqwest::Method::GET,
            Method::Post => reqwest::Method::POST,
            Method::Patch => reqwest::Method::PATCH,
            Method::Put => reqwest::Method::PUT,
            Method::Delete => reqwest::Method::DELETE,
        };
        // A request without a path (an invalid key) would hit the API root.
        if req.path.is_empty() {
            return Err(NetError::BadRequest);
        }
        let url = format!("{}{}", self.base, req.path);
        let builder = self.http.request(method, &url);
        let builder = match &req.body {
            Some(body) => builder
                .header(CONTENT_TYPE, "application/json")
                .body(body.clone()),
            // Empty body so POST/PUT/DELETE carry `Content-Length: 0`.
            None if req.method != Method::Get => builder.body(Vec::new()),
            None => builder,
        };
        let builder = match reason {
            Some(reason) => builder.header(roles::REASON_HEADER, reason),
            None => builder,
        };
        self.send_as(&req.route, builder, detailed).await
    }

    /// [`Rest::call`], but a 400 keeps Discord's explanation
    /// ([`NetError::Discord`]): for the profile and status editors.
    async fn call_detailed(&mut self, req: &Request) -> Result<Vec<u8>, NetError> {
        self.call_as(req, true, None).await
    }

    /// [`Rest::call_detailed`] with an audit log reason, already encoded.
    async fn call_reasoned(
        &mut self,
        req: &Request,
        reason: Option<&str>,
    ) -> Result<Vec<u8>, NetError> {
        self.call_as(req, true, reason).await
    }

    /// Sends a multipart message (attachments). The body moves into the
    /// request without a copy; a retry after a 429 shares the same bytes.
    async fn call_multipart(
        &mut self,
        req: rest::MultipartRequest,
        timeout: Duration,
    ) -> Result<Vec<u8>, NetError> {
        if req.path.is_empty() {
            return Err(NetError::BadRequest);
        }
        let url = format!("{}{}", self.base, req.path);
        let builder = self
            .http
            .post(&url)
            .header(CONTENT_TYPE, req.content_type.as_str())
            // Replaces the client's 30 s for this request only.
            .timeout(timeout)
            .body(req.body);
        self.send(&req.route, builder).await
    }

    /// Runs `template` under the rate limiter; retries once after a 429.
    /// Its body must be in memory (cloning it then shares the bytes).
    async fn send(
        &mut self,
        route: &rest::Route,
        template: reqwest::RequestBuilder,
    ) -> Result<Vec<u8>, NetError> {
        self.send_as(route, template, false).await
    }

    /// `detailed`: a 400 reads Discord's reason ([`NetError::Discord`]).
    async fn send_as(
        &mut self,
        route: &rest::Route,
        template: reqwest::RequestBuilder,
        detailed: bool,
    ) -> Result<Vec<u8>, NetError> {
        for attempt in 0..2 {
            let _turn = self.turns.take(route).await;
            // Asked again after each sleep: another request may have
            // pushed the route's or the global window further.
            loop {
                let wait = self
                    .limiter
                    .borrow_mut()
                    .wait_for(route, std::time::Instant::now());
                match wait {
                    Some(wait) => tokio::time::sleep(wait).await,
                    None => break,
                }
            }
            let builder = template.try_clone().ok_or(NetError::BadRequest)?;
            let resp = builder.send().await.map_err(|e| {
                if e.is_timeout() {
                    NetError::Timeout
                } else {
                    NetError::Network
                }
            })?;
            let status = resp.status().as_u16();
            let now = std::time::Instant::now();
            let headers = rate_headers(resp.headers());
            self.turns.remaining(route, headers.remaining);
            self.limiter.borrow_mut().update(route, &headers, now);
            match status {
                401 if detailed => {
                    let body = read_capped(resp).await?;
                    return Err(if dl_core::guild_ops::needs_two_factor(&body) {
                        NetError::Discord(t!(TWO_FACTOR).into())
                    } else {
                        NetError::Unauthorized
                    });
                }
                401 => return Err(NetError::Unauthorized),
                429 => {
                    let header = resp
                        .headers()
                        .get("retry-after")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    let body = read_capped(resp).await?;
                    self.limiter
                        .borrow_mut()
                        .on_429_response(route, &body, header.as_deref(), now);
                    if attempt == 0 {
                        continue;
                    }
                    return Err(NetError::RateLimited);
                }
                403 => return Err(NetError::Forbidden),
                404 => return Err(NetError::NotFound),
                400 if detailed => {
                    let body = read_capped(resp).await?;
                    if dl_core::guild_ops::needs_captcha(&body) {
                        return Err(NetError::Captcha);
                    }
                    return Err(match dl_core::profile::error_text(&body) {
                        Some(text) => NetError::Discord(text),
                        None => NetError::Status(400),
                    });
                }
                200..=299 => return read_capped(resp).await,
                other => return Err(NetError::Status(other)),
            }
        }
        Err(NetError::RateLimited)
    }
}

/// Reads a response body, refusing anything over [`MAX_REST_BODY`].
async fn read_capped(mut resp: reqwest::Response) -> Result<Vec<u8>, NetError> {
    if resp
        .content_length()
        .is_some_and(|n| n > MAX_REST_BODY as u64)
    {
        return Err(NetError::BadResponse);
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|_| NetError::Network)? {
        if body.len() + chunk.len() > MAX_REST_BODY {
            return Err(NetError::BadResponse);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn rate_headers(h: &HeaderMap) -> RateHeaders {
    let get = |name: &str| h.get(name).and_then(|v| v.to_str().ok());
    RateHeaders {
        remaining: get("x-ratelimit-remaining").and_then(|v| v.parse().ok()),
        reset_after: get("x-ratelimit-reset-after").and_then(|v| v.parse().ok()),
        bucket: get("x-ratelimit-bucket").map(str::to_owned),
    }
}

/// Snowflake-shaped nonce: milliseconds since the Discord epoch plus a
/// counter in the low 22 bits.
fn next_nonce(counter: &mut u64) -> u64 {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    *counter = counter.wrapping_add(1);
    (ms.saturating_sub(DISCORD_EPOCH_MS) << 22) | (*counter & 0x3F_FFFF)
}

/// Id of the message in a "create message" response.
fn sent_id(body: &[u8]) -> Option<u64> {
    #[derive(Deserialize)]
    struct Created<'a> {
        id: &'a str,
    }
    serde_json::from_slice::<Created>(body)
        .ok()?
        .id
        .parse()
        .ok()
}

fn failure_label(cmd: &UiCommand) -> &'static str {
    match cmd {
        UiCommand::OpenChannel { .. } => t!("No se pudo abrir el canal"),
        UiCommand::JumpUnread { .. } => t!("No se pudo cargar el primer mensaje sin leer"),
        UiCommand::LoadOlder(_) => t!("No se pudieron cargar mensajes anteriores"),
        UiCommand::LoadNewer(_) => t!("No se pudieron cargar mensajes recientes"),
        UiCommand::OpenDm(_) => t!("No se pudo abrir el mensaje directo"),
        UiCommand::SearchMembers { .. } => "",
        UiCommand::Send { .. } => t!("No se pudo enviar el mensaje"),
        UiCommand::SendFiles { .. } => t!("No se pudieron enviar los archivos"),
        UiCommand::Edit { .. } => t!("No se pudo editar el mensaje"),
        UiCommand::Delete { .. } => t!("No se pudo borrar el mensaje"),
        UiCommand::ReactionUsers { .. } => t!("No se pudo consultar la reacción"),
        UiCommand::React { .. } => t!("No se pudo cambiar la reacción"),
        UiCommand::Typing(_) => t!("No se pudo avisar de que escribes"),
        UiCommand::MarkRead { .. } | UiCommand::AckBulk(_) => t!("No se pudo marcar como leído"),
        UiCommand::MuteTarget { .. } => t!("No se pudo cambiar el silencio"),
        UiCommand::NotifyLevel { .. } => t!("No se pudieron cambiar los avisos"),
        UiCommand::LoadPins(_) => "",
        // `servers::run` answers every failure itself.
        UiCommand::Social(_) => "",
        UiCommand::Server(_) | UiCommand::Roles(_) | UiCommand::Media(_) => "",
        UiCommand::Threads(_) | UiCommand::Search(_) => "",
        UiCommand::JumpTo { .. } => t!("No se pudo ir al mensaje"),
        UiCommand::RingCall { .. } => t!("No se pudo llamar"),
        UiCommand::ExpirePresence { .. } => "",
        UiCommand::SetPresence { .. } => t!("No se pudo guardar el estado"),
        UiCommand::LoadProfile | UiCommand::SaveProfile(_) => "",
        UiCommand::WatchMembers { .. }
        | UiCommand::UnwatchMembers
        | UiCommand::LoadUserCard { .. } => "",
        UiCommand::SaveNote { .. } => t!("guardar la nota"),
        UiCommand::StopRinging { .. }
        | UiCommand::LoadImage { .. }
        | UiCommand::JoinVoice { .. }
        | UiCommand::LeaveVoice
        | UiCommand::SetMute(_)
        | UiCommand::SetDeaf(_)
        | UiCommand::FocusCamera(_)
        | UiCommand::WatchStream(_)
        | UiCommand::StopWatching
        | UiCommand::Share { .. }
        | UiCommand::VideoPanel { .. }
        | UiCommand::Logout
        | UiCommand::Shutdown => "",
    }
}

/// The command loop's side of the image loader.
struct Images {
    jobs: mpsc::Sender<images::Request>,
    /// The open channel; requests of other channels are dropped.
    open: watch::Sender<Option<u64>>,
    /// Voice messages, GIF, stickers and soundboard run beside the loop.
    media: media::Jobs,
}

/// Whether this GUILD_CREATE is the guild whose member list we follow.
fn lazy_guild_is_watched(data: &RawValue, store: &Mutex<Store>) -> bool {
    #[derive(Deserialize)]
    struct Id {
        #[serde(deserialize_with = "dl_core::model::snowflake::deserialize")]
        id: u64,
    }
    let Ok(g) = serde_json::from_str::<Id>(data.get()) else {
        return false;
    };
    lock(store).member_list().is_some_and(|l| l.guild == g.id)
}

/// `WatchMembers`: follow the list in the Store and ask Discord for the
/// ranges around `index` (nothing is sent when they did not change).
fn watch_members(
    store: &Mutex<Store>,
    emit: Emit<'_>,
    members: &PresenceTx,
    guild: u64,
    channel: u64,
    index: u32,
) {
    let mut s = lock(store);
    let previous = s.member_list().map(|l| l.guild);
    let changed = s.watch_members(guild, channel);
    drop(s);
    let ranges = dl_core::member_list::ranges_for(index);
    members.set_if_new(protocol::member_list_subscription(
        guild, channel, &ranges, previous,
    ));
    if changed {
        emit(UiUpdate::MemberList);
    }
}

/// `UnwatchMembers`: drop the list and its channels' subscription.
fn unwatch_members(store: &Mutex<Store>, emit: Emit<'_>, members: &PresenceTx) {
    let mut s = lock(store);
    let Some(guild) = s.member_list().map(|l| l.guild) else {
        return;
    };
    s.unwatch_members();
    drop(s);
    members.set_if_new(protocol::member_list_unsubscribe(guild));
    emit(UiUpdate::MemberList);
}

/// Por qué no hay perfil, para la ficha.
fn no_profile(e: NetError) -> String {
    match e {
        NetError::Forbidden | NetError::NotFound => t!("Discord no enseña este perfil: no \
             compartís ningún servidor, te bloqueó o la cuenta ya no existe.")
        .into(),
        NetError::RateLimited => {
            t!("Discord pide esperar un poco antes de pedir más perfiles.").into()
        }
        e => tf!("No se pudo cargar el perfil: {}", e.reason()),
    }
}

/// `LoadUserCard`: el perfil y, si no somos nosotros, la nota.
async fn load_user_card(
    rest: &mut Rest,
    store: &Mutex<Store>,
    emit: Emit<'_>,
    user: u64,
    guild: Option<u64>,
) -> Result<(), NetError> {
    use dl_core::user_card;
    let mut from = guild;
    let result = loop {
        match rest.call_detailed(&user_card::get(user, from)).await {
            Ok(body) => {
                let card = user_card::parse(&body, from).map(Box::new);
                break card.ok_or_else(|| no_profile(NetError::BadResponse));
            }
            Err(NetError::Unauthorized) => return Err(NetError::Unauthorized),
            // Ya no está en el servidor: queda su perfil global.
            Err(NetError::Forbidden | NetError::NotFound) if from.is_some() => from = None,
            Err(e) => break Err(no_profile(e)),
        }
    };
    emit(UiUpdate::UserCard {
        user,
        guild,
        result,
    });
    if user == lock(store).me().id {
        return Ok(());
    }
    let note = match rest.call(&user_card::get_note(user)).await {
        Ok(body) => user_card::parse_note(&body),
        Err(NetError::NotFound) => Some(String::new()),
        Err(NetError::Unauthorized) => return Err(NetError::Unauthorized),
        // Sin saber la que hay no se deja escribir encima.
        Err(_) => None,
    };
    if let Some(note) = note {
        emit(UiUpdate::UserNote { user, note });
    }
    Ok(())
}

// The loop's inputs are its channels; a struct would only rename them.
#[allow(clippy::too_many_arguments)]
async fn command_loop(
    rest: &mut Rest,
    store: &Mutex<Store>,
    emit: Emit<'_>,
    commands: &mut mpsc::Receiver<UiCommand>,
    images: &mut Images,
    voice: &mpsc::UnboundedSender<VoiceEvent>,
    uploads: &mpsc::Sender<Upload>,
    stop: &StopHandle,
    search: &SearchTx,
) -> Exit {
    let mut nonce = 0u64;
    let mut waiting = std::collections::VecDeque::new();
    loop {
        let cmd = match waiting.pop_front() {
            Some(cmd) => cmd,
            None => match commands.recv().await {
                Some(cmd) => cmd,
                // The UI dropped its sender.
                None => return Exit::Shutdown,
            },
        };
        let cmd = match as_voice(cmd) {
            Ok(event) => {
                let _ = voice.send(event);
                continue;
            }
            Err(cmd) => cmd,
        };
        let label = failure_label(&cmd);
        let opening = match &cmd {
            UiCommand::OpenChannel { channel, .. } | UiCommand::JumpTo { channel, .. } => {
                Some(*channel)
            }
            _ => None,
        };
        let sending = match &cmd {
            UiCommand::Send { seq, .. } | UiCommand::SendFiles { seq, .. } => Some(*seq),
            _ => None,
        };
        match cmd {
            UiCommand::Shutdown => return Exit::Shutdown,
            UiCommand::Logout => return Exit::LoggedOut { requested: true },
            _ => {}
        }
        let work = async {
            match cmd {
                UiCommand::OpenChannel { channel } => {
                    images.open.send_replace(Some(channel));
                    open_channel(rest, store, emit, channel).await
                }
                UiCommand::LoadImage { key, url, w, h } => {
                    // A full queue drops the request; the UI asks again later.
                    let channel = *images.open.borrow();
                    let _ = images.jobs.try_send(images::Request {
                        key,
                        url,
                        w,
                        h,
                        channel,
                    });
                    Ok(())
                }
                UiCommand::RingCall {
                    channel,
                    recipients,
                    generation,
                } => {
                    // I13: hung up (or another call) since it was asked:
                    // ringing now would call someone back for nothing.
                    if !stop.current(generation) {
                        return Ok(());
                    }
                    let req = call_ring_request(channel, recipients.as_deref(), true);
                    rest.call(&req).await.map(drop)
                }
                UiCommand::StopRinging {
                    channel,
                    recipients,
                } => {
                    let req = call_ring_request(channel, recipients.as_deref(), false);
                    rest.call(&req).await.map(drop)
                }
                UiCommand::SearchMembers { seq, query, guilds } => {
                    search.ask(SearchReq { seq, query, guilds });
                    Ok(())
                }
                UiCommand::LoadProfile => load_profile(rest, store, emit).await,
                UiCommand::WatchMembers {
                    guild,
                    channel,
                    index,
                } => {
                    watch_members(store, emit, &search.members, guild, channel, index);
                    Ok(())
                }
                UiCommand::UnwatchMembers => {
                    unwatch_members(store, emit, &search.members);
                    Ok(())
                }
                UiCommand::LoadUserCard { user, guild } => {
                    load_user_card(rest, store, emit, user, guild).await
                }
                UiCommand::SaveNote { user, note } => rest
                    .call(&dl_core::user_card::put_note(user, &note))
                    .await
                    .map(|_| ()),
                UiCommand::SaveProfile(save) => save_profile(rest, store, emit, &save).await,
                UiCommand::ExpirePresence { owner, deadline } => {
                    use dl_core::presence as p;
                    let mut s = lock(store);
                    if s.me().id == owner
                        && s.my_custom_status().and_then(|v| v.expires_at_ms) == Some(deadline)
                        && deadline <= now_unix_ms()
                    {
                        let status = p::Status::parse(s.my_status()).unwrap_or_default();
                        s.set_my_presence(status, None);
                        drop(s);
                        search.presence.set(p::presence_update_with(
                            status,
                            None,
                            now_unix_ms(),
                            &crate::activity::current(),
                        ));
                        emit(UiUpdate::Me);
                    }
                    Ok(())
                }
                UiCommand::SetPresence { status, custom } => {
                    set_presence(rest, store, emit, &search.presence, status, custom).await
                }
                UiCommand::OpenDm(user) => {
                    let body = rest.call(&rest::create_dm(user)).await?;
                    let opened = lock(store).apply_dm(&body).ok().flatten();
                    match opened {
                        Some(ch) => {
                            emit(UiUpdate::Channels(0));
                            emit(UiUpdate::DmOpened(ch));
                            Ok(())
                        }
                        None => Err(NetError::BadResponse),
                    }
                }
                UiCommand::LoadNewer(ch) => {
                    let r = load_newer(rest, store, emit, ch).await;
                    emit(UiUpdate::NewerLoaded { channel: ch });
                    r
                }
                UiCommand::JumpUnread { channel, after } => {
                    threads::jump_unread(rest, store, emit, channel, after).await
                }
                UiCommand::LoadOlder(ch) => {
                    let r = load_older(rest, store, emit, ch).await;
                    // M1: always answered, so the list can ask again.
                    emit(UiUpdate::OlderLoaded {
                        channel: ch,
                        start: matches!(r, Ok(true)),
                    });
                    r.map(drop)
                }
                UiCommand::Send {
                    channel,
                    content,
                    reply_to,
                    seq,
                } => {
                    let epoch = lock(store).epoch();
                    match rest::send_message(channel, &content, reply_to, next_nonce(&mut nonce))
                        .map(|req| crate::plugins::reply(req, reply_to))
                    {
                        Ok(req) => rest.call(&req).await.map(|body| {
                            // I14: the reply itself goes into the cache, so a
                            // missed MESSAGE_CREATE leaves no gap.
                            reconciled(store, emit, epoch, channel, None, &body);
                            emit(UiUpdate::Sent {
                                seq,
                                message: sent_id(&body),
                            });
                        }),
                        Err(e) => Err(e.into()),
                    }
                }
                UiCommand::SendFiles {
                    channel,
                    content,
                    files,
                    outside,
                    reply_to,
                    seq,
                } => {
                    let job = Upload {
                        channel,
                        content,
                        files,
                        outside,
                        reply_to,
                        seq,
                    };
                    // The upload loop answers with Sent or SendFailed.
                    uploads
                        .try_send(job)
                        .map_err(|_| NetError::Files(t!(UPLOAD_BUSY)))
                }
                UiCommand::Edit {
                    channel,
                    message,
                    content,
                } => match rest::edit_message(channel, message, &content) {
                    Ok(req) => {
                        let epoch = lock(store).epoch();
                        rest.call(&req).await.map(|body| {
                            reconciled(store, emit, epoch, channel, Some(message), &body);
                        })
                    }
                    Err(e) => Err(e.into()),
                },
                UiCommand::Delete { channel, message } => rest
                    .call(&rest::delete_message(channel, message))
                    .await
                    .map(drop),
                UiCommand::ReactionUsers {
                    channel,
                    message,
                    emoji,
                    limit,
                } => {
                    if let Some(req) = rest::reaction_users(channel, message, &emoji, limit) {
                        rest.call(&req).await.map(|body| {
                            let names = crate::plugins::ports::reaction_names(&body, limit);
                            emit(UiUpdate::ReactionNames {
                                channel,
                                message,
                                names,
                            });
                        })
                    } else {
                        Ok(())
                    }
                }
                UiCommand::React {
                    channel,
                    message,
                    emoji,
                    add,
                } => match reaction_request(channel, message, &emoji, add) {
                    Some(req) => rest.call(&req).await.map(drop),
                    // An invalid emoji key: dropped silently.
                    None => Ok(()),
                },
                UiCommand::Typing(ch) => rest.call(&rest::typing(ch)).await.map(drop),
                UiCommand::MarkRead { channel, message } => {
                    let r = rest.call(&rest::ack(channel, message)).await.map(drop);
                    acked(store, emit, channel, message, r.is_ok());
                    r
                }
                UiCommand::AckBulk(list) => ack_bulk(rest, store, emit, &list).await,
                UiCommand::MuteTarget {
                    guild,
                    channel,
                    mute,
                } => {
                    let now = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map_or(0, |d| d.as_millis() as u64);
                    let local = lock(store).local_mute(guild, channel, mute, now);
                    if let Some(ok) = local {
                        if ok {
                            emit(UiUpdate::Guilds);
                            emit(UiUpdate::Channels(guild.unwrap_or(0)));
                        } else {
                            emit(UiUpdate::Error(
                                t!("No se pudo aplicar el silencio local.").into(),
                            ));
                        }
                        Ok(())
                    } else {
                        let req = dl_core::channel_ops::mute_settings(guild, channel, mute, now);
                        guild_settings(rest, store, emit, guild, &req).await
                    }
                }
                UiCommand::NotifyLevel { guild, level } => {
                    let req = dl_core::channel_ops::level_settings(guild, level);
                    guild_settings(rest, store, emit, Some(guild), &req).await
                }
                UiCommand::LoadPins(channel) => {
                    match rest.call(&dl_core::channel_ops::get_pins(channel)).await {
                        Err(NetError::Unauthorized) => Err(NetError::Unauthorized),
                        r => {
                            let pins = r.ok().and_then(|b| dl_core::channel_ops::parse_pins(&b));
                            emit(UiUpdate::Pins { channel, pins });
                            Ok(())
                        }
                    }
                }
                UiCommand::Server(op) => servers::run(rest, store, emit, op).await,
                UiCommand::Roles(op) => roles::run(rest, store, emit, op).await,
                UiCommand::Social(op) => social::run(rest, store, emit, op).await,
                UiCommand::JumpTo { channel, message } => {
                    images.open.send_replace(Some(channel));
                    threads::jump(rest, store, emit, channel, message).await
                }
                UiCommand::Threads(op) => threads::run(rest, store, emit, op).await,
                UiCommand::Search(op) => threads::search(rest, emit, op).await,
                UiCommand::Media(op) => {
                    let _ = images.media.send(media::Job::Op(op));
                    Ok(())
                }
                // Handled above.
                UiCommand::Shutdown
                | UiCommand::Logout
                | UiCommand::JoinVoice { .. }
                | UiCommand::LeaveVoice
                | UiCommand::SetMute(_)
                | UiCommand::SetDeaf(_)
                | UiCommand::FocusCamera(_)
                | UiCommand::WatchStream(_)
                | UiCommand::StopWatching
                | UiCommand::Share { .. }
                | UiCommand::VideoPanel { .. } => Ok(()),
            }
        };
        let result = beside(work, commands, voice, &mut waiting, emit).await;
        match (result, opening) {
            (Ok(()), _) => {}
            (Err(NetError::Unauthorized), _) => return Exit::LoggedOut { requested: false },
            (Err(NetError::Forbidden), Some(ch)) => {
                lock(store).deny(ch);
                emit(UiUpdate::ChannelDenied(ch));
            }
            (Err(e), _) => {
                if let Some(seq) = sending {
                    emit(UiUpdate::SendFailed { seq });
                }
                emit(UiUpdate::Error(match e {
                    NetError::Files(text) => text.to_owned(),
                    e => format!("{label}: {}", e.reason()),
                }));
            }
        }
    }
}

/// `LoadProfile`: the answer or the reason goes to the editor, never a toast.
async fn load_profile(
    rest: &mut Rest,
    store: &Mutex<Store>,
    emit: Emit<'_>,
) -> Result<(), NetError> {
    let me = lock(store).me().id;
    match rest.call_detailed(&dl_core::profile::get_profile(me)).await {
        Ok(body) => emit(match dl_core::profile::parse_profile(&body) {
            Some(p) => UiUpdate::Profile(Box::new(p)),
            None => UiUpdate::ProfileFailed(
                t!("No se pudo leer tu perfil: la respuesta de Discord no se pudo leer.").into(),
            ),
        }),
        Err(NetError::Unauthorized) => return Err(NetError::Unauthorized),
        Err(e) => emit(UiUpdate::ProfileFailed(tf!(
            "No se pudo leer tu perfil: {}",
            e.reason()
        ))),
    }
    Ok(())
}

/// `SaveProfile`: `/users/@me` first (its answer updates our user in the
/// Store), then `/users/@me/profile`. Stops at the first refusal.
async fn save_profile(
    rest: &mut Rest,
    store: &Mutex<Store>,
    emit: Emit<'_>,
    save: &dl_core::profile::ProfileSave,
) -> Result<(), NetError> {
    let reqs = match dl_core::profile::save_requests(save) {
        Ok(r) => r,
        Err(e) => {
            emit(UiUpdate::ProfileFailed(e.text().into()));
            return Ok(());
        }
    };
    for (i, req) in reqs.iter().enumerate() {
        match rest.call_detailed(req).await {
            Ok(body) => {
                if req.path == "/users/@me" && lock(store).update_me(&body) {
                    emit(UiUpdate::Me);
                }
            }
            Err(NetError::Unauthorized) => return Err(NetError::Unauthorized),
            Err(e) => {
                let part = if i > 0 {
                    t!(" El nombre y las imágenes sí se guardaron.")
                } else {
                    ""
                };
                emit(UiUpdate::ProfileFailed(tf!(
                    "No se pudo guardar el perfil: {}{}",
                    e.reason(),
                    part
                )));
                return Ok(());
            }
        }
    }
    emit(UiUpdate::ProfileSaved);
    Ok(())
}

/// `SetPresence`: op 3 at once (this session), then the settings proto
/// (every session, after restarts). See `dl_core::presence`.
async fn set_presence(
    rest: &mut Rest,
    store: &Mutex<Store>,
    emit: Emit<'_>,
    presence: &PresenceTx,
    status: dl_core::presence::Status,
    custom: Option<dl_core::presence::CustomStatus>,
) -> Result<(), NetError> {
    use dl_core::presence as p;
    let now = now_unix_ms();
    let custom = custom.map(p::CustomStatus::clean).filter(|c| !c.is_empty());
    presence.set(p::presence_update_with(
        status,
        custom.as_ref(),
        now,
        &crate::activity::current(),
    ));
    // Los temporales pertenecen a esta sesión y solo usan el gateway.
    let timed = custom.as_ref().is_some_and(|v| v.expires_at_ms.is_some())
        || (custom.is_none()
            && lock(store)
                .my_custom_status()
                .is_some_and(|v| v.expires_at_ms.is_some()));
    lock(store).set_my_presence(status, custom.clone());
    emit(UiUpdate::Me);
    if timed {
        return Ok(());
    }
    let body = rest.call_detailed(&p::get_settings()).await?;
    let blob = p::settings_blob(&body).ok_or(NetError::BadResponse)?;
    let new = p::with_status(&blob, status, custom.as_ref()).ok_or(NetError::BadResponse)?;
    rest.call_detailed(&p::patch_settings(&new)).await.map(drop)
}

/// Our game and Spotify (see `activity`): op 3 with the current status.
async fn activity_loop(mut rest: Rest, store: &Mutex<Store>, presence: &PresenceTx) {
    use dl_core::presence as p;
    crate::activity::run(
        async |req: Request| {
            rest.call(&req).await.map_err(|e| match e {
                NetError::RateLimited | NetError::Network | NetError::Timeout => {
                    crate::activity::Fail::Later
                }
                NetError::Status(s) if s >= 500 => crate::activity::Fail::Later,
                _ => crate::activity::Fail::Refused,
            })
        },
        || lock(store).me().id,
        |activities| {
            let s = lock(store);
            let status = p::Status::parse(s.my_status()).unwrap_or_default();
            let op =
                p::presence_update_with(status, s.my_custom_status(), now_unix_ms(), activities);
            drop(s);
            presence.set_if_new(op);
        },
    )
    .await;
}

/// Voice commands, which skip the REST queue.
fn as_voice(cmd: UiCommand) -> Result<VoiceEvent, UiCommand> {
    Ok(match cmd {
        UiCommand::JoinVoice { guild, channel } => VoiceEvent::Join { guild, channel },
        UiCommand::LeaveVoice => VoiceEvent::Leave,
        UiCommand::SetMute(mute) => VoiceEvent::Mute(mute),
        UiCommand::SetDeaf(deaf) => VoiceEvent::Deaf(deaf),
        UiCommand::FocusCamera(user) => VoiceEvent::FocusCamera(user),
        UiCommand::WatchStream(user) => VoiceEvent::WatchStream(user),
        UiCommand::StopWatching => VoiceEvent::StopWatching,
        UiCommand::Share {
            target,
            on,
            channel,
        } => VoiceEvent::Share {
            target,
            on,
            channel,
        },
        UiCommand::VideoPanel { w, h } => VoiceEvent::VideoPanel { w, h },
        other => return Err(other),
    })
}

/// Commands held while a REST call runs (E02).
const MAX_WAITING: usize = crate::bridge::COMMAND_CAPACITY;

/// Runs `work` (a REST call) while still taking commands: voice ones go
/// out at once, the rest wait their turn. Past [`MAX_WAITING`] a text
/// fails visibly instead of being held.
async fn beside<T>(
    work: impl std::future::Future<Output = T>,
    commands: &mut mpsc::Receiver<UiCommand>,
    voice: &mpsc::UnboundedSender<VoiceEvent>,
    waiting: &mut std::collections::VecDeque<UiCommand>,
    emit: Emit<'_>,
) -> T {
    tokio::pin!(work);
    loop {
        tokio::select! {
            biased;
            out = &mut work => return out,
            Some(cmd) = commands.recv() => match as_voice(cmd) {
                Ok(event) => {
                    let _ = voice.send(event);
                }
                Err(cmd) if waiting.len() < MAX_WAITING
                    || matches!(cmd, UiCommand::Shutdown | UiCommand::Logout) =>
                {
                    waiting.push_back(cmd);
                }
                Err(cmd) => {
                    if let UiCommand::Send { seq, .. } | UiCommand::SendFiles { seq, .. } = cmd {
                        emit(UiUpdate::SendFailed { seq });
                    }
                    // The profile editor waits for an answer.
                    if matches!(cmd, UiCommand::LoadProfile | UiCommand::SaveProfile(_)) {
                        emit(UiUpdate::ProfileFailed(t!(QUEUE_DROPPED).into()));
                    }
                    // El panel de fijados espera una respuesta.
                    if let UiCommand::LoadPins(channel) = cmd {
                        emit(UiUpdate::Pins { channel, pins: None });
                    }
                    // El diálogo de servidores espera una respuesta.
                    if let UiCommand::Server(op) = &cmd {
                        use crate::bridge::{ServerOp, ServerReply};
                        emit(UiUpdate::Server(match op {
                            ServerOp::Admin { seq, .. } => ServerReply::Admin {
                                seq: *seq,
                                result: Err(t!(QUEUE_DROPPED).into()),
                            },
                            ServerOp::Card(link) => ServerReply::Card {
                                link: link.clone(),
                                card: Err(()),
                            },
                            _ => ServerReply::Failed(t!(QUEUE_DROPPED).into()),
                        }));
                    }
                    // Los de moderación y roles, también.
                    if matches!(cmd, UiCommand::Roles(_)) {
                        emit(UiUpdate::Roles(crate::bridge::RoleReply::Failed(
                            t!(QUEUE_DROPPED).into(),
                        )));
                    }
                    // Amigos, grupos y bandeja.
                    if matches!(cmd, UiCommand::Social(_)) {
                        emit(UiUpdate::Social(crate::bridge::SocialReply::Failed(
                            t!(QUEUE_DROPPED).into(),
                        )));
                    }
                    // Y las listas de hilos y los resultados.
                    if let UiCommand::Threads(op) = &cmd {
                        emit(UiUpdate::Threads(threads::dropped(op)));
                    }
                    if let UiCommand::Search(op) = &cmd {
                        emit(UiUpdate::Search(threads::search_dropped(op)));
                    }
                    // Image loads, typing and read marks are retried or
                    // redone by the UI: dropping them needs no toast (M4).
                    if matches!(
                        cmd,
                        UiCommand::Send { .. }
                            | UiCommand::SendFiles { .. }
                            | UiCommand::Edit { .. }
                            | UiCommand::Delete { .. }
                            | UiCommand::ReactionUsers { .. }
                            | UiCommand::React { .. }
                            // A1 review N9: explicit actions with no retry.
                            | UiCommand::OpenChannel { .. }
                            | UiCommand::JumpTo { .. }
                            | UiCommand::JumpUnread { .. }
                            | UiCommand::LoadOlder(_)
                            | UiCommand::RingCall { .. }
                            | UiCommand::StopRinging { .. }
                            | UiCommand::AckBulk(_)
                            | UiCommand::MuteTarget { .. }
                            | UiCommand::NotifyLevel { .. }
                    ) {
                        emit(UiUpdate::Error(t!(QUEUE_DROPPED).into()));
                    }
                }
            },
        }
    }
}

const QUEUE_DROPPED: &str = "Demasiadas órdenes pendientes; se descartó una.";

const UPLOAD_BUSY: &str = "Ya hay una subida en curso; espera a que termine.";
const UPLOAD_SLOW: &str = "La subida tardó demasiado.";

/// Uploads waiting behind the one in flight.
const UPLOAD_QUEUE: usize = 1;

/// Slowest upload speed still given time to finish: 32 KiB/s (256 kbit/s).
const UPLOAD_MIN_RATE: u64 = 32 * 1024;
const UPLOAD_MAX_WAIT: Duration = Duration::from_secs(6 * 3600);

/// Whole-request limit for an upload of `bytes`: the client's usual 30 s
/// plus one second per 32 KiB, so a slow link still succeeds.
fn upload_timeout(bytes: u64) -> Duration {
    let secs = 30 + bytes / UPLOAD_MIN_RATE;
    Duration::from_secs(secs).min(UPLOAD_MAX_WAIT)
}

/// Files to send, handed from the command loop to the upload loop.
struct Upload {
    channel: u64,
    content: String,
    files: Vec<crate::files::Picked>,
    outside: bool,
    reply_to: Option<u64>,
    seq: u64,
}

/// One upload at a time (others wait in a queue of [`UPLOAD_QUEUE`]),
/// beside the command loop so the rest of the app keeps working.
async fn upload_loop(rest: &mut Rest, emit: Emit<'_>, jobs: &mut mpsc::Receiver<Upload>) -> Exit {
    let mut nonce = 3 << 20;
    while let Some(job) = jobs.recv().await {
        let (to, text, answer) = (job.channel, &*job.content, job.reply_to);
        let result = if job.outside || !crate::files::inline(&job.files) {
            let nonce = next_nonce(&mut nonce);
            let progress = upload::Progress::new(emit, job.seq, &job.files);
            if job.outside {
                upload::outside(rest, to, text, &job.files, answer, nonce, &progress).await
            } else {
                upload::to_discord(rest, to, text, &job.files, answer, nonce, &progress).await
            }
        } else {
            send_files(rest, to, text, job.files, answer).await
        };
        match result {
            Ok(body) => emit(UiUpdate::Sent {
                seq: job.seq,
                message: sent_id(&body),
            }),
            Err(NetError::Unauthorized) => return Exit::LoggedOut { requested: false },
            // Sus archivos vuelven al editor y la interfaz pregunta.
            Err(NetError::TooBig) => {
                emit(UiUpdate::SendFailed { seq: job.seq });
                emit(UiUpdate::UploadTooBig);
            }
            Err(e) => {
                emit(UiUpdate::SendFailed { seq: job.seq });
                emit(UiUpdate::Error(match e {
                    NetError::Files(text) => text.to_owned(),
                    e => tf!("No se pudieron enviar los archivos: {}", e.reason()),
                }));
            }
        }
    }
    std::future::pending().await
}

/// Reads the files off the async loop (after checking their sizes again,
/// so nothing is read past the limits), builds the multipart body and
/// frees the file buffers before the request: only the body stays in
/// memory while it uploads.
async fn send_files(
    rest: &mut Rest,
    channel: u64,
    content: &str,
    files: Vec<crate::files::Picked>,
    reply_to: Option<u64>,
) -> Result<Vec<u8>, NetError> {
    let read = tokio::task::spawn_blocking(move || crate::files::read_all(&files))
        .await
        .map_err(|_| NetError::Files(t!(crate::files::UNREADABLE)))?
        .map_err(NetError::Files)?;
    let mut read = read;
    let hidden = upload::spoilers(&read);
    crate::plugins::filenames(&mut read);
    upload::restore_spoilers(&mut read, &hidden);
    let req = {
        let parts: Vec<(&str, &[u8])> = read
            .iter()
            .map(|(name, bytes)| (name.as_str(), bytes.as_slice()))
            .collect();
        rest::send_message_with_files_reply(channel, content, &parts, reply_to)
    };
    drop(read);
    let bytes = req.as_ref().map_or(0, |r| r.body.len());
    let req = req.map_err(|e| {
        NetError::Files(match e {
            UploadError::FileCount => t!(crate::files::TOO_MANY),
            UploadError::TooLarge => t!(crate::files::TOO_LARGE),
            UploadError::TooLong => t!("El mensaje supera los 2000 caracteres."),
        })
    })?;
    let req = crate::plugins::file_reply(req, reply_to);
    rest.call_multipart(req, upload_timeout(bytes as u64))
        .await
        .map_err(|e| match e {
            NetError::Timeout => NetError::Files(t!(UPLOAD_SLOW)),
            e => e,
        })
}

/// Ring a private call (`ring`) or stop its ringing.
fn call_ring_request(channel: u64, recipients: Option<&[u64]>, ring: bool) -> rest::Request {
    if ring {
        rest::ring(channel, recipients)
    } else {
        rest::stop_ringing(channel, recipients)
    }
}

/// The reaction request, or `None` for a key that is not a valid path
/// segment (nothing is sent).
fn reaction_request(channel: u64, message: u64, emoji: &str, add: bool) -> Option<rest::Request> {
    if add {
        rest::try_add_reaction(channel, message, emoji)
    } else {
        rest::try_remove_reaction(channel, message, emoji)
    }
}

async fn fetch_history(
    rest: &mut Rest,
    store: &Mutex<Store>,
    channel: u64,
    before: Option<u64>,
) -> Result<(), NetError> {
    let epoch = lock(store).epoch();
    let body = rest.call(&rest::get_messages(channel, before)).await?;
    let me = lock(store).me().id;
    let msgs = store::parse_messages(&body, me).map_err(|_| NetError::BadResponse)?;
    let mut s = lock(store);
    // A READY in between started a new session: this page is stale.
    if s.epoch() == epoch && s.channel_visible(channel) {
        s.insert_history(channel, msgs);
    }
    Ok(())
}

/// «Marcar como leído» de varios canales, en trozos de 100. Cada canal
/// queda leído solo si Discord aceptó su trozo.
async fn ack_bulk(
    rest: &mut Rest,
    store: &Mutex<Store>,
    emit: Emit<'_>,
    list: &[(u64, u64)],
) -> Result<(), NetError> {
    let mut result = Ok(());
    for chunk in list.chunks(dl_core::channel_ops::MAX_ACK_BULK) {
        let r = rest
            .call(&dl_core::channel_ops::ack_bulk(chunk))
            .await
            .map(drop);
        for &(channel, message) in chunk {
            acked(store, emit, channel, message, r.is_ok());
        }
        if let Err(e) = r {
            result = Err(e);
        }
    }
    result
}

/// Cambia el silencio o los avisos y aplica la respuesta (los ajustes
/// completos del servidor) al Store, sin esperar al USER_GUILD_SETTINGS_UPDATE.
async fn guild_settings(
    rest: &mut Rest,
    store: &Mutex<Store>,
    emit: Emit<'_>,
    guild: Option<u64>,
    req: &dl_core::rest::Request,
) -> Result<(), NetError> {
    let body = rest.call(req).await?;
    let applied = serde_json::from_slice::<Box<RawValue>>(&body)
        .ok()
        .map(|raw| lock(store).apply_dispatch("USER_GUILD_SETTINGS_UPDATE", &raw));
    if matches!(applied, Some(Ok(_))) {
        emit(UiUpdate::Guilds);
        emit(UiUpdate::Channels(guild.unwrap_or(0)));
    }
    Ok(())
}

/// Applies the result of a read ack: the channel is read only once Discord
/// accepted it; otherwise its slot is freed for a later try.
fn acked(store: &Mutex<Store>, emit: Emit<'_>, channel: u64, message: u64, ok: bool) {
    let owner = {
        let mut s = lock(store);
        if !ok {
            s.ack_failed(channel);
            return;
        }
        s.mark_read(channel, message);
        s.channel_owner(channel)
    };
    if let Some(owner) = owner {
        emit(UiUpdate::Channels(owner));
    }
}

async fn open_channel(
    rest: &mut Rest,
    store: &Mutex<Store>,
    emit: Emit<'_>,
    channel: u64,
) -> Result<(), NetError> {
    let (opened, epoch) = {
        let mut s = lock(store);
        (s.open_channel(channel), s.epoch())
    };
    if opened == OpenResult::NeedsHistory {
        fetch_history(rest, store, channel, None).await?;
    }
    // A channel with no messages (a new server's #general): this is its
    // beginning, not a page still loading.
    let empty = {
        let s = lock(store);
        s.epoch() == epoch && s.channel_visible(channel) && s.messages_snapshot(channel).is_empty()
    };
    // I11: no read ack here. The UI acks once the rows are on screen in
    // the focused window (`Store::plan_ack_visible`), so a channel left or
    // hidden while its history loaded stays unread.
    emit(UiUpdate::Messages(channel));
    if empty {
        emit(UiUpdate::OlderLoaded {
            channel,
            start: true,
        });
    }
    Ok(())
}

/// Merges a REST reply (sent or edited message) into the cache, unless a
/// READY replaced the session meanwhile (I14).
fn reconciled(
    store: &Mutex<Store>,
    emit: Emit<'_>,
    epoch: u64,
    channel: u64,
    edited: Option<u64>,
    body: &[u8],
) {
    let change = {
        let mut s = lock(store);
        if s.epoch() != epoch {
            return;
        }
        s.reconcile_message(channel, edited, body).ok().flatten()
    };
    if change.is_some() {
        emit(UiUpdate::Messages(channel));
    }
}

/// The page after the newest cached message, when the window slid back
/// (feature 7).
async fn load_newer(
    rest: &mut Rest,
    store: &Mutex<Store>,
    emit: Emit<'_>,
    channel: u64,
) -> Result<(), NetError> {
    let (newest, epoch, gap) = {
        let s = lock(store);
        (
            s.messages(channel).last().map(|m| m.id),
            s.epoch(),
            s.gap(channel),
        )
    };
    let (Some(newest), Some(until)) = (newest, gap) else {
        return Ok(());
    };
    let body = rest
        .call(&rest::get_messages_after(channel, newest))
        .await?;
    let me = lock(store).me().id;
    let newer = store::parse_messages(&body, me).map_err(|_| NetError::BadResponse)?;
    let added = {
        let mut s = lock(store);
        if s.epoch() != epoch {
            0
        } else if newer.is_empty() {
            // Lo que faltaba se borró: ya no hay nada más reciente.
            s.close_gap(channel, newest, until);
            0
        } else if s.channel_visible(channel) {
            s.insert_after(channel, newest, newer)
        } else {
            0
        }
    };
    if added > 0 {
        emit(UiUpdate::Messages(channel));
    }
    Ok(())
}

async fn load_older(
    rest: &mut Rest,
    store: &Mutex<Store>,
    emit: Emit<'_>,
    channel: u64,
) -> Result<bool, NetError> {
    let (oldest, epoch) = {
        let s = lock(store);
        (s.messages(channel).first().map(|m| m.id), s.epoch())
    };
    let Some(oldest) = oldest else {
        return Ok(false);
    };
    let body = rest
        .call(&rest::get_messages(channel, Some(oldest)))
        .await?;
    let me = lock(store).me().id;
    let older = store::parse_messages(&body, me).map_err(|_| NetError::BadResponse)?;
    // Discord sends pages of 50: a shorter one is the beginning.
    let start = older.len() < HISTORY_PAGE;
    let added = {
        let mut s = lock(store);
        if s.epoch() == epoch && s.channel_visible(channel) {
            s.insert_before(channel, oldest, older)
        } else {
            0
        }
    };
    if added > 0 {
        emit(UiUpdate::Messages(channel));
    }
    Ok(start)
}

/// Messages Discord sends per history page.
const HISTORY_PAGE: usize = 50;

#[cfg(test)]
mod tests {
    use super::*;

    const READY: &str = include_str!("../../core/tests/fixtures/ready_min.json");

    #[test]
    fn large_frame_is_held_until_the_buffer_moves_on() {
        let buffer = Bytes::from(vec![0u8; OldBuffer::LARGE + 100]);
        let mut old = OldBuffer::default();
        old.after(Bytes::from(vec![0u8; 10]));
        assert!(old.0.is_none());
        old.after(buffer.slice(..OldBuffer::LARGE));
        // Frames read into what was left of that buffer.
        old.after(buffer.slice(OldBuffer::LARGE..OldBuffer::LARGE + 50));
        old.after(buffer.slice(OldBuffer::LARGE + 50..));
        assert!(old.0.is_some());
        // Far away, so that the allocator cannot put it right behind.
        let other = Bytes::from(vec![0u8; 4 * OldBuffer::LARGE]).slice(3 * OldBuffer::LARGE..);
        old.after(other.slice(..20));
        assert!(old.0.is_none());
    }

    #[test]
    fn premium_type_of_ready() {
        let raw = |s: &str| RawValue::from_string(s.to_owned()).unwrap();
        let nitro = raw(r#"{"v":9,"user":{"id":"1","premium_type":2},"guilds":[]}"#);
        assert_eq!(premium_type(&nitro), 2);
        assert_eq!(premium_type(&raw(r#"{"user":{"id":"1"}}"#)), 0);
        assert_eq!(premium_type(&raw(r#"{"user":{"premium_type":null}}"#)), 0);
        assert_eq!(premium_type(&raw(r#"{"guilds":[]}"#)), 0);
    }

    /// Item 2: a voice member without a profile goes out as op 8 on the
    /// gateway tick; the chunk that answers it redraws the guild.
    #[test]
    fn voice_member_without_profile_sends_op8() {
        let store = Mutex::new(Store::new());
        let ready = serde_json::json!({
            "user": {"id": "1", "username": "me"}, "session_id": "s",
            "resume_gateway_url": "wss://x.invalid",
            "guilds": [{"id": "9", "name": "G", "channels": [{"id": "6", "type": 2, "name": "voz"}],
                "voice_states": [{"user_id": "3", "channel_id": "6", "session_id": "x"}]}]
        });
        lock(&store)
            .apply_ready(&serde_json::value::to_raw_value(&ready).unwrap())
            .unwrap();
        let now = std::time::Instant::now();
        let mut batches = MemberRequests::default();
        let sent = batches.tick(&store, now);
        let [Action::Send(op)] = &sent[..] else {
            panic!("{sent:?}");
        };
        let op: serde_json::Value = serde_json::from_str(op).unwrap();
        assert_eq!(op["op"], 8);
        assert_eq!(op["d"]["guild_id"], "9");
        assert_eq!(op["d"]["user_ids"], serde_json::json!(["3"]));
        // Already asked: nothing on the next tick.
        assert!(batches.tick(&store, now + MEMBER_REQUESTS_EVERY).is_empty());
        let chunk = serde_json::json!({
            "guild_id": "9", "chunk_index": 0, "chunk_count": 1, "not_found": [],
            "members": [{"nick": "Bea", "user": {"id": "3", "username": "bea"}}]
        });
        let change = lock(&store)
            .apply_dispatch(
                "GUILD_MEMBERS_CHUNK",
                &serde_json::value::to_raw_value(&chunk).unwrap(),
            )
            .unwrap();
        assert_eq!(change, Some(Change::Channels(9)));
        assert_eq!(
            lock(&store).user_display(9, 3).map(|(name, _)| name),
            Some("Bea".into())
        );
    }

    /// N1: 40 guilds with members lacking a profile never burst op 8s:
    /// one per tick from a bounded backlog.
    #[test]
    fn op8_at_most_one_per_tick() {
        let store = Mutex::new(Store::new());
        let guilds: Vec<_> = (0..40u64)
            .map(|i| {
                serde_json::json!({"id": (100 + i).to_string(), "name": "G",
                    "channels": [{"id": (1000 + i).to_string(), "type": 2, "name": "voz"}],
                    "voice_states": [{"user_id": (5000 + i).to_string(),
                        "channel_id": (1000 + i).to_string(), "session_id": "x"}]})
            })
            .collect();
        let ready = serde_json::json!({
            "user": {"id": "1", "username": "me"}, "session_id": "s",
            "resume_gateway_url": "wss://x.invalid", "guilds": guilds
        });
        lock(&store)
            .apply_ready(&serde_json::value::to_raw_value(&ready).unwrap())
            .unwrap();
        let mut batches = MemberRequests::default();
        let t0 = std::time::Instant::now();
        let mut guilds_asked = Vec::new();
        for n in 0..40u32 {
            let sent = batches.tick(&store, t0 + MEMBER_REQUESTS_EVERY * n);
            assert!(sent.len() <= 1, "tick {n}: {} op 8", sent.len());
            for action in sent {
                let Action::Send(op) = action else { panic!() };
                let op: serde_json::Value = serde_json::from_str(&op).unwrap();
                guilds_asked.push(op["d"]["guild_id"].as_str().unwrap().to_owned());
            }
        }
        // All 40 in turn, none lost, none twice.
        assert_eq!(guilds_asked.len(), 40);
        guilds_asked.sort();
        guilds_asked.dedup();
        assert_eq!(guilds_asked.len(), 40);
    }

    /// M7: a new READY drops the Go Live ops queued while disconnected;
    /// RESUMED keeps them.
    #[test]
    fn ready_drops_stale_stream_ops() {
        let store = Mutex::new(Store::new());
        let shared = voice::Shared::default();
        let (voice_tx, _voice_rx) = mpsc::unbounded_channel();
        let (_gw_tx, mut gw_rx) = watch::channel(None);
        let (stream_tx, mut stream_rx) = mpsc::channel(voice::STREAM_OPS);
        let mut link = Link {
            media: media::channel().0,
            search: Searching::default(),
            voice: voice_tx,
            shared: &shared,
            outgoing: &mut gw_rx,
            stream_ops: &mut stream_rx,
            ready: false,
            readies: 0,
            guilds: Vec::new(),
        };
        let mut session = Session::borrowed("t");
        let emit = |_: UiUpdate| {};
        let frame = |t: &str, d: &str| format!(r#"{{"op":0,"s":1,"t":"{t}","d":{d}}}"#);
        stream_tx.try_send((0, "op 20".into())).unwrap();
        on_payload(
            frame("RESUMED", "{}").as_bytes(),
            &mut session,
            &store,
            &emit,
            &mut None,
            &mut link,
        );
        assert!(link.ready);
        assert_eq!(
            link.stream_ops.try_recv().ok().map(|(_, op)| op).as_deref(),
            Some("op 20")
        );
        stream_tx.try_send((0, "op 19".into())).unwrap();
        on_payload(
            frame("READY", READY).as_bytes(),
            &mut session,
            &store,
            &emit,
            &mut None,
            &mut link,
        );
        assert!(link.stream_ops.try_recv().is_err());
        // E14: the gateway counts one READY now; an op made before it (0)
        // is stale even if it reaches the channel later.
        assert_eq!(link.readies, 1);
    }

    /// Review I1: an unreadable READY must not count, or the gateway and
    /// the voice loop stay one apart and every later Go Live op is dropped.
    #[test]
    fn unreadable_ready_keeps_counts_in_step() {
        let store = Mutex::new(Store::new());
        let shared = voice::Shared::default();
        let (voice_tx, mut voice_rx) = mpsc::unbounded_channel();
        let (_gw_tx, mut gw_rx) = watch::channel(None);
        let (_stream_tx, mut stream_rx) = mpsc::channel(voice::STREAM_OPS);
        let mut link = Link {
            media: media::channel().0,
            search: Searching::default(),
            voice: voice_tx,
            shared: &shared,
            outgoing: &mut gw_rx,
            stream_ops: &mut stream_rx,
            ready: false,
            readies: 0,
            guilds: Vec::new(),
        };
        let mut session = Session::borrowed("t");
        let emit = |_: UiUpdate| {};
        let frame = |t: &str, d: &str| format!(r#"{{"op":0,"s":1,"t":"{t}","d":{d}}}"#);
        for d in [r#"{"bogus":1}"#, READY] {
            on_payload(
                frame("READY", d).as_bytes(),
                &mut session,
                &store,
                &emit,
                &mut None,
                &mut link,
            );
        }
        // Only the good READY counts, and the voice loop hears the same number.
        assert_eq!(link.readies, 1);
        let mut generations = Vec::new();
        while let Ok(event) = voice_rx.try_recv() {
            if let voice::VoiceEvent::GatewayReady { generation, .. } = event {
                generations.push(generation);
            }
        }
        assert_eq!(generations, [1]);
    }

    /// Review M4: with the queue full, dropping an image load, a typing
    /// notice or a read mark is silent; a lost text still says so.
    #[tokio::test]
    async fn full_queue_drops_harmless_commands_quietly() {
        let (tx, mut rx) = mpsc::channel(8);
        let (voice_tx, _voice_rx) = mpsc::unbounded_channel();
        let mut waiting: std::collections::VecDeque<UiCommand> =
            std::iter::repeat_n(UiCommand::Typing(1), MAX_WAITING).collect();
        tx.try_send(UiCommand::Typing(2)).unwrap();
        tx.try_send(UiCommand::MarkRead {
            channel: 2,
            message: 3,
        })
        .unwrap();
        tx.try_send(UiCommand::LoadImage {
            key: crate::bridge::ImageKey::Emoji(1, 32),
            url: "https://cdn.discordapp.com/a.png".into(),
            w: 32,
            h: 32,
        })
        .unwrap();
        let updates = std::cell::RefCell::new(Vec::new());
        let emit = |u: UiUpdate| updates.borrow_mut().push(u);
        beside(
            tokio::time::sleep(Duration::from_millis(50)),
            &mut rx,
            &voice_tx,
            &mut waiting,
            &emit,
        )
        .await;
        assert!(updates.borrow().is_empty(), "{:?}", updates.borrow());
        tx.try_send(UiCommand::Send {
            channel: 2,
            content: "hola".into(),
            reply_to: None,
            seq: 9,
        })
        .unwrap();
        beside(
            tokio::time::sleep(Duration::from_millis(50)),
            &mut rx,
            &voice_tx,
            &mut waiting,
            &emit,
        )
        .await;
        let updates = updates.into_inner();
        assert!(
            updates.contains(&UiUpdate::SendFailed { seq: 9 }),
            "{updates:?}"
        );
        assert!(updates.iter().any(|u| matches!(u, UiUpdate::Error(_))));
    }

    /// A1 review N9: dropping a channel the user opened is not silent.
    #[tokio::test]
    async fn full_queue_reports_a_dropped_open() {
        let (tx, mut rx) = mpsc::channel(8);
        let (voice_tx, _voice_rx) = mpsc::unbounded_channel();
        let mut waiting: std::collections::VecDeque<UiCommand> =
            std::iter::repeat_n(UiCommand::Typing(1), MAX_WAITING).collect();
        tx.try_send(UiCommand::OpenChannel { channel: 2 }).unwrap();
        let updates = std::cell::RefCell::new(Vec::new());
        let emit = |u: UiUpdate| updates.borrow_mut().push(u);
        beside(
            tokio::time::sleep(Duration::from_millis(50)),
            &mut rx,
            &voice_tx,
            &mut waiting,
            &emit,
        )
        .await;
        let updates = updates.into_inner();
        assert!(
            updates.iter().any(|u| matches!(u, UiUpdate::Error(_))),
            "{updates:?}"
        );
    }

    fn wish_list(stop: &StopHandle) -> Vec<UiCommand> {
        stop.1
            .wishes
            .lock()
            .unwrap()
            .list
            .iter()
            .map(|w| w.cmd.clone())
            .collect()
    }

    /// A1 review N1: a hang-up is a barrier. «Leave → unmute → join B»
    /// keeps all three in order, so the unmute never reaches call A.
    #[test]
    fn leave_is_a_barrier_for_later_wishes() {
        let stop = StopHandle::new();
        let join_b = UiCommand::JoinVoice {
            guild: Some(1),
            channel: 3,
        };
        for cmd in [
            UiCommand::LeaveVoice,
            UiCommand::SetMute(false),
            join_b.clone(),
        ] {
            assert_eq!(stop.voice(cmd).ok(), Some(Routed::Sent));
        }
        assert_eq!(
            wish_list(&stop),
            [UiCommand::LeaveVoice, UiCommand::SetMute(false), join_b]
        );
    }

    /// A1 review N2: a stop followed by a start of the same source keeps
    /// both, so the old capture ends before a new one is asked for.
    #[test]
    fn stop_then_start_keeps_both() {
        use crate::bridge::ShareTarget;
        let stop = StopHandle::new();
        let screen = |on| UiCommand::Share {
            target: ShareTarget::Screen,
            on,
            channel: None,
        };
        stop.voice(screen(false)).unwrap();
        stop.voice(screen(true)).unwrap();
        // Panel sizes in a row are only a size: the last one is enough.
        stop.voice(UiCommand::VideoPanel { w: 1, h: 1 }).unwrap();
        stop.voice(UiCommand::VideoPanel { w: 2, h: 2 }).unwrap();
        assert_eq!(
            wish_list(&stop),
            [
                screen(false),
                screen(true),
                UiCommand::VideoPanel { w: 2, h: 2 }
            ]
        );
    }

    /// The list is bounded; past the bound only stops still go in.
    #[test]
    fn full_wish_list_still_takes_stops() {
        let stop = StopHandle::new();
        for i in 0..MAX_WISHES {
            stop.voice(UiCommand::SetDeaf(i % 2 == 0)).unwrap();
        }
        let camera_on = UiCommand::Share {
            target: crate::bridge::ShareTarget::Camera,
            on: true,
            channel: None,
        };
        assert_eq!(stop.voice(camera_on).ok(), Some(Routed::Full));
        assert_eq!(stop.voice(UiCommand::LeaveVoice).ok(), Some(Routed::Sent));
        assert_eq!(
            stop.voice(UiCommand::SetMute(true)).ok(),
            Some(Routed::Sent)
        );
        assert!(stop.voice(UiCommand::Typing(1)).is_err());
    }

    /// A2-08: a burst of different stops (each hide sends three) on a
    /// full list stays bounded: per resource only the last desired state
    /// is kept, and it is still the last word for that resource.
    #[test]
    fn stop_burst_on_full_list_stays_bounded() {
        let stop = StopHandle::new();
        for i in 0..MAX_WISHES {
            stop.voice(UiCommand::SetDeaf(i % 2 == 0)).unwrap();
        }
        let off = |target| UiCommand::Share {
            target,
            on: false,
            channel: None,
        };
        for _ in 0..200 {
            for cmd in [
                off(crate::bridge::ShareTarget::Camera),
                off(crate::bridge::ShareTarget::Screen),
                UiCommand::FocusCamera(None),
            ] {
                assert_eq!(stop.voice(cmd).ok(), Some(Routed::Sent));
            }
        }
        let list = wish_list(&stop);
        assert!(list.len() <= MAX_WISHES + 8, "{}", list.len());
        assert_eq!(
            list[list.len() - 3..],
            [
                off(crate::bridge::ShareTarget::Camera),
                off(crate::bridge::ShareTarget::Screen),
                UiCommand::FocusCamera(None),
            ]
        );
        // The deaf wishes before them are still delivered in order.
        assert_eq!(list[0], UiCommand::SetDeaf(true));
    }

    /// A1 review N7: once the network thread has ended, voice wishes are
    /// not taken: the UI hears «closed» and can undo its join.
    #[test]
    fn closed_network_refuses_voice() {
        let stop = StopHandle::new();
        let (tx, rx) = mpsc::channel(4);
        drop(rx);
        stop.close();
        assert_eq!(route(&stop, &tx, UiCommand::LeaveVoice), Routed::Closed);
    }

    /// Final review C1: with the command queue full or not, voice wishes
    /// reach the voice loop in the order the user made them, and a later
    /// stop is never undone by an earlier start.
    #[tokio::test]
    async fn voice_wishes_keep_order_with_queue_full_or_free() {
        use crate::bridge::ShareTarget;
        let cam = |on| UiCommand::Share {
            target: ShareTarget::Camera,
            on,
            channel: None,
        };
        for full in [false, true] {
            let stop = StopHandle::new();
            let (tx, mut rx) = mpsc::channel(1);
            if full {
                tx.try_send(UiCommand::Typing(1)).unwrap();
            }
            // Unmute with a free slot, then mute; camera on, then off;
            // join, then hang up.
            for cmd in [
                UiCommand::SetMute(false),
                UiCommand::SetMute(true),
                cam(true),
                cam(false),
                UiCommand::JoinVoice {
                    guild: Some(1),
                    channel: 2,
                },
                UiCommand::LeaveVoice,
            ] {
                assert_eq!(route(&stop, &tx, cmd), Routed::Sent);
            }
            // No voice command took the other road.
            while let Ok(cmd) = rx.try_recv() {
                assert_eq!(cmd, UiCommand::Typing(1));
            }
            let (voice, mut events) = mpsc::unbounded_channel();
            let _ =
                tokio::time::timeout(Duration::from_millis(50), urgent_voice(&stop, &voice)).await;
            let mut got = Vec::new();
            while let Ok(event) = events.try_recv() {
                got.push(format!("{event:?}"));
            }
            // In order; the camera wishes belonged to an earlier call.
            assert_eq!(
                got,
                ["Mute(false)", "Mute(true)", "Join(Some(1), 2)", "Leave"],
                "full={full}"
            );
            // A text still goes to the queue, or reports a full one.
            assert_eq!(route(&stop, &tx, UiCommand::Typing(3)), Routed::Sent);
            assert_eq!(route(&stop, &tx, UiCommand::Typing(4)), Routed::Full);
        }
    }

    #[test]
    fn call_and_decline_ring_requests() {
        // «Llamar»: rings everybody else in the DM.
        let ring = call_ring_request(7, None, true);
        assert_eq!(ring.path, "/channels/7/call/ring");
        assert_eq!(ring.body.as_deref(), Some(r#"{"recipients":null}"#));
        // «Rechazar»: stops the ring for us only.
        let stop = call_ring_request(7, Some(&[1]), false);
        assert_eq!(stop.path, "/channels/7/call/stop-ringing");
        assert_eq!(stop.body.as_deref(), Some(r#"{"recipients":["1"]}"#));
    }

    #[test]
    fn invalid_reaction_sends_nothing() {
        for add in [true, false] {
            for bad in ["", "cave:0123", "cave:abc", "cave:+5"] {
                assert!(reaction_request(1, 2, bad, add).is_none(), "{bad}");
            }
            let ok = reaction_request(1, 2, "🔥", add).unwrap();
            assert!(!ok.path.is_empty());
        }
    }

    /// A request without a path fails before any connection is made.
    #[test]
    fn empty_path_never_requested() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut rest = Rest::new(&base, &Token::new("t")).unwrap();
        let mut req = rest::typing(1);
        req.path.clear();
        let result = rt.block_on(rest.call(&req));
        assert!(matches!(result, Err(NetError::BadRequest)));
        assert!(listener.accept().is_err(), "no connection expected");
    }

    /// CALL_CREATE ringing for us reaches the UI as IncomingCall; once it
    /// stops ringing for us (answered, declined, deleted) as CallStopped.
    #[test]
    fn call_ring_and_stop_reach_ui() {
        let store = Store::new();
        let shared = voice::Shared::default();
        let data = RawValue::from_string("{}".to_owned()).unwrap();
        let rings = Change::Call {
            channel: 4,
            rings: true,
            caller: Some(2),
        };
        assert_eq!(
            to_updates(rings, &data, &store, &shared),
            vec![UiUpdate::IncomingCall {
                channel: 4,
                from: Some(2)
            }]
        );
        let stops = Change::Call {
            channel: 4,
            rings: false,
            caller: None,
        };
        assert_eq!(
            to_updates(stops, &data, &store, &shared),
            vec![UiUpdate::CallStopped(4)]
        );
    }

    fn ready_store() -> Store {
        let mut s = Store::new();
        let raw = RawValue::from_string(READY.to_owned()).expect("fixture");
        s.apply_ready(&raw).expect("ready");
        s
    }

    fn create(
        guild: Option<&str>,
        channel: &str,
        author: &str,
        content: &str,
        mention: bool,
    ) -> Box<RawValue> {
        let v = serde_json::json!({
            "id": "900000000000000099",
            "guild_id": guild,
            "channel_id": channel,
            "author": { "id": author, "username": "ana_x", "global_name": "Ana" },
            "content": content,
            "mention_everyone": false,
            "mentions": if mention { serde_json::json!([{ "id": "100000000000000001" }]) } else { serde_json::json!([]) },
        });
        RawValue::from_string(v.to_string()).expect("json")
    }

    /// Applies the MESSAGE_CREATE like `dispatch` and returns its balloon.
    fn notification(data: &RawValue, s: &mut Store) -> Option<UiUpdate> {
        s.apply_dispatch("MESSAGE_CREATE", data).expect("message");
        let (m, _) = s.take_incoming()?;
        notify_candidate(m, s).map(Candidate::into_update)
    }

    #[test]
    fn notification_title_and_cut_body() {
        let mut s = ready_store();
        let long = format!("{}||secreto||", "a".repeat(300));
        let data = create(
            Some("200000000000000001"),
            "300000000000000001",
            "100000000000000003",
            &long,
            true,
        );
        let Some(UiUpdate::Notify {
            channel,
            guild,
            author,
            title,
            body,
            ..
        }) = notification(&data, &mut s)
        else {
            panic!("expected a notification");
        };
        assert_eq!(channel, 300_000_000_000_000_001);
        assert_eq!(guild, Some(200_000_000_000_000_001));
        assert_eq!(author, 100_000_000_000_000_003);
        assert_eq!(title, "Ana · Alpha Den › #general");
        assert_eq!(body.chars().count(), 120);
        assert!(body.ends_with('…'));
        // Spoilers never reach a balloon.
        let data = create(
            Some("200000000000000001"),
            "300000000000000001",
            "100000000000000003",
            "fin: ||muere||\n\u{202e}x",
            true,
        );
        let Some(UiUpdate::Notify { body, .. }) = notification(&data, &mut s) else {
            panic!("expected a notification");
        };
        assert_eq!(body, "fin: [spoiler] \u{FFFD}x");
    }

    #[test]
    fn notification_follows_should_notify() {
        let mut s = ready_store();
        let guild = Some("200000000000000001");
        // Guild message without a mention: no.
        let d = create(
            guild,
            "300000000000000001",
            "100000000000000003",
            "x",
            false,
        );
        assert!(notification(&d, &mut s).is_none());
        // Muted channel override (rules): only mentions, as `should_notify`.
        let d = create(
            guild,
            "300000000000000002",
            "100000000000000003",
            "x",
            false,
        );
        assert!(notification(&d, &mut s).is_none());
        let d = create(guild, "300000000000000002", "100000000000000003", "x", true);
        assert!(notification(&d, &mut s).is_some());
        // Our own message: no.
        let d = create(guild, "300000000000000001", "100000000000000001", "x", true);
        assert!(notification(&d, &mut s).is_none());
        // DM without mention: yes, titled with the author only.
        let d = create(None, "400000000000000001", "100000000000000002", "", false);
        let Some(UiUpdate::Notify { title, body, .. }) = notification(&d, &mut s) else {
            panic!("DM should notify");
        };
        assert_eq!(title, "Ana · Mensaje directo");
        assert_eq!(body, "(archivo adjunto)");
        // Unknown channel: no.
        let d = create(None, "400000000000000077", "100000000000000002", "x", true);
        assert!(notification(&d, &mut s).is_none());
        // A payload claiming no guild for a guild channel still uses the
        // guild's rules (from the Store, not the payload).
        let d = create(None, "300000000000000001", "100000000000000003", "x", false);
        assert!(notification(&d, &mut s).is_none());
    }

    #[test]
    fn hidden_channel_or_unreadable_settings_never_notify() {
        let mut s = ready_store();
        s.deny(400_000_000_000_000_001);
        let d = create(None, "400000000000000001", "100000000000000002", "x", true);
        assert!(notification(&d, &mut s).is_none());
        let mut s = Store::new();
        let mut ready: serde_json::Value = serde_json::from_str(READY).unwrap();
        ready["user_guild_settings"] = serde_json::json!("oops");
        s.apply_ready(&RawValue::from_string(ready.to_string()).unwrap())
            .unwrap();
        let d = create(None, "400000000000000001", "100000000000000002", "x", true);
        assert!(notification(&d, &mut s).is_none());
    }

    #[test]
    fn nonce_is_unique_and_recent() {
        let mut c = 0;
        let a = next_nonce(&mut c);
        let b = next_nonce(&mut c);
        assert_ne!(a, b);
        assert!(a >> 22 > 0);
    }

    #[test]
    fn resume_target_keeps_query() {
        assert_eq!(
            resume_target("wss://gateway-us-east1-b.discord.gg/"),
            format!("wss://gateway-us-east1-b.discord.gg{GATEWAY_QUERY}")
        );
    }

    #[test]
    fn jitter_is_below_interval() {
        let d = Duration::from_millis(45_000);
        assert!(jitter(d) < d);
    }

    #[test]
    fn sent_id_reads_message_id() {
        assert_eq!(sent_id(br#"{"id":"123","content":"x"}"#), Some(123));
        assert_eq!(sent_id(b"{}"), None);
        assert_eq!(sent_id(b"not json"), None);
    }

    #[test]
    fn rate_headers_parse() {
        let mut h = HeaderMap::new();
        h.insert("x-ratelimit-remaining", HeaderValue::from_static("4"));
        h.insert("x-ratelimit-reset-after", HeaderValue::from_static("1.25"));
        h.insert("x-ratelimit-bucket", HeaderValue::from_static("abc"));
        let r = rate_headers(&h);
        assert_eq!(r.remaining, Some(4));
        assert_eq!(r.reset_after, Some(1.25));
        assert_eq!(r.bucket.as_deref(), Some("abc"));
    }

    #[test]
    fn error_texts_are_spanish_and_clean() {
        for e in [
            NetError::Network,
            NetError::Status(500),
            NetError::Invalid(RestError::TooLong),
        ] {
            let t = e.reason();
            assert!(!t.is_empty());
            assert!(!t.contains("Authorization"));
        }
    }

    /// Fake REST server for one request: returns its head and body, and
    /// answers with a created message.
    fn one_request() -> (String, std::sync::mpsc::Receiver<(String, Vec<u8>)>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let Ok((mut s, _)) = listener.accept() else {
                return;
            };
            let mut data = Vec::new();
            let mut buf = [0u8; 64 * 1024];
            let head_end = loop {
                if let Some(i) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                    break i + 4;
                }
                let n = s.read(&mut buf).unwrap();
                assert!(n > 0, "closed before the headers");
                data.extend_from_slice(&buf[..n]);
            };
            let head = String::from_utf8_lossy(&data[..head_end]).to_ascii_lowercase();
            let len: usize = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .map_or(0, |v| v.trim().parse().unwrap());
            while data.len() < head_end + len {
                let n = s.read(&mut buf).unwrap();
                assert!(n > 0, "closed before the body");
                data.extend_from_slice(&buf[..n]);
            }
            let body = r#"{"id":"123"}"#;
            let _ = write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = tx.send((head, data[head_end..].to_vec()));
        });
        (base, rx)
    }

    /// Runs the command and upload loops on `cmds` against `base` until
    /// `want` updates reached the UI (or 20 s pass).
    fn run_net(base: &str, cmds: Vec<UiCommand>, want: usize) -> Vec<UiUpdate> {
        run_while(base, cmds, |u| u.len() < want)
    }

    /// Until the first update that `last` accepts.
    fn run_until(
        base: &str,
        cmds: Vec<UiCommand>,
        last: impl Fn(&UiUpdate) -> bool,
    ) -> Vec<UiUpdate> {
        run_while(base, cmds, |u| !u.iter().any(&last))
    }

    fn run_while(
        base: &str,
        cmds: Vec<UiCommand>,
        more: impl Fn(&[UiUpdate]) -> bool,
    ) -> Vec<UiUpdate> {
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut rest = Rest::new(base, &Token::new("t")).unwrap();
        let mut upload_rest = rest.sibling();
        let store = Mutex::new(Store::new());
        let updates = std::cell::RefCell::new(Vec::new());
        let emit = |u: UiUpdate| updates.borrow_mut().push(u);
        let (tx, mut rx) = mpsc::channel(crate::bridge::COMMAND_CAPACITY);
        for cmd in cmds {
            tx.try_send(cmd).unwrap();
        }
        let (jobs, _jobs) = mpsc::channel(1);
        let mut images = Images {
            media: media::channel().0,
            jobs,
            open: watch::channel(None).0,
        };
        let (voice, _voice) = mpsc::unbounded_channel();
        let (uploads, mut upload_rx) = mpsc::channel(UPLOAD_QUEUE);
        let stop = StopHandle::new();
        rt.block_on(async {
            let enough = async {
                while more(&updates.borrow()) {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            let _ = tokio::time::timeout(Duration::from_secs(20), async {
                let search = SearchTx::default();
                tokio::select! {
                    _ = command_loop(&mut rest, &store, &emit, &mut rx, &mut images, &voice, &uploads, &stop, &search) => {}
                    _ = upload_loop(&mut upload_rest, &emit, &mut upload_rx) => {}
                    () = enough => {}
                }
            })
            .await;
        });
        drop(tx);
        updates.into_inner()
    }

    /// Files of these sizes (sparse: nothing is written) in a fresh folder.
    fn temp_files(tag: &str, sizes: &[u64]) -> Vec<crate::files::Picked> {
        let dir = std::env::temp_dir().join(format!("dl-net-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        sizes
            .iter()
            .enumerate()
            .map(|(i, &size)| {
                let path = dir.join(format!("f{i}.bin"));
                std::fs::File::create(&path).unwrap().set_len(size).unwrap();
                crate::files::Picked {
                    path,
                    name: format!("f{i}.bin"),
                    size,
                    thumb: None,
                }
            })
            .collect()
    }

    fn send_files(files: Vec<crate::files::Picked>) -> UiCommand {
        UiCommand::SendFiles {
            channel: 7,
            content: "mira".into(),
            files,
            outside: false,
            reply_to: None,
            seq: 3,
        }
    }

    /// Requests seen by [`scripted_server`] and the most it served at once.
    #[derive(Default)]
    struct Served {
        requests: std::sync::atomic::AtomicUsize,
        active: std::sync::atomic::AtomicUsize,
        most: std::sync::atomic::AtomicUsize,
    }

    /// Fake API answering every request with `answer(head)` (status line
    /// and extra headers, body) after `hold`, one thread per connection.
    fn scripted_server(
        hold: Duration,
        answer: fn(&str) -> (&'static str, String),
    ) -> (String, Arc<Served>) {
        use std::io::{Read, Write};
        use std::sync::atomic::Ordering::SeqCst;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let served = Arc::new(Served::default());
        let stats = Arc::clone(&served);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { return };
                let stats = Arc::clone(&stats);
                std::thread::spawn(move || {
                    let mut data = Vec::new();
                    let mut buf = [0u8; 64 * 1024];
                    let end = loop {
                        if let Some(i) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                            break i + 4;
                        }
                        let Ok(n) = s.read(&mut buf) else { return };
                        if n == 0 {
                            return;
                        }
                        data.extend_from_slice(&buf[..n]);
                    };
                    let head = String::from_utf8_lossy(&data[..end]).to_ascii_lowercase();
                    let len: usize = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .map_or(0, |v| v.trim().parse().unwrap());
                    while data.len() < end + len {
                        let Ok(n) = s.read(&mut buf) else { return };
                        if n == 0 {
                            return;
                        }
                        data.extend_from_slice(&buf[..n]);
                    }
                    stats.requests.fetch_add(1, SeqCst);
                    let now = stats.active.fetch_add(1, SeqCst) + 1;
                    stats.most.fetch_max(now, SeqCst);
                    std::thread::sleep(hold);
                    let (status, body) = answer(&head);
                    stats.active.fetch_sub(1, SeqCst);
                    let _ = write!(
                        s,
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                });
            }
        });
        (base, served)
    }

    /// Discord decides the limit: refused before a byte of the file leaves.
    #[test]
    fn oversized_file_offers_the_other_way() {
        let (base, served) = scripted_server(Duration::ZERO, |head| {
            assert!(head.starts_with("post /channels/7/attachments "), "{head}");
            (
                "413 Payload Too Large",
                r#"{"code":40005,"message":"Request entity too large"}"#.into(),
            )
        });
        let files = temp_files("grande", &[200 * 1024 * 1024]);
        let updates = run_net(&base, vec![send_files(files)], 2);
        assert_eq!(
            updates,
            [UiUpdate::SendFailed { seq: 3 }, UiUpdate::UploadTooBig]
        );
        assert_eq!(served.requests.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// Two large files: one slot each, streamed whole, without the token,
    /// and one message naming them.
    #[test]
    fn large_files_go_to_the_store_without_the_token() {
        static STORED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let (base, _) = scripted_server(Duration::ZERO, |head| {
            let body = if head.starts_with("post /channels/7/attachments ") {
                assert!(head.contains("authorization: "));
                let slot = |i: u32| {
                    format!(
                        r#"{{"id":{i},"upload_filename":"u{i}/f{i}.bin","upload_url":"https://discord-attachments-uploads-prd.storage.googleapis.com/hueco/{i}?x=1"}}"#
                    )
                };
                format!(r#"{{"attachments":[{},{}]}}"#, slot(0), slot(1))
            } else if head.starts_with("put /hueco/") {
                assert!(!head.contains("authorization"), "{head}");
                let len = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length: "))
                    .unwrap();
                STORED.fetch_add(
                    len.trim().parse().unwrap(),
                    std::sync::atomic::Ordering::SeqCst,
                );
                String::new()
            } else {
                assert!(head.starts_with("post /channels/7/messages "), "{head}");
                r#"{"id":"123"}"#.into()
            };
            ("200 OK", body)
        });
        let sizes = [12 * 1024 * 1024, 300_001];
        let files = temp_files("almacen", &sizes);
        let updates = run_until(&base, vec![send_files(files)], |u| {
            !matches!(u, UiUpdate::UploadProgress(_))
        });
        assert_eq!(
            updates.last(),
            Some(&UiUpdate::Sent {
                seq: 3,
                message: Some(123)
            }),
            "{updates:?}"
        );
        assert_eq!(
            STORED.load(std::sync::atomic::Ordering::SeqCst),
            sizes.iter().sum::<u64>()
        );
    }

    /// Accepted by the user: the file goes to Litterbox without its name
    /// or the token, and Discord gets only the link.
    #[test]
    fn outside_upload_sends_the_link() {
        let (base, served) = scripted_server(Duration::ZERO, |head| {
            if head.starts_with("post /resources/internals/api.php ") {
                assert!(!head.contains("authorization"), "{head}");
                ("200 OK", "https://litter.catbox.moe/ab12cd.mp4".into())
            } else {
                assert!(head.starts_with("post /channels/7/messages "), "{head}");
                assert!(head.contains("content-type: application/json"));
                ("200 OK", r#"{"id":"124"}"#.into())
            }
        });
        let mut files = temp_files("fuera", &[11 * 1024 * 1024]);
        files[0].name = "mi nombre.mp4".into();
        let UiCommand::SendFiles {
            channel,
            content,
            files,
            reply_to,
            seq,
            ..
        } = send_files(files)
        else {
            unreachable!()
        };
        let cmd = UiCommand::SendFiles {
            channel,
            content,
            files,
            outside: true,
            reply_to,
            seq,
        };
        let updates = run_until(&base, vec![cmd], |u| {
            !matches!(u, UiUpdate::UploadProgress(_))
        });
        assert_eq!(
            updates.last(),
            Some(&UiUpdate::Sent {
                seq: 3,
                message: Some(124)
            }),
            "{updates:?}"
        );
        assert_eq!(served.requests.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    #[test]
    fn rejects_too_many_files() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let files = temp_files("muchos", &[1; 11]);
        let updates = run_net(&base, vec![send_files(files)], 2);
        assert_eq!(
            updates,
            [
                UiUpdate::SendFailed { seq: 3 },
                UiUpdate::Error("Como mucho 10 archivos.".into())
            ]
        );
        assert!(listener.accept().is_err(), "no request expected");
    }

    #[test]
    fn upload_uses_multipart() {
        let (base, got) = one_request();
        let mut files = temp_files("multipart", &[0, 0]);
        std::fs::write(&files[0].path, b"hola").unwrap();
        files[0].size = 4;
        std::fs::write(&files[1].path, b"\x00\x01\x02").unwrap();
        files[1].size = 3;
        let updates = run_net(&base, vec![send_files(files)], 1);
        assert_eq!(
            updates,
            [UiUpdate::Sent {
                seq: 3,
                message: Some(123)
            }]
        );
        let (head, body) = got.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(head.starts_with("post /channels/7/messages "), "{head}");
        assert!(head.contains("content-type: multipart/form-data; boundary="));
        let body = String::from_utf8_lossy(&body);
        assert!(body.contains("name=\"payload_json\""));
        assert!(body.contains("\"content\":\"mira\""));
        assert!(body.contains("name=\"files[0]\"; filename=\"f0.bin\""));
        assert!(body.contains("name=\"files[1]\"; filename=\"f1.bin\""));
        assert!(body.contains("hola"));
    }

    /// The server accepts the WebSocket and never sends HELLO: after 15 s
    /// (paused clock) the gateway gives up and connects again.
    #[tokio::test(start_paused = true)]
    async fn hello_timeout_reconnects() {
        use dl_core::gateway::session::HELLO_TIMEOUT;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let config = NetConfig {
            gateway_url: format!("ws://{}{GATEWAY_QUERY}", listener.local_addr().unwrap()),
            api_base: "http://127.0.0.1:1".into(),
            delete_token_on_logout: false,
            save_token_on_ready: false,
            cdn_base: None,
            web_identity: false,
        };
        let server = async {
            let mut sockets = Vec::new();
            let mut times = Vec::new();
            while times.len() < 2 {
                let (tcp, _) = listener.accept().await.unwrap();
                sockets.push(tokio_tungstenite::accept_async(tcp).await.unwrap());
                times.push(tokio::time::Instant::now());
            }
            times
        };
        let mut session = Session::borrowed("t");
        let store = Mutex::new(Store::new());
        let emit = |_: UiUpdate| {};
        let (voice_tx, _voice_rx) = mpsc::unbounded_channel();
        let (_gw_tx, mut gw_rx) = watch::channel(None);
        let (_stream_tx, mut stream_rx) = mpsc::channel(1);
        let shared = voice::Shared::default();
        let link = Link {
            media: media::channel().0,
            search: Searching::default(),
            voice: voice_tx,
            shared: &shared,
            outgoing: &mut gw_rx,
            stream_ops: &mut stream_rx,
            ready: false,
            readies: 0,
            guilds: Vec::new(),
        };
        // Virtual time: without the deadline the gateway would wait forever.
        let times = tokio::time::timeout(Duration::from_secs(300), async {
            tokio::select! {
                t = server => t,
                _ = gateway(&config, &mut session, &store, &emit, None, link) => panic!("gateway ended"),
            }
        })
        .await
        .expect("no reconnection after the HELLO deadline");
        let waited = times[1] - times[0];
        assert!(waited >= HELLO_TIMEOUT, "{waited:?}");
        assert!(
            waited < HELLO_TIMEOUT + Duration::from_secs(70),
            "{waited:?}"
        );
    }

    /// A text sent while an upload is still going goes out at once: the
    /// upload runs beside the command loop.
    #[test]
    fn text_sends_during_upload() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (text_done, text_seen) = std::sync::mpsc::channel::<()>();
        let text_seen = Arc::new(Mutex::new(text_seen));
        std::thread::spawn(move || {
            for stream in listener.incoming().take(2) {
                let Ok(mut s) = stream else { return };
                let (text_done, text_seen) = (text_done.clone(), Arc::clone(&text_seen));
                std::thread::spawn(move || {
                    let mut data = Vec::new();
                    let mut buf = [0u8; 64 * 1024];
                    while !data.windows(4).any(|w| w == b"\r\n\r\n") {
                        let n = s.read(&mut buf).unwrap();
                        assert!(n > 0);
                        data.extend_from_slice(&buf[..n]);
                    }
                    let head = String::from_utf8_lossy(&data).to_ascii_lowercase();
                    let upload = head.contains("multipart/form-data");
                    if upload {
                        // Answer the upload only after the text (or 5 s).
                        let _ = text_seen
                            .lock()
                            .unwrap()
                            .recv_timeout(Duration::from_secs(5));
                    }
                    let id = if upload { 900 } else { 901 };
                    let body = format!(r#"{{"id":"{id}"}}"#);
                    let _ = write!(
                        s,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    if !upload {
                        let _ = text_done.send(());
                    }
                });
            }
        });
        let mut files = temp_files("paralelo", &[0]);
        std::fs::write(&files[0].path, b"hola").unwrap();
        files[0].size = 4;
        let text = UiCommand::Send {
            channel: 7,
            content: "mientras".into(),
            reply_to: None,
            seq: 4,
        };
        let updates = run_net(&base, vec![send_files(files), text], 2);
        assert_eq!(
            updates,
            [
                UiUpdate::Sent {
                    seq: 4,
                    message: Some(901)
                },
                UiUpdate::Sent {
                    seq: 3,
                    message: Some(900)
                },
            ]
        );
    }

    /// A slow link gets time in proportion to the size, not the client's
    /// 30 s for every request.
    #[test]
    fn upload_timeout_scales_with_size() {
        assert_eq!(upload_timeout(0), Duration::from_secs(30));
        // 10 MiB at 32 KiB/s still fits.
        assert!(upload_timeout(10 * 1024 * 1024) >= Duration::from_secs(30 + 320));
        assert!(upload_timeout(u64::MAX) <= Duration::from_secs(6 * 3600));
    }

    /// Files sent as a reply carry the reference in `payload_json`.
    #[test]
    fn upload_reply_carries_reference() {
        let (base, got) = one_request();
        let mut files = temp_files("respuesta", &[0]);
        std::fs::write(&files[0].path, b"hola").unwrap();
        files[0].size = 4;
        let cmd = UiCommand::SendFiles {
            channel: 7,
            content: "mira".into(),
            files,
            outside: false,
            reply_to: Some(55),
            seq: 3,
        };
        let updates = run_net(&base, vec![cmd], 1);
        assert!(
            matches!(updates[..], [UiUpdate::Sent { seq: 3, .. }]),
            "{updates:?}"
        );
        let (_, body) = got.recv_timeout(Duration::from_secs(5)).unwrap();
        let body = String::from_utf8_lossy(&body);
        assert!(
            body.contains(r#""message_reference":{"message_id":"55"}"#),
            "{body}"
        );
    }

    /// A 429 whose body is not JSON: the wait comes from `Retry-After`
    /// (core's single 429 rule), not from a one-second guess.
    #[test]
    fn plain_429_waits_for_retry_after() {
        let (base, served) = scripted_server(Duration::ZERO, |_| {
            (
                "429 Too Many Requests\r\nRetry-After: 2",
                "slow down".into(),
            )
        });
        let start = std::time::Instant::now();
        let updates = run_net(
            &base,
            vec![UiCommand::Send {
                channel: 7,
                content: "hola".into(),
                reply_to: None,
                seq: 3,
            }],
            1,
        );
        assert_eq!(updates[0], UiUpdate::SendFailed { seq: 3 });
        assert_eq!(served.requests.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert!(
            start.elapsed() >= Duration::from_millis(1900),
            "{:?}",
            start.elapsed()
        );
    }

    /// A 429 on an upload: one resend of the same body after `retry_after`,
    /// never a third request.
    #[test]
    fn upload_429_resends_once() {
        let (base, served) = scripted_server(Duration::ZERO, |_| {
            (
                "429 Too Many Requests",
                r#"{"retry_after":0.05,"global":false}"#.into(),
            )
        });
        let mut files = temp_files("limite", &[0]);
        std::fs::write(&files[0].path, b"hola").unwrap();
        files[0].size = 4;
        let updates = run_net(&base, vec![send_files(files)], 2);
        assert_eq!(updates[0], UiUpdate::SendFailed { seq: 3 });
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(served.requests.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    /// With one request left in the route's window, a text and an upload
    /// to the same channel take turns instead of racing into a 429.
    #[test]
    fn same_route_takes_turns_on_the_last_slot() {
        let (base, served) = scripted_server(Duration::from_millis(300), |head| {
            let id = if head.contains("multipart") { 900 } else { 901 };
            (
                "200 OK\r\nX-RateLimit-Remaining: 1\r\nX-RateLimit-Reset-After: 0.05\r\nX-RateLimit-Bucket: b",
                format!(r#"{{"id":"{id}"}}"#),
            )
        });
        let mut files = temp_files("turnos", &[0]);
        std::fs::write(&files[0].path, b"hola").unwrap();
        files[0].size = 4;
        let text = |seq| UiCommand::Send {
            channel: 7,
            content: "hola".into(),
            reply_to: None,
            seq,
        };
        let updates = run_net(&base, vec![text(4), send_files(files), text(5)], 3);
        assert_eq!(updates.len(), 3, "{updates:?}");
        assert!(
            updates.iter().all(|u| matches!(u, UiUpdate::Sent { .. })),
            "{updates:?}"
        );
        assert_eq!(served.most.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// E02: hanging up, muting or stopping a share never waits behind a
    /// REST call that does not answer.
    #[test]
    fn voice_commands_pass_a_stuck_request() {
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        // Accepts and never answers.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let _hold = std::thread::spawn(move || {
            let held: Vec<_> = listener.incoming().take(4).collect();
            std::thread::sleep(Duration::from_secs(30));
            drop(held);
        });
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut rest = Rest::new(&base, &Token::new("t")).unwrap();
        let store = Mutex::new(Store::new());
        let emit = |_: UiUpdate| {};
        let (tx, mut rx) = mpsc::channel(crate::bridge::COMMAND_CAPACITY);
        tx.try_send(UiCommand::Typing(7)).unwrap();
        tx.try_send(UiCommand::LeaveVoice).unwrap();
        tx.try_send(UiCommand::Share {
            target: crate::bridge::ShareTarget::Camera,
            on: false,
            channel: None,
        })
        .unwrap();
        let (jobs, _jobs) = mpsc::channel(1);
        let mut images = Images {
            media: media::channel().0,
            jobs,
            open: watch::channel(None).0,
        };
        let (voice, mut voice_rx) = mpsc::unbounded_channel();
        let (uploads, _upload_rx) = mpsc::channel(UPLOAD_QUEUE);
        let stop = StopHandle::new();
        let got = rt.block_on(async {
            let mut got = Vec::new();
            let wait = async {
                while got.len() < 2 {
                    match voice_rx.recv().await {
                        Some(e) => got.push(format!("{e:?}")),
                        None => break,
                    }
                }
            };
            let _ = tokio::time::timeout(Duration::from_secs(2), async {
                let search = SearchTx::default();
                tokio::select! {
                    _ = command_loop(&mut rest, &store, &emit, &mut rx, &mut images, &voice, &uploads, &stop, &search) => {}
                    () = wait => {}
                }
            })
            .await;
            got
        });
        assert_eq!(got.len(), 2, "voice commands held behind REST: {got:?}");
    }

    /// I13: a ring belongs to the call it was asked in. Routed after the
    /// join it carries that join's generation; a hang-up (or another
    /// join) makes it stale, so the queued POST is skipped.
    #[test]
    fn ring_is_bound_to_its_call() {
        let stop = StopHandle::new();
        let (tx, mut rx) = mpsc::channel(4);
        let join = UiCommand::JoinVoice {
            guild: None,
            channel: 7,
        };
        let ring = || UiCommand::RingCall {
            channel: 7,
            recipients: None,
            generation: 0,
        };
        route(&stop, &tx, join.clone());
        route(&stop, &tx, ring());
        let Ok(UiCommand::RingCall { generation, .. }) = rx.try_recv() else {
            panic!("the ring is not queued");
        };
        assert!(stop.current(generation));
        route(&stop, &tx, UiCommand::LeaveVoice);
        assert!(!stop.current(generation), "hung up: the ring is stale");
        route(&stop, &tx, join);
        assert!(!stop.current(generation), "a new call: still stale");
    }

    /// Feature 10: CALL_DELETE reaches the voice manager (which ends the
    /// session only if it is that private call); garbage sends nothing.
    #[test]
    fn call_delete_reaches_the_voice_manager() {
        let (voice, mut rx) = mpsc::unbounded_channel();
        let raw = |s: &str| serde_json::value::RawValue::from_string(s.into()).unwrap();
        call_deleted(&raw(r#"{"channel_id":"4242"}"#), &voice);
        call_deleted(&raw(r#"{"channel_id":null}"#), &voice);
        call_deleted(&raw(r#"{"channel_id":"x"}"#), &voice);
        assert!(matches!(rx.try_recv(), Ok(VoiceEvent::CallEnded(4242))));
        assert!(rx.try_recv().is_err());
    }

    /// E02: with the command queue full, the UI hands a hang-up to the
    /// stop handle, which delivers it beside the queue.
    #[tokio::test]
    async fn urgent_hang_up_skips_the_queue() {
        let stop = StopHandle::new();
        assert!(
            stop.voice(UiCommand::Typing(7)).is_err(),
            "only voice commands"
        );
        assert!(stop.voice(UiCommand::LeaveVoice).is_ok());
        let (voice, mut rx) = mpsc::unbounded_channel();
        let got = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::select! {
                () = urgent_voice(&stop, &voice) => unreachable!(),
                e = rx.recv() => e,
            }
        })
        .await
        .expect("the hang-up never arrived");
        assert!(matches!(got, Some(VoiceEvent::Leave)), "{got:?}");
    }

    /// E14: voice sends stay within their share of the gateway's 120 per
    /// minute; op 8 stops first, so op 4 and Go Live keep room.
    #[test]
    fn send_budget_shares_the_gateway_limit() {
        let t0 = std::time::Instant::now();
        let mut b = SendBudget::default();
        for _ in 0..MEMBER_SENDS {
            assert!(b.allows(t0, MEMBER_SENDS));
            b.take(t0);
        }
        assert!(!b.allows(t0, MEMBER_SENDS));
        for _ in MEMBER_SENDS..VOICE_SENDS {
            assert!(b.allows(t0, VOICE_SENDS));
            b.take(t0);
        }
        assert!(!b.allows(t0, VOICE_SENDS));
        assert_eq!(b.next_free(), Some(t0 + SEND_WINDOW));
        assert!(b.allows(t0 + SEND_WINDOW, VOICE_SENDS));
    }

    /// E15: a STREAM_CREATE with a huge viewer list is read without the
    /// list; the fields the voice loop uses survive.
    #[test]
    fn go_live_event_skips_viewers() {
        let viewers: Vec<String> = (0..10_000).map(|i| format!("\"{i}\"")).collect();
        let json = format!(
            r#"{{"stream_key":"guild:9:5:42","rtc_server_id":"100","rtc_channel_id":"5","region":"x","viewer_ids":[{}],"paused":false}}"#,
            viewers.join(",")
        );
        let raw = RawValue::from_string(json).unwrap();
        let Some(VoiceEvent::StreamCreate(c)) = go_live_event("STREAM_CREATE", &raw) else {
            panic!("not parsed");
        };
        assert_eq!(c.rtc_server_id, 100);
        assert!(c.viewer_ids.is_empty());
        let raw = RawValue::from_string(
            r#"{"stream_key":"guild:9:5:42","endpoint":null,"token":"t","guild_id":"9"}"#.into(),
        )
        .unwrap();
        let Some(VoiceEvent::StreamServer(u)) = go_live_event("STREAM_SERVER_UPDATE", &raw) else {
            panic!("not parsed");
        };
        assert_eq!(u.endpoint, None);
        // §5 of the final review: a missing endpoint is not a null one
        // (that means «the server moves»): the update is ignored.
        let raw = RawValue::from_string(
            r#"{"stream_key":"guild:9:5:42","token":"t","guild_id":"9"}"#.into(),
        )
        .unwrap();
        assert!(go_live_event("STREAM_SERVER_UPDATE", &raw).is_none());
        let missing: Result<VoiceServer, _> =
            serde_json::from_str(r#"{"token":"t","guild_id":"9"}"#);
        assert!(missing.unwrap().endpoint.is_none());
        let null: VoiceServer =
            serde_json::from_str(r#"{"token":"t","guild_id":"9","endpoint":null}"#).unwrap();
        assert_eq!(null.endpoint, Some(None));
    }
}
