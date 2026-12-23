//! Messages between the UI thread and the network thread.
//!
//! The UI sends [`UiCommand`]s with `try_send` (channel capacity
//! [`COMMAND_CAPACITY`]); the network thread reports [`UiUpdate`]s through
//! the callback given to `net::spawn` (called on the network thread). After an update the UI reads what it
//! needs from the shared `Store`.

use compact_str::CompactString;
use dl_core::model::MessageMentions;
use slint::{Rgb8Pixel, Rgba8Pixel, SharedPixelBuffer};

/// Capacity of the UI -> network command channel.
pub const COMMAND_CAPACITY: usize = 64;

/// What an image is and the size it is shown at, independent of its URL,
/// so one image at two sizes is two entries. `GuildIcon` and `ListAvatar`
/// are global: they are not tied to the open channel.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ImageKey {
    /// User id, avatar hash and side in pixels.
    Avatar(u64, CompactString, u16),
    /// Emoji id and side in pixels.
    Emoji(u64, u16),
    /// Attachment id and the box it fits in (width, height).
    Attachment(u64, u16, u16),
    /// Message id, embed index, hash of the picture's URL (an edit may
    /// swap it) and the box it fits in (width, height).
    EmbedThumb(u64, u8, u32, u16, u16),
    /// Guild id and side in pixels.
    GuildIcon(u64, u16),
    /// Avatar in the DM list: user id, avatar hash and side in pixels.
    ListAvatar(u64, CompactString, u16),
    /// Avatar of a voice channel member: user id, avatar hash and side.
    VoiceAvatar(u64, CompactString, u16),
    /// Profile banner: user id, banner hash and width in pixels.
    Banner(u64, CompactString, u16),
    /// Cover of an activity (a song, a game): hash of its URL and side.
    Activity(u32, u16),
    /// Picture seen enlarged (lightbox): hash of its URL and its box. Never
    /// cached: it is let go when the viewer closes.
    Full(u32, u16, u16),
    /// The GIF of a profile card (hash of its URL): the pixels are its
    /// first frame, the file waits in `images::take_clip`.
    Clip(u32),
    /// A picture of the chat covered until it is clicked: hash of the URL
    /// of the sharp one and the box it fits in (width, height).
    Blur(u32, u16, u16),
}

/// FNV-1a of a URL: tells two pictures apart in an [`ImageKey`] without
/// keeping the URL.
pub fn url_hash(url: &str) -> u32 {
    url.bytes().fold(0x811c_9dc5, |h: u32, b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    })
}

impl ImageKey {
    /// Shown outside the message list, whatever channel is open.
    pub fn is_global(&self) -> bool {
        matches!(
            self,
            ImageKey::GuildIcon(..)
                | ImageKey::ListAvatar(..)
                | ImageKey::VoiceAvatar(..)
                | ImageKey::Banner(..)
                | ImageKey::Activity(..)
                | ImageKey::Clip(..)
        )
    }
}

/// Decoded pixels, already at display size. Shared, so cloning it (or
/// turning it into a `slint::Image`) does not copy the pixels. Opaque
/// pictures (every photo) go without the alpha byte: 25 % less memory.
#[derive(Clone)]
pub enum Pixels {
    Rgb(SharedPixelBuffer<Rgb8Pixel>),
    Rgba(SharedPixelBuffer<Rgba8Pixel>),
}

impl Pixels {
    pub fn image(&self) -> slint::Image {
        match self {
            Pixels::Rgb(p) => slint::Image::from_rgb8(p.clone()),
            Pixels::Rgba(p) => slint::Image::from_rgba8(p.clone()),
        }
    }

    pub fn width(&self) -> u32 {
        match self {
            Pixels::Rgb(p) => p.width(),
            Pixels::Rgba(p) => p.width(),
        }
    }

    pub fn height(&self) -> u32 {
        match self {
            Pixels::Rgb(p) => p.height(),
            Pixels::Rgba(p) => p.height(),
        }
    }

    pub fn as_bytes(&self) -> &[u8] {
        match self {
            Pixels::Rgb(p) => p.as_bytes(),
            Pixels::Rgba(p) => p.as_bytes(),
        }
    }
}

impl std::fmt::Debug for Pixels {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Pixels({}×{})", self.width(), self.height())
    }
}

impl PartialEq for Pixels {
    fn eq(&self, other: &Self) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(other)
            && (self.width(), self.height()) == (other.width(), other.height())
            && self.as_bytes() == other.as_bytes()
    }
}

impl Eq for Pixels {}

/// A decoded picture of the focused video, leased from the decoder's pool
/// (see `video::Shown`). Compared by identity: no pixel comparisons.
#[derive(Clone)]
pub struct VideoFrame(pub crate::video::FrameRef);

impl std::fmt::Debug for VideoFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "VideoFrame({}×{})", self.0.width(), self.0.height())
    }
}

impl PartialEq for VideoFrame {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for VideoFrame {}

/// What we send from the voice panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareTarget {
    /// Go Live: a screen or window chosen in DisCol's own dialog.
    Screen,
    Camera,
}

/// The DAVE privacy code (30 digits) shown to the user. Its `Debug` never
/// prints it, so it cannot end up in a log by accident.
#[derive(Clone, PartialEq, Eq)]
pub struct PrivacyCode(pub String);

impl std::fmt::Debug for PrivacyCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PrivacyCode(<oculto>)")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiCommand {
    /// Make the channel current; loads its history if it is not cached.
    /// Never acknowledges (I11): the UI does, for rows on screen.
    OpenChannel {
        channel: u64,
    },
    /// Load the 50 messages before the oldest cached one.
    LoadOlder(u64),
    JumpUnread {
        channel: u64,
        after: u64,
    },
    /// Load the 50 messages after the newest cached one, when the window
    /// slid back past older pages (`Store::has_newer`).
    LoadNewer(u64),
    /// Open (or create) the one-to-one DM with this user; answered with
    /// `DmOpened`.
    OpenDm(u64),
    /// Search members by name in these guilds (op 8 with a query; at most
    /// `net::MAX_SEARCH_GUILDS`). Answered with `Members { seq }`.
    SearchMembers {
        seq: u64,
        query: String,
        guilds: Vec<u64>,
    },
    Send {
        channel: u64,
        content: String,
        reply_to: Option<u64>,
        /// UI's id for the pending row; echoed in `Sent`/`SendFailed`.
        seq: u64,
    },
    /// Send the chosen files with `content` (may be empty). The network
    /// thread checks their sizes again before reading them. Answered with
    /// `Sent { seq }` or `SendFailed { seq }`.
    SendFiles {
        channel: u64,
        content: String,
        files: Vec<crate::files::Picked>,
        /// The user accepted sending links to Litterbox instead of
        /// attachments, because Discord refused the size.
        outside: bool,
        /// The message it answers, if any.
        reply_to: Option<u64>,
        seq: u64,
    },
    Edit {
        channel: u64,
        message: u64,
        content: String,
    },
    Delete {
        channel: u64,
        message: u64,
    },
    ReactionUsers {
        channel: u64,
        message: u64,
        emoji: String,
        limit: u8,
    },
    /// `emoji` is a unicode emoji or `name:id` for a custom one.
    React {
        channel: u64,
        message: u64,
        emoji: String,
        add: bool,
    },
    Typing(u64),
    /// Download `url` (CDN only) and decode it to fit `w`×`h`. Dropped if
    /// the open channel changes first (except global keys, see
    /// `ImageKey::is_global`).
    LoadImage {
        key: ImageKey,
        url: String,
        w: u32,
        h: u32,
    },
    MarkRead {
        channel: u64,
        message: u64,
    },
    /// Join a voice channel (`guild: Some`) or a private call (`None`).
    /// Leaves the current one first.
    JoinVoice {
        guild: Option<u64>,
        channel: u64,
    },
    /// Ring the private call `channel`: the given users, or every other
    /// member with `None`.
    RingCall {
        channel: u64,
        recipients: Option<Vec<u64>>,
        /// The call it belongs to (I13): filled in by `net::route`; a
        /// hang-up before the POST makes it stale and it is skipped.
        generation: u64,
    },
    /// Stop ringing for the given users (`None`: everybody). Declining
    /// sends only our own id.
    StopRinging {
        channel: u64,
        recipients: Option<Vec<u64>>,
    },
    /// Leave the current voice channel or call.
    LeaveVoice,
    /// Mute the microphone (sent to Discord as `self_mute`).
    SetMute(bool),
    /// Stop hearing the call (sent as `self_deaf`).
    SetDeaf(bool),
    /// Watch this user's camera in the call (`None`: no camera). Stops
    /// watching a Go Live: one stream is decoded at a time.
    FocusCamera(Option<u64>),
    /// Watch this user's Go Live in our call (STREAM_WATCH).
    WatchStream(u64),
    /// Stop watching the Go Live (STREAM_DELETE).
    StopWatching,
    /// Start or stop sending our screen or camera.
    Share {
        target: ShareTarget,
        on: bool,
        /// The call the click was made in: a start is refused in any
        /// other (A1 review E03). Stops carry `None`.
        channel: Option<u64>,
    },
    /// Size of the video panel in physical pixels.
    VideoPanel {
        w: u32,
        h: u32,
    },
    /// Read our profile (`GET /users/{id}/profile`); answered with
    /// `Profile` or `ProfileFailed`.
    LoadProfile,
    /// Save profile changes; answered with `ProfileSaved` or
    /// `ProfileFailed` (never a toast).
    SaveProfile(Box<dl_core::profile::ProfileSave>),
    /// Vencimiento local. Ignorar si se cambió de cuenta o de estado.
    ExpirePresence {
        owner: u64,
        deadline: u64,
    },
    /// Our status and custom status: op 3 at once, then saved in the
    /// settings proto. A failure to save comes as an `Error`.
    SetPresence {
        status: dl_core::presence::Status,
        custom: Option<dl_core::presence::CustomStatus>,
    },
    /// Follow the member list of this guild channel (op 37), with the
    /// ranges that show row `index`. Answered with `MemberList` updates.
    WatchMembers {
        guild: u64,
        channel: u64,
        index: u32,
    },
    /// Stop following the member list (panel closed or a DM opened).
    UnwatchMembers,
    /// Perfil completo de alguien para su ficha, visto desde `guild`;
    /// responde `UserCard` y luego `UserNote`.
    LoadUserCard {
        user: u64,
        guild: Option<u64>,
    },
    /// Guarda nuestra nota privada sobre alguien.
    SaveNote {
        user: u64,
        note: String,
    },
    /// «Marcar como leído» de un servidor, categoría o de los MD: (canal,
    /// último mensaje) ya reservados con `Store::plan_ack`. Se envía en
    /// trozos de `channel_ops::MAX_ACK_BULK`.
    AckBulk(Vec<(u64, u64)>),
    /// Silenciar o reactivar un servidor (`channel: None`) o un canal;
    /// `guild: None` son los MD. La respuesta se aplica al Store.
    MuteTarget {
        guild: Option<u64>,
        channel: Option<u64>,
        mute: dl_core::channel_ops::MuteFor,
    },
    /// De qué avisa un servidor (0 todo, 1 menciones, 2 nada).
    NotifyLevel {
        guild: u64,
        level: u8,
    },
    /// Mensajes fijados del canal; responde `Pins`.
    LoadPins(u64),
    /// Crear o gestionar servidores; responde `UiUpdate::Server`.
    Server(ServerOp),
    /// Moderar a alguien o editar roles y permisos; responde
    /// `UiUpdate::Roles`.
    Roles(RoleOp),
    /// Amigos, grupos de MD y bandeja; responde `UiUpdate::Social`.
    Social(SocialOp),
    /// Abrir un canal en la página que rodea a un mensaje, esté o no
    /// cargado; responde `Jumped`.
    JumpTo {
        channel: u64,
        message: u64,
    },
    /// Hilos y foros; responde `UiUpdate::Threads`.
    Threads(ThreadOp),
    /// Búsqueda de mensajes; responde `UiUpdate::Search`.
    Search(SearchOp),
    /// Mensajes de voz, GIF, stickers y soundboard (`net_media.rs`).
    Media(crate::net::MediaOp),
    /// Delete the saved token and stop the network thread. Queued behind
    /// other commands; prefer `NetHandle::stop.logout()`, which cannot be
    /// dropped or delayed.
    #[allow(dead_code)] // kept for tests and scripts; the UI uses StopHandle
    Logout,
    /// Stop the network thread, keeping the token. Prefer
    /// `NetHandle::stop.shutdown()` (see `Logout`).
    #[allow(dead_code)] // kept for tests and scripts; the UI uses StopHandle
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiUpdate {
    /// READY applied: guilds, DMs and settings are in the store.
    Ready,
    /// The guild list changed.
    Guilds,
    /// Channels of this guild changed (`0` = DM list).
    Channels(u64),
    /// Cached messages of this channel changed.
    Messages(u64),
    Typing {
        channel: u64,
        user_id: u64,
        user: CompactString,
    },
    /// Discord accepted `Send { seq }`; `message` is the new message id
    /// when the response could be read.
    Sent {
        seq: u64,
        message: Option<u64>,
    },
    /// A `LoadImage` finished.
    Image {
        key: ImageKey,
        pixels: Pixels,
    },
    /// A `LoadImage` that was still wanted failed (network, status, size
    /// or decode). Requests dropped for a channel switch send nothing.
    ImageFailed(ImageKey),
    /// Never sent by the network thread: the UI inbox had to drop this
    /// decoded image (too many at once), so it may be asked for again.
    ImageDropped(ImageKey),
    /// A `LoadNewer` ended (also on failure).
    NewerLoaded {
        channel: u64,
    },
    /// The DM asked with `OpenDm` exists (and is in the list): open it.
    DmOpened(u64),
    /// Members matching search `seq`: (user, name, avatar hash).
    Members {
        seq: u64,
        found: Vec<(u64, CompactString, Option<CompactString>)>,
    },
    /// A `LoadOlder` ended (also on failure), so the list may ask again.
    /// `start`: Discord has nothing older (the beginning was reached).
    OlderLoaded {
        channel: u64,
        start: bool,
    },
    /// The files returned by the last `SendFailed` are over Discord's
    /// limit for this account: offer the other way.
    UploadTooBig,
    /// Percent of the upload in flight.
    UploadProgress(u8),
    /// `Send { seq }` failed (an `Error` with the reason follows).
    SendFailed {
        seq: u64,
    },
    /// Opening the channel was refused (403, e.g. Missing Access). No
    /// `Error` is emitted for it: the UI decides what to show.
    ChannelDenied(u64),
    /// A message that may raise a balloon; the UI drops it when `channel`
    /// is open in the focused window and checks access and settings again
    /// before showing it. `title` is «Autor · #canal», already cleaned.
    Notify {
        channel: u64,
        /// `None` for a DM.
        guild: Option<u64>,
        author: u64,
        mentions: MessageMentions,
        title: String,
        body: String,
    },
    /// Who is in this voice channel or call: (user, speaking, mute, deaf).
    VoiceStates {
        channel: u64,
        users: Vec<(u64, bool, bool, bool)>,
    },
    /// The voice connection of `channel` is up (sent again when the ping or
    /// the DAVE privacy code changes).
    VoiceConnected {
        channel: u64,
        ping_ms: u32,
        privacy_code: Option<PrivacyCode>,
    },
    /// The voice connection of `channel` dropped and is being set up again
    /// (server migration or a network drop). Our captures were stopped.
    VoiceReconnecting {
        channel: u64,
    },
    /// The video we focused (a camera or a Go Live) is gone with a session
    /// change (move, new READY, reconnect): drop the picture and focus.
    FocusCleared,
    /// The voice connection ended. `reason` is Spanish, without secrets.
    VoiceDisconnected {
        reason: String,
    },
    /// A new picture of `user`'s camera, or of their Go Live (`stream`).
    VideoFrame {
        user: u64,
        stream: bool,
        info: crate::video::StreamInfo,
        frame: VideoFrame,
    },
    /// Our own camera, small (RGB24 of `share::PREVIEW_SIZE`).
    CameraPreview(Vec<u8>),
    /// The focused stream uses a codec feature we do not decode.
    VideoUnsupported {
        user: u64,
        stream: bool,
    },
    /// The Go Live we watched ended (or could not start).
    StreamEnded {
        user: u64,
    },
    /// We started or stopped sending our screen or camera.
    Sharing {
        target: ShareTarget,
        on: bool,
    },
    /// A private call rings for us. `from`: the caller, when known.
    IncomingCall {
        channel: u64,
        from: Option<u64>,
    },
    /// That call no longer rings for us (answered elsewhere, declined or
    /// ended): the UI stops its ring.
    CallStopped(u64),
    /// Our profile as Discord has it (answer to `LoadProfile`).
    Profile(Box<dl_core::profile::Profile>),
    /// `SaveProfile` went through.
    ProfileSaved,
    /// `LoadProfile` or `SaveProfile` failed: Spanish text for the editor.
    ProfileFailed(String),
    /// Our user, status or custom status changed in the Store.
    Me,
    /// The watched member list, or the presence of someone in a DM,
    /// changed in the Store.
    MemberList,
    /// Respuesta a `LoadUserCard`; el error ya es un texto para la ficha.
    UserCard {
        user: u64,
        guild: Option<u64>,
        result: Result<Box<dl_core::user_card::UserCard>, String>,
    },
    /// Nuestra nota sobre alguien ("" si no hay).
    UserNote {
        user: u64,
        note: String,
    },
    /// Respuesta a `LoadPins` (`None`: no se pudieron leer).
    Pins {
        channel: u64,
        pins: Option<Vec<dl_core::channel_ops::Pin>>,
    },
    /// Respuesta a `UiCommand::Server`.
    Server(ServerReply),
    /// Respuesta a `UiCommand::Roles`.
    Roles(RoleReply),
    /// Amigos, grupos y bandeja: respuesta, o un cambio en el Store.
    Social(SocialReply),
    /// Respuesta a `JumpTo`. `found`: el mensaje está en el Store.
    Jumped {
        channel: u64,
        message: u64,
        found: bool,
    },
    /// Respuesta a `UiCommand::Threads`.
    Threads(ThreadReply),
    /// Respuesta a `UiCommand::Search`.
    Search(SearchReply),
    Media(crate::net::MediaReply),
    ReactionNames {
        channel: u64,
        message: u64,
        names: String,
    },
    /// Human-readable Spanish text. Never contains the token or headers.
    Error(String),
    /// The token was rejected (`requested: false`) or the user logged out;
    /// the thread has stopped. `token_deleted` is false when the credential
    /// store refused to delete it.
    LoggedOut {
        requested: bool,
        token_deleted: bool,
    },
    /// The network thread has ended, whatever the cause: always its last
    /// update. Commands sent after it go nowhere.
    NetStopped,
}

/// Amigos, grupos de MD y bandeja de menciones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SocialOp {
    /// Solicitud por nombre de usuario (ya validado).
    AddFriend {
        name: String,
        tag: Option<u16>,
    },
    /// Aceptar la solicitud de alguien, o mandarle la nuestra.
    Befriend {
        user: u64,
        accept: bool,
    },
    Block(u64),
    /// Eliminar, rechazar, cancelar o desbloquear.
    Remove(u64),
    CreateGroup(Vec<u64>),
    AddPeople {
        channel: u64,
        people: Vec<u64>,
    },
    RemovePerson {
        channel: u64,
        user: u64,
    },
    EditGroup {
        channel: u64,
        name: Option<String>,
        icon: dl_core::guild_ops::IconChange,
    },
    Transfer {
        channel: u64,
        owner: u64,
    },
    Leave {
        channel: u64,
        silent: bool,
    },
    /// Página de menciones; `seq` se repite en la respuesta.
    Mentions {
        seq: u32,
        filter: dl_core::social_ops::MentionFilter,
        before: Option<u64>,
    },
    DropMention(u64),
    /// Los últimos `count` mensajes de un canal, sin marcarlo como leído.
    Preview {
        seq: u32,
        channel: u64,
        count: usize,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SocialReply {
    /// Cambiaron amigos, solicitudes o bloqueados en el Store.
    Changed,
    Done,
    /// Solicitud enviada a este nombre de usuario.
    Asked(String),
    /// Discord pide un captcha: aquí no se resuelve.
    Captcha,
    GroupCreated(u64),
    /// Salimos de este grupo.
    Left(u64),
    Mentions {
        seq: u32,
        page: Result<dl_core::social_ops::InboxPage, String>,
    },
    Preview {
        seq: u32,
        channel: u64,
        messages: Vec<dl_core::social_ops::InboxMessage>,
    },
    MentionDropped(u64),
    /// Texto en español con la causa.
    Failed(String),
}

/// Hilos, publicaciones de un foro y su lista.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadOp {
    /// Una página de hilos o de publicaciones. La respuesta repite `seq`.
    List {
        seq: u64,
        query: Box<dl_core::threads::Query>,
    },
    /// Etiquetas y normas de un foro.
    Forum(u64),
    /// Un hilo del que solo se sabe el id.
    Find(u64),
    Create(Box<NewThread>),
    Join(u64),
    Leave(u64),
    /// Archivar, reabrir, bloquear o desbloquear (`None`: sin cambio).
    State {
        thread: u64,
        archived: Option<bool>,
        locked: Option<bool>,
    },
}

/// Un hilo o una publicación por crear, ya comprobado.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewThread {
    pub channel: u64,
    /// El mensaje del que sale el hilo.
    pub message: Option<u64>,
    pub name: String,
    pub kind: dl_core::threads::NewKind,
    /// Primer mensaje (obligatorio en una publicación).
    pub content: String,
    pub tags: Vec<u64>,
    /// Publicación de un foro.
    pub post: bool,
    /// Minutos sin actividad hasta archivarse.
    pub after: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadReply {
    List {
        seq: u64,
        result: Result<dl_core::threads::Answer<dl_core::threads::Page>, String>,
    },
    /// `None`: no se pudo leer; el foro funciona sin etiquetas.
    Forum {
        forum: u64,
        info: Option<Box<dl_core::threads::Forum>>,
    },
    Found(Box<dl_core::threads::Card>),
    /// `first_failed`: el hilo existe, pero su primer mensaje no salió.
    Created {
        thread: u64,
        first_failed: bool,
    },
    CreateFailed(String),
    Done,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchOp {
    /// Una página de resultados. La respuesta repite `seq`.
    Run {
        seq: u64,
        query: Box<dl_core::search::Query>,
    },
    /// Los mensajes que rodean a un resultado.
    Context { channel: u64, message: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchReply {
    Results {
        seq: u64,
        result: Result<dl_core::threads::Answer<dl_core::search::Results>, String>,
    },
    /// `None`: no se pudo leer.
    Context {
        message: u64,
        lines: Option<Vec<dl_core::search::Hit>>,
    },
}

/// Moderación y editor de roles. Los motivos van ya codificados
/// (`guild_roles::audit_reason`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoleOp {
    /// Roles y aislamiento actuales de un miembro.
    Member {
        guild: u64,
        user: u64,
    },
    Kick {
        guild: u64,
        user: u64,
        reason: Option<String>,
    },
    Ban {
        guild: u64,
        user: u64,
        delete_seconds: u32,
        reason: Option<String>,
    },
    /// `None`: quitar el aislamiento.
    Timeout {
        guild: u64,
        user: u64,
        until_ms: Option<u64>,
        reason: Option<String>,
    },
    Assign {
        guild: u64,
        user: u64,
        role: u64,
        give: bool,
    },
    Create {
        guild: u64,
        name: String,
    },
    /// Petición de `guild_roles::edit_role` (solo lo que cambió).
    Edit {
        guild: u64,
        role: u64,
        req: Box<dl_core::rest::Request>,
    },
    Delete {
        guild: u64,
        role: u64,
    },
    Move {
        guild: u64,
        positions: Vec<(u64, i32)>,
    },
    /// Guardar o borrar la regla de un canal (`put_rule`, `delete_rule`).
    Rule {
        channel: u64,
        id: u64,
        req: Box<dl_core::rest::Request>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoleReply {
    /// `None`: no se pudo leer (ya no está en el servidor, por ejemplo).
    Member {
        guild: u64,
        user: u64,
        info: Option<Box<dl_core::guild_roles::MemberInfo>>,
    },
    Done(RoleDone),
    /// Texto en español.
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoleDone {
    Kicked,
    Banned,
    /// Fin del aislamiento, o `None` si se quitó.
    Timeout(Option<u64>),
    Assigned {
        role: u64,
        give: bool,
    },
    Created {
        guild: u64,
        role: u64,
    },
    Edited {
        guild: u64,
        role: u64,
    },
    Deleted {
        guild: u64,
        role: u64,
    },
    Moved(u64),
    Rule {
        channel: u64,
        id: u64,
    },
}

/// Crear y gestionar servidores (botón «+» del carril y menú del servidor).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerOp {
    /// `POST /guilds` con el nombre ya validado y el icono (data URI).
    Create { name: String, icon: Option<String> },
    /// Vista previa de una invitación (código ya validado).
    Preview(String),
    /// Vista previa para la tarjeta de un mensaje.
    Card(dl_core::invite_card::InviteLink),
    /// Unirse con la invitación.
    Join(String),
    /// Canal de texto o de voz, o categoría.
    Channel {
        guild: u64,
        name: String,
        kind: dl_core::guild_ops::NewChannel,
        parent: Option<u64>,
    },
    /// Nombre y/o icono del servidor.
    Edit {
        guild: u64,
        name: Option<String>,
        icon: dl_core::guild_ops::IconChange,
    },
    /// Invitación de este canal.
    Invite(u64),
    /// Salir del servidor.
    Leave(u64),
    /// Ajustes del servidor y perfil propio en él. La respuesta repite
    /// `seq`: la de una página que ya se cerró se tira.
    Admin {
        seq: u64,
        guild: u64,
        op: Box<AdminOp>,
    },
}

/// Lo que piden los ajustes de un servidor (`ui/guild_settings.rs`). Las
/// peticiones que guardan llegan hechas: `dl_core` ya las comprobó.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdminOp {
    Security,
    ActivateRaid(Vec<u64>),
    RestoreRaid,
    Welcome,
    Counts,
    CreateEmoji(dl_core::rest::Request),
    RenameEmoji(dl_core::rest::Request),
    DeleteEmoji(u64),
    Info,
    SaveInfo(dl_core::rest::Request),
    /// Página de baneos tras este usuario.
    Bans(Option<u64>),
    Unban(u64),
    Invites,
    Revoke(String),
    Rules,
    /// Crear o editar una regla de AutoMod.
    SaveRule(dl_core::rest::Request),
    ToggleRule(u64, bool),
    DeleteRule(u64),
    Audit(dl_core::audit_log::Query),
    /// Nuestro perfil en el servidor.
    Profile,
    SaveProfile {
        member: Option<dl_core::rest::Request>,
        profile: Option<dl_core::rest::Request>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdminReply {
    Security {
        // Rol, nombre, permisos, gravedad y motivo.
        findings: Vec<(u64, String, u64, String, String)>,
        channels: Vec<(u64, String)>,
        pending: bool,
        note: String,
    },
    RaidResult(String, bool),
    Welcome(dl_core::guild_settings::Welcome),
    Counts(Option<u64>, Option<u64>),
    EmojiCreated(u64, String),
    EmojiRenamed,
    Info(Box<dl_core::guild_settings::GuildInfo>),
    Bans(Vec<dl_core::guild_settings::Ban>),
    Invites(Vec<dl_core::guild_settings::Invite>),
    Rules(Vec<dl_core::automod::Rule>),
    /// La regla guardada, como quedó en Discord.
    Rule(Box<dl_core::automod::Rule>),
    Audit(dl_core::audit_log::Page),
    Profile(Box<dl_core::guild_profile::GuildProfile>),
    /// Hecho, sin nada que leer.
    Done,
}

/// Lo que respondió Discord a un `ServerOp`. Los textos ya van en español.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerReply {
    Created(u64),
    /// `None`: la invitación no existe o caducó.
    Preview(Option<Box<dl_core::guild_ops::InvitePreview>>),
    /// Respuesta a `ServerOp::Card`: `Ok(None)`, no existe o caducó;
    /// `Err`, no se pudo preguntar.
    Card {
        link: dl_core::invite_card::InviteLink,
        card: Result<Option<Box<dl_core::invite_card::InviteCard>>, ()>,
    },
    /// Id del servidor, si la respuesta lo trae.
    Joined(Option<u64>),
    /// Discord pide captcha para unirse con este código.
    Captcha(String),
    ChannelCreated {
        guild: u64,
        channel: Option<u64>,
    },
    Edited(u64),
    /// Enlace de la invitación creada.
    InviteLink(String),
    Left(u64),
    Failed(String),
    /// Respuesta a `ServerOp::Admin` (el error ya dice la causa).
    Admin {
        seq: u64,
        result: Result<AdminReply, String>,
    },
}
