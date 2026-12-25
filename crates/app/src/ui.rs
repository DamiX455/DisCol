//! UI side: turns the shared `Store` into Slint models and the windows'
//! callbacks into `UiCommand`s. Everything here runs on the UI thread; the
//! network thread only reaches it through `slint::invoke_from_event_loop`.

use std::cell::{Cell, RefCell};
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use compact_str::CompactString;
use dl_core::cdn;
use dl_core::markdown::{self, Span};
use dl_core::model::{
    Attachment, Channel, ChannelKind, Embed, EmbedImage, Guild, Message, Thread, User,
};
use dl_core::notify_rules::{NotifyContext, should_notify};
use dl_core::store::{Ack, Store};
use dl_core::text::display_line;
use slint::winit_030::winit::event::{ElementState, WindowEvent};
use slint::winit_030::winit::keyboard::{KeyCode, PhysicalKey};
use slint::winit_030::{EventResult, WinitWindowAccessor};
use slint::{
    CloseRequestResponse, ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel,
};
use tokio::sync::mpsc;

use crate::bridge::{COMMAND_CAPACITY, ImageKey, ShareTarget, UiCommand, UiUpdate};
use crate::call::{RingPlayer, Ringer, Shortcut, ShortcutKeys, VoicePanel};
use crate::files::{self, Picked};
use crate::net::NetHandle;
use crate::token::{self, Token};
use crate::tray::{self, BalloonQueue, Note, Offer, TrayEvent};
use crate::{
    AppWindow, AttachmentItem, BigFiles, ChannelItem, EmbedItem, FileChip, LoginWindow,
    MessageItem, ReactionItem, RingWindow, ServerItem, SpanItem, VoiceMember,
};

#[path = "ui/arrivals.rs"]
mod arrivals;
#[path = "ui/attachment_tools.rs"]
mod attachment_tools;
#[path = "ui/audio_ui.rs"]
mod audio_ui;
#[path = "ui/auto_camera.rs"]
mod auto_camera;
#[path = "ui/avatar_tint.rs"]
mod avatar_tint;
#[path = "ui/call_cards.rs"]
mod call_cards;
#[path = "ui/call_popout.rs"]
mod call_popout;
#[path = "ui/call_view.rs"]
mod call_view;
#[path = "ui/card.rs"]
mod card;
#[path = "ui/chat_gif.rs"]
mod chat_gif;
#[path = "ui/chat_video.rs"]
mod chat_video;
#[path = "ui/diagnostics.rs"]
pub(crate) mod diagnostics;
#[path = "ui/editor.rs"]
mod editor;
#[path = "ui/extras.rs"]
mod extras;
#[path = "ui/file_preview.rs"]
mod file_preview;
#[path = "ui/forum.rs"]
mod forum;
#[path = "ui/gallery.rs"]
mod gallery;
#[path = "ui/guild_settings.rs"]
mod guild_settings;
#[path = "ui/hotkeys.rs"]
mod hotkeys;
#[path = "ui/idioma.rs"]
pub mod idioma;
#[path = "ui/image_rest.rs"]
mod image_rest;
#[path = "ui/inbox.rs"]
mod inbox;
#[path = "ui/invites.rs"]
mod invites;
#[path = "ui/members.rs"]
mod members;
#[path = "ui/menu.rs"]
mod menu;
#[path = "ui/messages.rs"]
mod messages;
#[path = "ui/moderation.rs"]
mod moderation;
#[path = "ui/modes_ui.rs"]
mod modes_ui;
#[path = "ui/names.rs"]
mod names;
#[path = "ui/navigation.rs"]
mod navigation;
#[path = "ui/panes.rs"]
mod panes;
#[path = "ui/people.rs"]
mod people;
#[path = "ui/photo_color.rs"]
mod photo_color;
#[path = "ui/picker.rs"]
mod picker;
#[path = "ui/privacy_ui.rs"]
mod privacy_ui;
#[path = "ui/profile.rs"]
mod profile;
#[path = "ui/quick.rs"]
mod quick;
#[path = "ui/rich.rs"]
mod rich;
#[path = "ui/roles.rs"]
mod roles;
#[path = "ui/scroll.rs"]
mod scroll;
#[path = "ui/search.rs"]
mod search;
#[path = "ui/selector.rs"]
mod selector;
#[path = "ui/servers.rs"]
mod servers;
#[path = "ui/settings.rs"]
mod settings;
#[path = "ui/sidebar.rs"]
mod sidebar;
#[path = "ui/social.rs"]
mod social;
#[path = "ui/soundboard.rs"]
mod soundboard;
#[path = "ui/sounds_ui.rs"]
mod sounds_ui;
#[path = "ui/space.rs"]
mod space;
#[path = "ui/spell_ui.rs"]
mod spell_ui;
#[path = "ui/threads.rs"]
mod threads;
#[path = "ui/video_ui.rs"]
mod video_ui;
#[path = "ui/visual.rs"]
mod visual;
#[path = "ui/voice_notes.rs"]
mod voice_notes;
#[allow(unused_imports)] // the app mock folds the call screen
pub use call_view::{call_script, size_script};
#[cfg(feature = "mock")]
#[allow(unused_imports)] // el app mock abre la ficha de alguien
pub use card::{CardScript, card_script};
#[cfg(feature = "mock")]
#[allow(unused_imports)] // solo la app falsa
pub use chat_video::clip_script;
#[cfg(feature = "mock")]
#[allow(unused_imports)] // the app mock scripts the editor options
pub use editor::{EditorScript, editor_script};
#[cfg(feature = "mock")]
#[allow(unused_imports)] // el app mock prueba traductor, streamer y monitor
pub use extras::{ExtrasScript, extras_script};
#[allow(unused_imports)] // solo la app falsa
pub use guild_settings::{AdminScript, admin_script};
#[cfg(feature = "mock")]
#[allow(unused_imports)] // el app mock pulsa una tarjeta
pub use invites::invite_script;
#[allow(unused_imports)] // the app mock scripts the member list
pub use members::{MembersScript, members_script};
#[allow(unused_imports)] // el app mock abre el menú, los ajustes y los fijados
pub use menu::{AppScript, app_script};
#[allow(unused_imports)] // the app mock opens the image viewer
pub use messages::lightbox_script;
#[cfg(feature = "mock")]
#[allow(unused_imports)] // the app mock clicks in its own window
pub use messages::{MsgsScript, msgs_script};
#[allow(unused_imports)] // el app mock abre la moderación y los roles
pub use moderation::{ModScript, mod_script};
#[cfg(feature = "mock")]
#[allow(unused_imports)] // solo la app falsa
pub use modes_ui::modes_script;
#[cfg(feature = "mock")]
#[allow(unused_imports)] // el app mock abre dos chats
pub use panes::{PaneScript, pane_script};
#[cfg(feature = "mock")]
#[allow(unused_imports)] // solo la app falsa
pub use privacy_ui::privacy_script;
#[allow(unused_imports)] // the app mock scripts the profile editor
pub use profile::{ProfileScript, profile_script};
#[allow(unused_imports)] // the app mock scripts the quick switcher
pub use quick::quick_script;
#[cfg(feature = "mock")]
#[allow(unused_imports)] // el app mock abre «Amigos» y la ficha propia
pub use rich::{RichScript, rich_script};
#[allow(unused_imports)] // el app mock abre el editor de roles
pub use roles::{RolesScript, roles_script};
#[cfg(feature = "mock")]
#[allow(unused_imports)] // solo la app falsa
pub use selector::{SelectorScript, selector_script};
#[allow(unused_imports)] // el app mock abre los diálogos de servidores
pub use servers::{ServersScript, servers_script};
#[cfg(feature = "mock")]
#[allow(unused_imports)] // el app mock prueba amigos, grupos y bandeja
pub use social::{SocialScript, social_script};
#[cfg(feature = "mock")]
#[allow(unused_imports)] // solo la app falsa
pub use soundboard::{BoardScript, board_script};
#[cfg(feature = "mock")]
#[allow(unused_imports)] // solo la app falsa
pub use sounds_ui::sounds_script;
use space::Act;
#[cfg(feature = "mock")]
#[allow(unused_imports)] // solo la app falsa
pub use space::space_script;
#[cfg(feature = "mock")]
#[allow(unused_imports)] // solo la app falsa
pub use spell_ui::spell_script;
#[allow(unused_imports)] // el app mock abre hilos, foros y la búsqueda
pub use threads::{ThreadScript, thread_script};
#[cfg(feature = "mock")]
#[allow(unused_imports)] // solo la app falsa
pub use voice_notes::{NoteScript, note_script};

/// Feature 17: the choice behind each row of the audio settings, and
/// which opening asked for the device lists last (A2-04).
#[derive(Default)]
struct AudioRows {
    inputs: Vec<Option<crate::audio::Choice>>,
    outputs: Vec<Option<crate::audio::Choice>>,
    asked: u64,
}

thread_local! {
    static AUDIO_ROWS: RefCell<AudioRows> = RefCell::default();
}

/// 2015-01-01T00:00:00Z in Unix milliseconds.
const DISCORD_EPOCH_MS: u64 = 1_420_070_400_000;
/// A new header opens when the same author writes after this gap.
const GROUP_GAP_MS: u64 = 7 * 60 * 1000;
/// At most one typing notice per channel in this window; also how long
/// «X está escribiendo…» stays up.
pub const TYPING_INTERVAL: Duration = Duration::from_secs(8);
const MAX_TOKEN_CHARS: usize = 200;
const MAX_MESSAGE_CHARS: usize = 2000;
/// A sent message not echoed back by then is dropped from the list.
const PENDING_TTL: Duration = Duration::from_secs(60);
const RETRY_WAIT: &str = "Discord aún no ha respondido al primer envío; espera un momento.";
/// Longest wait for the network thread when the window closes.
const JOIN_LIMIT: Duration = Duration::from_secs(2);
/// Pending rows confirmed by the server keep their row key (no second
/// entrance animation); this bounds that list.
const MAX_ALIASES: usize = 32;
/// The DM entry in the server rail.
const DMS_ID: &str = "@me";

const NET_STOPPED: &str = "Se perdió el hilo de red. Cierra sesión o reinicia la aplicación.";
const LOGGED_OUT_NOTICE: &str = "Discord rechazó el token: no es válido o ya caducó (cambiar la contraseña lo invalida). Copia uno nuevo y pégalo aquí.";
const LOGOUT_DONE: &str = "Sesión cerrada. La credencial se borró del llavero de Windows.";
const LOGOUT_NOT_DELETED: &str = "Sesión cerrada, pero Windows no dejó borrar la credencial \
     (Administrador de credenciales, «discord-ligero»). La app no volverá a entrar sola.";
const OTHER_DRAFT: &str = "Ese borrador era para otra conversación: revísalo antes de enviarlo.";
/// Name shown for a channel the user cannot see.
const HIDDEN_CHANNEL: &str = "canal-oculto";
/// Drafts kept for channels other than the open one.
const MAX_DRAFTS: usize = 20;
const QUEUE_FULL: &str = "Demasiadas acciones seguidas, espera un momento.";
const NOT_SENT_YET: &str = "Espera a que se envíe el mensaje.";
const NO_ACCESS: &str = "No tienes acceso a este canal.";
const NO_TEXT_CHANNELS: &str = "No hay canales de texto disponibles en este servidor.";
const NO_DMS: &str = "Todavía no tienes mensajes directos.";
/// Wait after hiding into the tray before trimming the working set.
const TRIM_DELAY: Duration = Duration::from_secs(1);
/// How often pending rows are checked for expiry while there are any.
const PENDING_SWEEP: Duration = Duration::from_secs(5);

// ------------------------------------------------------------ pure helpers

/// Cleans the pasted token: trims spaces and quotes and an optional
/// `Authorization:` prefix. Errors are Spanish and never echo the input.
pub fn sanitize_token(raw: &str) -> Result<&str, &'static str> {
    let mut s = raw.trim();
    const PREFIX: &str = "authorization:";
    if s.get(..PREFIX.len())
        .is_some_and(|h| h.eq_ignore_ascii_case(PREFIX))
    {
        s = &s[PREFIX.len()..];
    }
    loop {
        let t = s.trim().trim_matches(['"', '\'', '`']);
        if t.len() == s.len() {
            break;
        }
        s = t;
    }
    if s.is_empty() {
        return Err(t!("Pega el token antes de entrar."));
    }
    if s.chars().count() > MAX_TOKEN_CHARS {
        return Err(t!("Ese texto es demasiado largo para ser un token."));
    }
    if s.chars().any(char::is_control) {
        return Err(t!("El token contiene caracteres no válidos."));
    }
    Ok(s)
}

/// 1..=2000 characters (4000 with Nitro) and not only spaces. A leading
/// `@silent` is not sent, so it does not count.
pub fn check_message(text: &str) -> Result<(), &'static str> {
    let text = dl_core::rest::split_silent(text).1;
    if text.trim().is_empty() {
        return Err(t!("El mensaje está vacío."));
    }
    too_long(text)
}

/// The account's limit: 2000 characters, 4000 with Nitro.
fn too_long(text: &str) -> Result<(), &'static str> {
    let max = editor::limit().max(MAX_MESSAGE_CHARS);
    if text.chars().nth(max).is_none() {
        Ok(())
    } else if max > MAX_MESSAGE_CHARS {
        Err(t!("El mensaje supera los 4000 caracteres."))
    } else {
        Err(t!("El mensaje supera los 2000 caracteres."))
    }
}

/// Ids of rows still waiting for Discord look like `p12`.
pub fn is_pending_id(id: &str) -> bool {
    id.strip_prefix('p')
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Unix milliseconds encoded in a snowflake.
pub fn snowflake_ms(id: u64) -> u64 {
    (id >> 22) + DISCORD_EPOCH_MS
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Whether a message opens a new block (avatar, author and time).
/// `prev` is the previous message's (author id, unix ms).
pub fn group_start(prev: Option<(u64, u64)>, author: u64, ms: u64, is_reply: bool) -> bool {
    match prev {
        None => true,
        Some((a, t)) => is_reply || a != author || ms.saturating_sub(t) > GROUP_GAP_MS,
    }
}

/// Days since 1970-01-01 → (year, month, day). Howard Hinnant's algorithm.
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

/// Local time of a message: «HH:MM» for today (or when `short`), «ayer
/// HH:MM» or «DD/MM/AAAA HH:MM» otherwise.
pub fn format_time(ms: u64, now: u64, offset_min: i32, short: bool) -> String {
    const DAY: i64 = 86_400_000;
    let off = i64::from(offset_min) * 60_000;
    let local = ms as i64 + off;
    let today = (now as i64 + off).div_euclid(DAY);
    let day = local.div_euclid(DAY);
    let mins = local.rem_euclid(DAY) / 60_000;
    let hm = format!("{:02}:{:02}", mins / 60, mins % 60);
    if short || day == today {
        hm
    } else if day == today - 1 {
        tf!("ayer {}", hm)
    } else {
        let (y, m, d) = civil(day);
        format!("{} {hm}", dl_core::idioma::fecha(y, m.into(), d.into()))
    }
}

/// Up to three initials of a server name.
pub fn initials(name: &str) -> String {
    let s: String = name
        .split_whitespace()
        .filter_map(|w| w.chars().next())
        .flat_map(char::to_uppercase)
        .take(3)
        .collect();
    if s.is_empty() { "?".into() } else { s }
}

fn kind_name(k: ChannelKind) -> &'static str {
    match k {
        ChannelKind::Text => "text",
        ChannelKind::Voice => "voice",
        ChannelKind::Category => "category",
        ChannelKind::Dm | ChannelKind::GroupDm => "dm",
        ChannelKind::Announcement => "announcement",
        ChannelKind::Thread => "thread",
        ChannelKind::Forum => "forum",
    }
}

/// Channels whose messages this client can show.
pub fn is_openable(k: ChannelKind) -> bool {
    matches!(
        k,
        ChannelKind::Text
            | ChannelKind::Announcement
            | ChannelKind::Thread
            | ChannelKind::Dm
            | ChannelKind::GroupDm
    )
}

/// Unread state of a channel: (unread, mentions).
pub type ReadOf<'a> = &'a dyn Fn(&Channel) -> (bool, u32);

fn channel_item(c: &Channel, parent: Option<u64>, open: Option<u64>, read: ReadOf) -> ChannelItem {
    let name = display_line(&c.name);
    let (unread, mentions) = if c.kind == ChannelKind::Category {
        (false, 0)
    } else {
        read(c)
    };
    let initials_text: SharedString = if c.kind.is_private() {
        initials(&name).chars().take(2).collect::<String>().into()
    } else {
        SharedString::new()
    };
    ChannelItem {
        id: c.id.to_string().into(),
        name: if !dl_core::text::visible(&name) {
            t!("sin nombre").into()
        } else {
            name.into()
        },
        kind: kind_name(c.kind).into(),
        unread,
        mentions: i32::try_from(mentions).unwrap_or(i32::MAX),
        selected: Some(c.id) == open,
        depth: i32::from(c.kind == ChannelKind::Thread),
        parent: parent.map(|p| p.to_string()).unwrap_or_default().into(),
        avatar: slint::Image::default(),
        initials: initials_text,
        members: ModelRc::default(),
        in_call: false,
        ..ChannelItem::default()
    }
}

/// Discord's order: channels without category first, then each category
/// followed by its channels; inside a group, text before voice, then by
/// position. A parent that is not a known category counts as none.
///
/// Channels for which `visible` is false are left out; so is a category
/// whose children are all hidden (an empty category shows if it is
/// visible itself).
pub fn guild_channel_items(
    chs: &[Channel],
    open: Option<u64>,
    visible: &dyn Fn(u64) -> bool,
    read: ReadOf,
) -> Vec<ChannelItem> {
    let is_cat = |c: &&Channel| c.kind == ChannelKind::Category;
    let cats: Vec<&Channel> = {
        let mut v: Vec<&Channel> = chs.iter().filter(is_cat).collect();
        v.sort_by_key(|c| (c.position, c.id));
        v
    };
    let parent_of = |c: &Channel| c.parent_id.filter(|p| cats.iter().any(|k| k.id == *p));
    let children = |parent: Option<u64>| {
        chs.iter()
            .filter(move |c| !is_cat(c) && parent_of(c) == parent)
    };
    let group = |parent: Option<u64>| {
        let mut v: Vec<&Channel> = children(parent).filter(|c| visible(c.id)).collect();
        v.sort_by_key(|c| (c.kind == ChannelKind::Voice, c.position, c.id));
        v
    };
    let mut out = Vec::with_capacity(chs.len());
    out.extend(
        group(None)
            .into_iter()
            .map(|c| channel_item(c, None, open, read)),
    );
    for cat in &cats {
        let kids = group(Some(cat.id));
        let had_children = children(Some(cat.id)).next().is_some();
        let show = if had_children {
            !kids.is_empty()
        } else {
            visible(cat.id)
        };
        if !show {
            continue;
        }
        out.push(channel_item(cat, None, open, read));
        out.extend(
            kids.into_iter()
                .map(|c| channel_item(c, Some(cat.id), open, read)),
        );
    }
    out
}

/// A guild's channel list ([`guild_channel_items`]) with the visible
/// threads of each text, announcement or forum channel right below it, one
/// level deeper and in the same category. An archived thread is listed only
/// while it is the open one.
pub fn guild_rows(s: &Store, chs: &[Channel], open: Option<u64>, read: ReadOf) -> Vec<ChannelItem> {
    let items = guild_channel_items(chs, open, &|id| s.channel_visible(id), read);
    let open_thread = open
        .and_then(|id| s.thread(id))
        .filter(|t| t.archived && s.channel_visible(t.id));
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let parent = matches!(item.kind.as_str(), "text" | "announcement" | "forum")
            .then(|| item.id.parse::<u64>().ok())
            .flatten();
        let Some(parent) = parent else {
            out.push(item);
            continue;
        };
        let threads = s
            .visible_threads_of(parent)
            .chain(open_thread.filter(|t| t.parent_id == parent));
        let rows: Vec<ChannelItem> = threads.map(|t| thread_item(s, t, &item, open)).collect();
        out.push(item);
        out.extend(rows);
    }
    out
}

/// A thread or forum post under its parent row.
fn thread_item(s: &Store, t: &Thread, parent: &ChannelItem, open: Option<u64>) -> ChannelItem {
    let name = display_line(&t.name);
    ChannelItem {
        id: t.id.to_string().into(),
        name: if !dl_core::text::visible(&name) {
            t!("sin nombre").into()
        } else {
            name.into()
        },
        kind: "thread".into(),
        unread: s.unread(t.id),
        mentions: i32::try_from(s.mention_count(t.id)).unwrap_or(i32::MAX),
        selected: Some(t.id) == open,
        depth: parent.depth + 1,
        // Folding the category hides its threads too.
        parent: parent.parent.clone(),
        avatar: slint::Image::default(),
        initials: SharedString::new(),
        members: ModelRc::default(),
        in_call: false,
        ..ChannelItem::default()
    }
}

const THREAD_ARCHIVED: &str = "Este hilo está archivado";
const THREAD_LOCKED: &str = "Este hilo está bloqueado";

/// Why the composer is closed in `ch`: an archived or locked thread.
pub fn composer_lock(s: &Store, ch: u64) -> Option<&'static str> {
    let t = s.thread(ch)?;
    if t.archived {
        Some(t!(THREAD_ARCHIVED))
    } else if t.locked {
        Some(t!(THREAD_LOCKED))
    } else {
        None
    }
}

/// What a 403 on opening `ch` means for the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Denied {
    /// A late answer for a channel the user already left: nothing to show.
    Ignore,
    /// The channel the user chose: show «No tienes acceso».
    Notice,
    /// The automatic pick: try the next readable channel.
    TryNext,
}

/// `open` is the most recently requested channel, `auto_open` the one
/// picked automatically (if that is what is open).
pub fn denied_action(ch: u64, open: Option<u64>, auto_open: Option<u64>) -> Denied {
    if open != Some(ch) {
        Denied::Ignore
    } else if auto_open == Some(ch) {
        Denied::TryNext
    } else {
        Denied::Notice
    }
}

/// Text shown instead of the message list when nothing can be opened.
fn empty_text(sel: Option<Selection>) -> &'static str {
    match sel {
        Some(Selection::Dms) => t!(NO_DMS),
        _ => t!(NO_TEXT_CHANNELS),
    }
}

/// What the close button does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseAction {
    HideToTray,
    Quit,
}

/// Hiding needs a tray icon to come back from; without one, close quits.
pub fn close_action(tray_active: bool) -> CloseAction {
    if tray_active {
        CloseAction::HideToTray
    } else {
        CloseAction::Quit
    }
}

/// The channel the user is looking at: the open one, only while the
/// window is visible and focused.
pub fn focused_channel(visible: bool, has_focus: bool, open: Option<u64>) -> Option<u64> {
    if visible && has_focus { open } else { None }
}

/// DMs, most recent conversation first.
pub fn dm_channel_items(dms: &[Channel], open: Option<u64>, read: ReadOf) -> Vec<ChannelItem> {
    let mut v: Vec<&Channel> = dms.iter().collect();
    v.sort_by_key(|c| std::cmp::Reverse(c.last_message_id.unwrap_or(0)));
    v.into_iter()
        .map(|c| channel_item(c, None, open, read))
        .collect()
}

/// What to do with the open channel after a new READY (which empties the
/// message cache): load it again, or leave it if it can no longer be opened.
/// Never acknowledges: the app may be in the tray; `maybe_ack` does it when
/// the user is looking.
pub fn reopen_command(open: Option<u64>, can_open: impl Fn(u64) -> bool) -> Option<UiCommand> {
    open.filter(|ch| can_open(*ch))
        .map(|channel| UiCommand::OpenChannel { channel })
}

/// Views to redraw after a guild-wide update (READY_SUPPLEMENTAL,
/// GUILD_UPDATE): (channel list with its voice members and stage, voice panel).
pub fn views_after_guilds(selection: Option<Selection>, in_call: bool) -> (bool, bool) {
    (matches!(selection, Some(Selection::Guild(_))), in_call)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Selection {
    Dms,
    Guild(u64),
}

/// `read(sel)`: (any unread, mentions) of the DMs or of one guild.
pub fn server_items(
    guilds: &[Guild],
    selected: Option<Selection>,
    read: &dyn Fn(Selection) -> (bool, u32),
) -> Vec<ServerItem> {
    let count = |n: u32| i32::try_from(n).unwrap_or(i32::MAX);
    let mut out = Vec::with_capacity(guilds.len() + 1);
    let (unread, mentions) = read(Selection::Dms);
    out.push(ServerItem {
        id: DMS_ID.into(),
        initials: "MD".into(),
        name: t!("Mensajes directos").into(),
        unread,
        mentions: count(mentions),
        selected: selected == Some(Selection::Dms),
        ..Default::default()
    });
    out.extend(guilds.iter().map(|g| {
        let name = display_line(&g.name);
        let (unread, mentions) = read(Selection::Guild(g.id));
        ServerItem {
            id: g.id.to_string().into(),
            initials: initials(&name).into(),
            name: name.into(),
            unread,
            mentions: count(mentions),
            selected: selected == Some(Selection::Guild(g.id)),
            ..Default::default()
        }
    }));
    out
}

/// Markdown → spans for the UI. Mentions become `@nombre` (`@desconocido`
/// when the user is not known), channels `#nombre`, custom emoji an
/// `emoji-img` span with `:nombre:` as its text.
#[cfg(test)]
pub fn spans_from_markdown(
    content: &str,
    user: &dyn Fn(u64) -> Option<String>,
    channel: &dyn Fn(u64) -> Option<String>,
) -> Vec<(&'static str, String)> {
    let mut out = spans_and_emoji(content, user, channel, &mut Vec::new());
    if out.is_empty() {
        out.push(placeholder());
    }
    out
}

/// Shown for a message with nothing this client can draw.
fn placeholder() -> (&'static str, String) {
    ("emoji", t!("(contenido no compatible)").into())
}

/// Like [`spans_from_markdown`] without the placeholder; the ids of the
/// `emoji-img` spans are appended to `emoji`, in order.
fn spans_and_emoji(
    content: &str,
    user: &dyn Fn(u64) -> Option<String>,
    channel: &dyn Fn(u64) -> Option<String>,
    emoji: &mut Vec<u64>,
) -> Vec<(&'static str, String)> {
    markdown::parse(content)
        .into_iter()
        .map(|s| match s {
            Span::Text(t) => ("text", t.to_owned()),
            Span::Bold(t) => ("bold", t.to_owned()),
            Span::Italic(t) => ("italic", t.to_owned()),
            Span::Strike(t) => ("strike", t.to_owned()),
            Span::Code(t) => ("code", t.to_owned()),
            Span::CodeBlock { lang, code } => ("codeblock", messages::code_block(lang, code)),
            Span::Spoiler(t) => ("spoiler", t.to_owned()),
            // Con su id, para abrir su ficha.
            Span::UserMention(id) => (
                "mention",
                format!(
                    "@{}{}{id}",
                    user(id).unwrap_or_else(|| "desconocido".into()),
                    messages::LINK_SEP
                ),
            ),
            Span::ChannelMention(id) => (
                "mention",
                format!("#{}", channel(id).unwrap_or_else(|| "desconocido".into())),
            ),
            Span::RoleMention(id) => (
                "mention",
                format!("@{}", user(id).unwrap_or_else(|| "rol".into())),
            ),
            Span::CustomEmoji { name, id, .. } => {
                emoji.push(id);
                ("emoji-img", format!(":{name}:"))
            }
            Span::Link(t) => ("link", t.to_owned()),
        })
        .collect()
}

/// How a reaction is shown: unicode as is, custom `name:id` as `:name:`.
pub fn reaction_label(key: &str) -> String {
    match key.rsplit_once(':') {
        Some((name, id)) if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) => {
            format!(":{}:", name.trim_start_matches("a:"))
        }
        _ => key.to_owned(),
    }
}

/// At most one typing notice per channel every [`TYPING_INTERVAL`].
#[derive(Default)]
pub struct TypingThrottle {
    last: Vec<(u64, Instant)>,
}

impl TypingThrottle {
    pub fn allow(&mut self, channel: u64, now: Instant) -> bool {
        let fresh = |t: Instant| now.saturating_duration_since(t) < TYPING_INTERVAL;
        if let Some(e) = self.last.iter_mut().find(|e| e.0 == channel) {
            if fresh(e.1) {
                return false;
            }
            e.1 = now;
            return true;
        }
        self.last.retain(|e| fresh(e.1));
        self.last.push((channel, now));
        true
    }
}

// ------------------------------------------------------------------ images

/// Sides in logical pixels: server icon, DM list avatar
/// and inline custom emoji.
const SERVER_ICON_SIDE: u32 = 48;
const LIST_AVATAR_SIDE: u32 = 28;
const VOICE_AVATAR_SIDE: u32 = 20;
const RING_AVATAR_SIDE: u32 = 48;
/// Voice member names remembered between two message updates.
const MAX_NAMES: usize = 512;
const EMOJI_SIDE: u32 = 22;
/// Size asked from the CDN (it only serves powers of two); the decoder
/// then shrinks to the side shown.
const AVATAR_URL_SIZE: u32 = 64;
const EMOJI_URL_SIZE: u32 = 48;
/// Largest box of an image attachment or a big embed image.
pub const IMAGE_BOX: (u32, u32) = (400, 300);
/// Largest embed thumbnail.
pub const THUMB_BOX: (u32, u32) = (80, 80);
/// Embeds drawn per message; the rest become «+N más».
const MAX_EMBEDS_SHOWN: usize = 2;
/// Requests per key and channel opening: the first one and one retry.
const MAX_IMAGE_TRIES: u8 = 2;
/// A request without an answer by then counts as failed (the loader gives
/// up after 15 s, the queue adds a little).
const IMAGE_TTL: Duration = Duration::from_secs(30);
/// Command slots left free for the user's own actions.
const IMAGE_HEADROOM: usize = 16;
/// Wait before asking again for a request the full queue refused.
const REASK_SOON: Duration = Duration::from_secs(1);
/// Longest link handed to the browser.
const MAX_URL_CHARS: usize = 2048;

/// One image a row shows: what it is, where it comes from and the size it
/// is decoded at.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ImageReq {
    pub key: ImageKey,
    pub url: String,
    pub w: u32,
    pub h: u32,
}

impl ImageReq {
    fn command(&self) -> UiCommand {
        UiCommand::LoadImage {
            key: self.key.clone(),
            url: self.url.clone(),
            w: self.w,
            h: self.h,
        }
    }
}

/// Physical pixels for a logical side (at most 256).
fn scaled(side: u32, scale: f32) -> u32 {
    let scale = if scale.is_finite() {
        scale.clamp(1.0, 4.0)
    } else {
        1.0
    };
    ((side as f32 * scale).ceil() as u32).clamp(1, 256)
}

fn side_key(side: u32) -> u16 {
    u16::try_from(side).unwrap_or(u16::MAX)
}

pub fn avatar_req(user: u64, hash: Option<&str>, scale: f32) -> Option<ImageReq> {
    let side = scaled(visual::chat(), scale);
    let hash = hash?;
    Some(ImageReq {
        url: cdn::avatar(user, hash, side)?,
        key: ImageKey::Avatar(user, hash.into(), side_key(side)),
        w: side,
        h: side,
    })
}

fn list_avatar_req(user: u64, hash: &str, scale: f32) -> Option<ImageReq> {
    let side = scaled(visual::list(LIST_AVATAR_SIDE), scale);
    Some(ImageReq {
        url: cdn::avatar(user, hash, side)?,
        key: ImageKey::ListAvatar(user, hash.into(), side_key(side)),
        w: side,
        h: side,
    })
}

/// Avatar of a voice member (20 px) or of a caller in the ring window.
fn voice_avatar_req(user: u64, hash: &str, side: u32, scale: f32) -> Option<ImageReq> {
    let side = scaled(side, scale);
    Some(ImageReq {
        url: cdn::avatar(user, hash, side)?,
        key: ImageKey::VoiceAvatar(user, hash.into(), side_key(side)),
        w: side,
        h: side,
    })
}

fn guild_icon_req(guild: u64, hash: &str, scale: f32) -> Option<ImageReq> {
    guild_icon_side(guild, hash, SERVER_ICON_SIDE, scale)
}

fn guild_icon_side(guild: u64, hash: &str, side: u32, scale: f32) -> Option<ImageReq> {
    let side = scaled(side, scale);
    Some(ImageReq {
        url: cdn::guild_icon(guild, hash, AVATAR_URL_SIZE.max(side))?,
        key: ImageKey::GuildIcon(guild, side_key(side)),
        w: side,
        h: side,
    })
}

fn emoji_req(id: u64, scale: f32) -> Option<ImageReq> {
    emoji_req_side(id, EMOJI_SIDE, scale)
}

fn emoji_req_side(id: u64, side: u32, scale: f32) -> Option<ImageReq> {
    let side = scaled(side, scale);
    // Always the static picture: animated emoji show their first frame.
    Some(ImageReq {
        url: cdn::emoji(id, false, EMOJI_URL_SIZE.max(side))?,
        key: ImageKey::Emoji(id, side_key(side)),
        w: side,
        h: side,
    })
}

/// The box an image of `w`×`h` takes inside `max`, keeping its aspect
/// ratio, never enlarged; the whole `max` box when the size is unknown.
/// Reserved before the image loads, so the list does not jump.
pub fn attachment_box(w: Option<u32>, h: Option<u32>, max: (u32, u32)) -> (u32, u32) {
    let (Some(w), Some(h)) = (w.filter(|&w| w > 0), h.filter(|&h| h > 0)) else {
        return max;
    };
    let [w, h, mw, mh] = [w, h, max.0.max(1), max.1.max(1)].map(u64::from);
    let (bw, bh) = if w <= mw && h <= mh {
        (w, h)
    } else if w * mh >= h * mw {
        (mw, (h * mw + w / 2) / w)
    } else {
        ((w * mh + h / 2) / h, mh)
    };
    // Both are at most the max box, which fits u32.
    (bw.max(1) as u32, bh.max(1) as u32)
}

/// Request for a CDN picture shown in `max`: resized by the media proxy
/// when it can be, else the URL as is when `allowed` (the decoder shrinks
/// it). `None` off the allow list.
fn boxed_req(
    key: impl FnOnce(u16, u16) -> ImageKey,
    proxy_url: &str,
    w: Option<u32>,
    h: Option<u32>,
    max: (u32, u32),
    allowed: fn(&str) -> bool,
) -> Option<ImageReq> {
    if !allowed(proxy_url) {
        return None;
    }
    let (bw, bh) = attachment_box(w, h, max);
    let url = match (w, h) {
        (Some(w), Some(h)) => cdn::resized(proxy_url, bw, bh, w, h),
        _ => None,
    }
    .unwrap_or_else(|| proxy_url.to_owned());
    Some(ImageReq {
        key: key(side_key(bw), side_key(bh)),
        url,
        w: bw,
        h: bh,
    })
}

fn is_image_file(a: &Attachment) -> bool {
    let by_type = a
        .content_type
        .as_deref()
        .is_some_and(|t| t.starts_with("image/"));
    let ext = a
        .filename
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    by_type || matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp")
}

/// «512 B», «1,5 KB», «12,3 MB». Never «1024,0 KB»: what would round to
/// 1024 KB is shown in MB.
pub fn format_size(bytes: u32) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let kb = f64::from(bytes) / 1024.0;
    let (value, unit) = if (kb * 10.0).round() < 1024.0 * 10.0 {
        (kb, "KB")
    } else {
        (kb / 1024.0, "MB")
    };
    format!("{value:.1} {unit}").replace('.', ",")
}

/// An attachment as the UI shows it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct AttachmentData {
    pub placeholder: Option<[u8; 3]>,
    pub clip: Option<chat_video::Clip>,
    pub name: String,
    pub size: String,
    /// Original file, opened on click: https on the CDN, or empty.
    pub url: String,
    /// `Some` for a picture that can be loaded; its box is `w`×`h`.
    pub image: Option<ImageReq>,
    /// Hidden until clicked (`SPOILER_` file or spoiler media).
    pub spoiler: bool,
    /// Voice message: its player instead of a file card.
    pub voice: Option<voice_notes::VoiceData>,
    /// Where to get it from when it moves by itself (`chat_gif`).
    pub gif: Vec<String>,
    /// A picture that may join the mosaic: its own size (0×0: unknown).
    pub natural: Option<(u32, u32)>,
    /// Its place in the mosaic (`gallery`).
    pub tile: Option<gallery::Tile>,
    /// `image` is the blurred one until it is clicked (`privacy_ui`).
    pub blurred: bool,
}

impl AttachmentData {
    /// The GIF or the picture of a link, not a file of the message.
    fn is_link_picture(&self) -> bool {
        self.image.is_some() && self.clip.is_none() && self.natural.is_none()
    }
}

pub fn attachment_data(a: &Attachment) -> AttachmentData {
    if let Some(clip) = chat_video::attachment(a) {
        return clip;
    }
    let image = is_image_file(a)
        .then(|| {
            let src = if a.proxy_url.is_empty() {
                &a.url
            } else {
                &a.proxy_url
            };
            boxed_req(
                |w, h| ImageKey::Attachment(a.id, w, h),
                src,
                a.width,
                a.height,
                IMAGE_BOX,
                cdn::allowed,
            )
        })
        .flatten();
    AttachmentData {
        placeholder: a.placeholder.as_deref().and_then(photo_color::thumbhash),
        name: display_line(&a.filename),
        size: format_size(a.size),
        url: if cdn::allowed(&a.url) {
            a.url.to_string()
        } else {
            String::new()
        },
        image,
        spoiler: a.filename.starts_with("SPOILER_"),
        voice: voice_notes::voice_data(a),
        gif: chat_gif::attachment_sources(a),
        natural: Some((a.width.unwrap_or(0), a.height.unwrap_or(0))),
        ..Default::default()
    }
}

/// A link that may go to the system browser: http or https only (no
/// `file:`, `javascript:` or other schemes), with a host and no spaces,
/// quotes or control characters.
pub fn web_url_ok(url: &str) -> bool {
    let lower = url.get(..8).unwrap_or(url).to_ascii_lowercase();
    let rest = if lower.starts_with("https://") {
        &url[8..]
    } else if lower.starts_with("http://") {
        &url[7..]
    } else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    url.len() <= MAX_URL_CHARS
        && !host.is_empty()
        && !url.chars().any(|c| {
            c.is_control()
                || c.is_whitespace()
                || matches!(c, '"' | '\\' | '<' | '>' | '^' | '`' | '{' | '|' | '}')
        })
}

/// An embed as the UI shows it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct EmbedData {
    pub color: Option<u32>,
    pub provider: String,
    pub title: String,
    /// Title link; empty unless [`web_url_ok`].
    pub url: String,
    pub spans: Vec<(&'static str, String)>,
    /// One per `emoji-img` span, in order.
    pub emojis: Vec<Option<ImageReq>>,
    /// Thumbnail (≤ 80×80) and/or big image (≤ 400×300); a link preview
    /// never has both, a components v2 container may.
    pub thumb: Option<ImageReq>,
    pub big: Option<ImageReq>,
    /// Those two are blurred until they are clicked (`privacy_ui`).
    pub blurred: bool,
}

/// A link preview whose only picture goes big under the text, as Discord
/// shows a page with `twitter:card = summary_large_image`. It arrives as
/// `article`; a plain `link` keeps its thumbnail unless it is clearly a
/// banner. A bot's embed (`rich`) says itself which one it wants.
fn large_thumbnail(e: &Embed) -> bool {
    let Some((w, h)) = e.thumbnail.as_ref().and_then(|t| t.width.zip(t.height)) else {
        return false;
    };
    let (w, h) = (u64::from(w), u64::from(h));
    match e.kind.as_deref() {
        Some("article") => w >= 300 && w * 3 >= h * 4,
        Some("link") => w >= 600 && w * 2 >= h * 3,
        _ => false,
    }
}

pub fn embed_data(
    message: u64,
    index: u8,
    e: &Embed,
    user: &dyn Fn(u64) -> Option<String>,
    channel: &dyn Fn(u64) -> Option<String>,
    scale: f32,
) -> EmbedData {
    let mut ids = Vec::new();
    let mut spans = e
        .description
        .as_deref()
        .map(|d| messages::rich_spans(d, user, channel, &mut ids))
        .unwrap_or_default();
    messages::embed_extras(e, user, channel, &mut ids, &mut spans);
    let picture = |img: &Option<EmbedImage>, max: (u32, u32)| {
        let img = img.as_ref()?;
        let url = img.proxy_url.as_deref()?;
        let hash = crate::bridge::url_hash(url);
        boxed_req(
            |w, h| ImageKey::EmbedThumb(message, index, hash, w, h),
            url,
            img.width,
            img.height,
            max,
            cdn::allowed_embed_image,
        )
    };
    let mut big = picture(&e.image, IMAGE_BOX);
    if big.is_none() && large_thumbnail(e) {
        big = picture(&e.thumbnail, IMAGE_BOX);
    }
    let thumb = if big.is_some() {
        None
    } else {
        picture(&e.thumbnail, THUMB_BOX)
    };
    EmbedData {
        color: e.color.map(|c| c & 0x00FF_FFFF),
        // The author line of a bot embed matters more than the site name.
        provider: e
            .author
            .as_deref()
            .or(e.provider.as_deref())
            .map(display_line)
            .unwrap_or_default(),
        title: e.title.as_deref().map(display_line).unwrap_or_default(),
        url: e
            .url
            .as_deref()
            .filter(|u| web_url_ok(u))
            .map(str::to_owned)
            .unwrap_or_default(),
        spans,
        emojis: ids.into_iter().map(|id| emoji_req(id, scale)).collect(),
        thumb,
        big,
        blurred: false,
    }
}

/// Which images were asked for in the current channel opening, so a
/// failure is retried at most once and nothing is asked twice at a time.
#[derive(Default)]
pub struct ImageTracker {
    asked: HashMap<ImageKey, Ask>,
}

/// Image keys remembered at most across channel switches (I5).
const MAX_TRACKED: usize = 512;

struct Ask {
    tries: u8,
    /// Set while a request is out.
    since: Option<Instant>,
}

impl ImageTracker {
    /// `true` when `key` should be requested now (and records it).
    pub fn want(&mut self, key: &ImageKey, now: Instant) -> bool {
        match self.asked.get_mut(key) {
            None => {
                self.asked.insert(
                    key.clone(),
                    Ask {
                        tries: 1,
                        since: Some(now),
                    },
                );
                true
            }
            Some(a) => {
                if a.since
                    .is_some_and(|t| now.saturating_duration_since(t) < IMAGE_TTL)
                {
                    return false;
                }
                // Expired or failed: that try is spent.
                a.since = None;
                if a.tries >= MAX_IMAGE_TRIES {
                    return false;
                }
                a.tries += 1;
                a.since = Some(now);
                true
            }
        }
    }

    /// The request could not even be queued: as if never asked.
    pub fn unsent(&mut self, key: &ImageKey) {
        self.give_back(key);
    }

    /// The image arrived (it is in the cache now).
    pub fn loaded(&mut self, key: &ImageKey) {
        self.asked.remove(key);
    }

    /// The network thread reported a failure.
    pub fn failed(&mut self, key: &ImageKey) {
        if let Some(a) = self.asked.get_mut(key) {
            a.since = None;
        }
    }

    /// Decoded but dropped by the UI inbox: may be asked again, and that
    /// does not count as a failure.
    pub fn dropped(&mut self, key: &ImageKey) {
        self.give_back(key);
    }

    fn give_back(&mut self, key: &ImageKey) {
        if let Some(a) = self.asked.get_mut(key) {
            a.since = None;
            a.tries = a.tries.saturating_sub(1);
            if a.tries == 0 {
                self.asked.remove(key);
            }
        }
    }

    /// A channel was opened: an image that failed before gets exactly one
    /// more request. Requests of the old channel were dropped by the
    /// loader, so they start afresh; global ones still out keep their mark,
    /// so they are not asked twice.
    pub fn new_channel(&mut self) {
        self.asked.retain(|k, a| {
            if a.since.is_some() {
                return k.is_global();
            }
            a.tries = MAX_IMAGE_TRIES - 1;
            true
        });
        // I5: failed keys of channels long left must not pile up. Past the
        // bound, failed images of rows (not lists) are forgotten: shown
        // again they simply get their two tries back.
        if self.asked.len() > MAX_TRACKED {
            self.asked.retain(|k, a| a.since.is_some() || k.is_global());
        }
        if self.asked.len() > MAX_TRACKED {
            self.asked.retain(|_, a| a.since.is_some());
        }
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.asked.len()
    }

    /// Some request is still out and may still answer. Requests older
    /// than [`IMAGE_TTL`] count as lost: a row off screen never asks them
    /// again, so they must not keep the reask timer waking up.
    pub fn in_flight(&self, now: Instant) -> bool {
        self.asked.values().any(|a| {
            a.since
                .is_some_and(|t| now.saturating_duration_since(t) < IMAGE_TTL)
        })
    }
}

/// What to request for the rows with these ids: images not cached
/// (`cached`) that the tracker lets through. Rows off screen ask nothing.
pub fn visible_requests<'a>(
    rows: &'a [RowData],
    shown: &[&str],
    cached: &dyn Fn(&ImageKey) -> bool,
    tracker: &mut ImageTracker,
    now: Instant,
) -> Vec<&'a ImageReq> {
    let mut out = Vec::new();
    // build_rows conserva el orden numérico de Discord y añade p<secuencia>
    // al final. Comparar longitud y dígitos evita convertir cada id a u64.
    fn order(id: &str) -> (bool, usize, &str) {
        (id.starts_with('p'), id.len(), id)
    }
    for (n, &id) in shown.iter().enumerate() {
        if shown[..n].contains(&id) {
            continue;
        }
        let Ok(index) = rows.binary_search_by(|r| order(&r.id).cmp(&order(id))) else {
            continue;
        };
        let row = &rows[index];
        for req in row.images() {
            if !cached(&req.key)
                && !out.iter().any(|r: &&ImageReq| r.key == req.key)
                && tracker.want(&req.key, now)
            {
                out.push(req);
            }
        }
    }
    out
}

/// Which channels each cached image belongs to, so the images of a
/// channel whose messages left the Store are freed (global keys are never
/// listed).
#[derive(Default)]
pub struct ImageOwners(HashMap<ImageKey, Vec<u64>>);

impl ImageOwners {
    pub fn add(&mut self, key: &ImageKey, channel: u64) {
        if key.is_global() {
            return;
        }
        let owners = self.0.entry(key.clone()).or_default();
        if !owners.contains(&channel) {
            owners.push(channel);
        }
    }

    /// Forgets channels for which `emptied` is true; returns the keys no
    /// channel holds any more.
    pub fn release(&mut self, emptied: &dyn Fn(u64) -> bool) -> Vec<ImageKey> {
        let mut freed = Vec::new();
        self.0.retain(|k, owners| {
            owners.retain(|&ch| !emptied(ch));
            if owners.is_empty() {
                freed.push(k.clone());
                false
            } else {
                true
            }
        });
        freed
    }

    /// Drops the keys `keep` rejects (evicted from the cache).
    pub fn prune(&mut self, keep: &dyn Fn(&ImageKey) -> bool) {
        self.0.retain(|k, _| keep(k));
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }
}

fn slint_color(rgb: u32) -> slint::Color {
    let [_, r, g, b] = rgb.to_be_bytes();
    slint::Color::from_rgb_u8(r, g, b)
}

// -------------------------------------------------------------- message rows

/// A message the user sent that Discord has not echoed back yet.
#[derive(Debug, Clone)]
pub struct Pending {
    pub seq: u64,
    pub channel: u64,
    pub content: String,
    pub reply_to: Option<u64>,
    pub sent_ms: u64,
    pub at: Instant,
    /// Id Discord gave the message (from the REST response), if known.
    pub message: Option<u64>,
    /// Discord refused it, or no answer came within [`PENDING_TTL`]: the
    /// row stays with «Reintentar», «Editar» and «Descartar» (I14).
    pub failed: bool,
    /// Its request has not answered yet (Sent or SendFailed): a retry
    /// could send it twice, so it waits.
    pub awaiting: bool,
}

/// «Reintentar» only once the last request for the row has finished.
pub fn can_retry(p: &Pending) -> bool {
    p.failed && !p.awaiting
}

/// The answer to the request of `seq`: `Ok(id)` sent (even after the
/// 60 s mark: the row is sent, not failed), `Err` refused or timed out.
/// Returns whether a row changed.
pub fn settle_pending(
    pending: &mut Vec<Pending>,
    seq: u64,
    answer: Result<Option<u64>, ()>,
) -> bool {
    let Some(p) = pending.iter_mut().find(|p| p.seq == seq) else {
        return false;
    };
    p.awaiting = false;
    match answer {
        Ok(message) => {
            p.message = message;
            p.failed = false;
            p.at = Instant::now();
            true
        }
        Err(()) => {
            // Already marked by the timer or not: retry is now allowed.
            fail_pending(pending, seq);
            true
        }
    }
}

/// Failed rows kept at most (oldest go first).
pub const MAX_FAILED: usize = 20;

/// Marks `seq` failed; returns whether a row changed. Keeps at most
/// [`MAX_FAILED`] failed rows.
pub fn fail_pending(pending: &mut Vec<Pending>, seq: u64) -> bool {
    let Some(p) = pending.iter_mut().find(|p| p.seq == seq && !p.failed) else {
        return false;
    };
    p.failed = true;
    trim_failed(pending);
    true
}

fn trim_failed(pending: &mut Vec<Pending>) {
    let mut failed = pending.iter().filter(|p| p.failed).count();
    pending.retain(|p| {
        if p.failed && failed > MAX_FAILED {
            failed -= 1;
            return false;
        }
        true
    });
}

/// Pending rows past [`PENDING_TTL`] without an answer become failed; a
/// row whose id Discord already gave is dropped (it was sent; the echo
/// will show it). Returns whether anything changed.
pub fn expire_pending(pending: &mut Vec<Pending>, now: Instant) -> bool {
    let mut changed = false;
    pending.retain_mut(|p| {
        if p.failed || now.saturating_duration_since(p.at) <= PENDING_TTL {
            return true;
        }
        changed = true;
        if p.message.is_some() {
            return false;
        }
        p.failed = true;
        true
    });
    trim_failed(pending);
    changed
}

/// Everything a `MessageItem` shows, in owned form: hashable, so unchanged
/// rows are not rebuilt.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RowData {
    /// Stable identity in the list (a confirmed pending row keeps its key).
    pub key: String,
    pub id: String,
    pub author_id: u64,
    pub author: String,
    pub time: String,
    pub spans: Vec<(&'static str, String)>,
    pub edited: bool,
    pub reply_to: String,
    pub reply_avatar: Option<Box<ImageReq>>,
    pub reactions: Vec<ReactionData>,
    pub group_start: bool,
    pub mentions_me: bool,
    pub pending: bool,
    pub failed: bool,
    pub mine: bool,
    pub initials: String,
    pub avatar: Option<ImageReq>,
    /// One per `emoji-img` span, in order.
    pub emojis: Vec<Option<ImageReq>>,
    pub attachments: Vec<AttachmentData>,
    /// At most [`MAX_EMBEDS_SHOWN`]; `more_embeds` counts the rest.
    pub embeds: Vec<EmbedData>,
    pub more_embeds: u32,
    /// Bit `i` set when the `i`-th of [`RowData::images`] is cached, so a
    /// row is rebuilt when one of its images arrives.
    pub loaded: u64,
    /// Exact date and time, shown on hover over the time.
    pub time_full: String,
    /// First unread message when the channel was opened: «Nuevos» above.
    pub new_marker: bool,
    pub day_label: String,
    pub earlier_unread: bool,
    /// Bot buttons and menus, under the attachments and embeds.
    pub controls: Vec<(&'static str, String)>,
    /// Invitaciones de su texto, con su tarjeta (`invites::dress`).
    pub invites: Vec<invites::InviteData>,
    /// Canción o lista compartida desde LilyMusic.
    pub music: Vec<rich::lily::Note>,
}

/// A reaction as the UI shows it. `key` is Discord's (unicode or
/// `name:id`), carried to the click so homonymous custom emoji never mix
/// (M3); `image` is the custom emoji's picture.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ReactionData {
    pub key: String,
    pub label: String,
    pub count: u32,
    pub me: bool,
    pub image: Option<ImageReq>,
}

/// Side of a reaction's custom emoji.
const REACTION_EMOJI_SIDE: u32 = 16;

/// Id of a custom emoji key `name:id` (or `a:name:id`).
pub fn custom_emoji_id(key: &str) -> Option<u64> {
    let (_, id) = key.rsplit_once(':')?;
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
        .then(|| id.parse().ok())
        .flatten()
}

pub fn reaction_data(key: &str, count: u32, me: bool, scale: f32) -> ReactionData {
    ReactionData {
        key: key.to_owned(),
        label: reaction_label(key),
        count,
        me,
        image: custom_emoji_id(key).and_then(|id| emoji_req_side(id, REACTION_EMOJI_SIDE, scale)),
    }
}

/// Images of a row, looked up while building its `MessageItem`.
pub type ImageLookup<'a> = &'a mut dyn FnMut(&ImageKey) -> Option<slint::Image>;

fn span_items(
    spans: &[(&'static str, String)],
    emojis: &[Option<ImageReq>],
    img: ImageLookup,
) -> ModelRc<SpanItem> {
    let mut emojis = emojis.iter();
    let v: Vec<SpanItem> = spans
        .iter()
        .map(|(k, t)| {
            // A link button carries «label␟url» and a mention «@name␟id»;
            // the rest have no URL.
            let (text, url) = match *k {
                "codeblock" => messages::split_code(t),
                "button-link" | "mention" => t.split_once(messages::LINK_SEP).unwrap_or((t, "")),
                _ => (t.as_str(), ""),
            };
            SpanItem {
                kind: (*k).into(),
                text: text.into(),
                url: url.into(),
                image: if *k == "emoji-img" {
                    emojis
                        .next()
                        .and_then(Option::as_ref)
                        .and_then(|r| img(&r.key))
                        .unwrap_or_default()
                } else {
                    slint::Image::default()
                },
            }
        })
        .collect();
    ModelRc::new(VecModel::from(v))
}

fn image_of(req: Option<&ImageReq>, img: ImageLookup) -> slint::Image {
    req.and_then(|r| img(&r.key)).unwrap_or_default()
}

fn side(req: Option<&ImageReq>, f: fn(&ImageReq) -> u32) -> i32 {
    req.map_or(0, |r| i32::try_from(f(r)).unwrap_or(0))
}

impl RowData {
    fn fingerprint(&self) -> u64 {
        let mut h = DefaultHasher::new();
        self.hash(&mut h);
        h.finish()
    }

    /// Every image the row shows, in a fixed order.
    pub fn images(&self) -> impl Iterator<Item = &ImageReq> {
        self.avatar
            .iter()
            .chain(self.reply_avatar.as_deref())
            .chain(self.emojis.iter().flatten())
            .chain(self.attachments.iter().filter_map(|a| a.image.as_ref()))
            .chain(self.embeds.iter().flat_map(|e| {
                e.emojis
                    .iter()
                    .flatten()
                    .chain(e.thumb.iter())
                    .chain(e.big.iter())
            }))
            .chain(self.reactions.iter().filter_map(|r| r.image.as_ref()))
            .chain(self.invites.iter().flat_map(|i| i.images()))
    }

    /// Links a click on this row may open.
    fn links(&self) -> impl Iterator<Item = &str> {
        let text_links = self
            .spans
            .iter()
            .chain(self.controls.iter())
            .chain(self.embeds.iter().flat_map(|e| e.spans.iter()))
            .filter_map(|(k, t)| match *k {
                "link" => Some(t.as_str()),
                "button-link" => t.split_once(messages::LINK_SEP).map(|(_, u)| u),
                _ => None,
            });
        self.attachments
            .iter()
            .map(|a| a.url.as_str())
            .chain(self.embeds.iter().map(|e| e.url.as_str()))
            .chain(text_links)
            .filter(|u| !u.is_empty())
    }

    /// What a click on a blurred picture uncovers: this message.
    fn reveal(&self, blurred: bool) -> SharedString {
        if blurred {
            self.id.as_str().into()
        } else {
            SharedString::default()
        }
    }

    /// The text a link is shown with, when it is not the address itself.
    fn link_label(&self, url: &str) -> Option<&str> {
        self.spans
            .iter()
            .chain(self.controls.iter())
            .chain(self.embeds.iter().flat_map(|e| e.spans.iter()))
            .filter(|(k, _)| *k == "button-link")
            .filter_map(|(_, t)| t.split_once(messages::LINK_SEP))
            .find_map(|(label, u)| (u == url).then_some(label))
    }

    /// Fills `loaded` from what `cached` has.
    pub fn mark_loaded(&mut self, cached: &mut dyn FnMut(&ImageKey) -> bool) {
        let mut mask = 0u64;
        for (i, req) in self.images().enumerate().take(64) {
            if cached(&req.key) {
                mask |= 1 << i;
            }
        }
        self.loaded = mask;
    }

    pub fn to_item(&self, img: ImageLookup) -> MessageItem {
        let spans = span_items(&self.spans, &self.emojis, img);
        // The mosaic goes last in `attachments`: both models keep its order.
        let mut gallery: Vec<AttachmentItem> = Vec::new();
        let gallery_h = gallery::height(&self.attachments);
        let attachments = if self.attachments.is_empty() {
            ModelRc::default()
        } else {
            let mut v: Vec<AttachmentItem> = self
                .attachments
                .iter()
                .enumerate()
                .map(|(i, a)| AttachmentItem {
                    photo_color: photo_color::get(a),
                    gif: if a.gif.is_empty() {
                        SharedString::default()
                    } else {
                        slint::format!("{}/{i}", self.id)
                    },
                    x: a.tile.map_or(0, |t| i32::from(t.x)),
                    y: a.tile.map_or(0, |t| i32::from(t.y)),
                    more: a.tile.map_or(0, |t| i32::from(t.more)),
                    name: a.name.as_str().into(),
                    size: a.size.as_str().into(),
                    url: a.url.as_str().into(),
                    is_image: a.image.is_some() && a.clip.is_none(),
                    clip: a.clip.map_or(0, |v| v.kind as i32),
                    duration: a
                        .clip
                        .filter(|v| v.duration > 0)
                        .map_or_else(SharedString::default, |v| {
                            chat_video::clock(v.duration).into()
                        }),
                    spoiler: a.spoiler,
                    reveal: self.reveal(a.blurred),
                    w: a.tile
                        .map_or_else(|| side(a.image.as_ref(), |r| r.w), |t| i32::from(t.w)),
                    h: a.tile
                        .map_or_else(|| side(a.image.as_ref(), |r| r.h), |t| i32::from(t.h)),
                    image: image_of(a.image.as_ref(), img),
                    voice: a
                        .voice
                        .as_ref()
                        .map(|v| voice_notes::wave_path(&v.wave[..]).into())
                        .unwrap_or_default(),
                    voice_id: a
                        .voice
                        .as_ref()
                        .map(|v| slint::format!("{}", v.id))
                        .unwrap_or_default(),
                    voice_len: a
                        .voice
                        .as_ref()
                        .map(|v| voice_notes::clock(v.ms).into())
                        .unwrap_or_default(),
                })
                .collect();
            let plain = self.attachments.iter().take_while(|a| a.tile.is_none());
            gallery = v.split_off(plain.count());
            gallery.retain(|t| t.w > 0);
            ModelRc::new(VecModel::from(v))
        };
        let embeds = if self.embeds.is_empty() {
            ModelRc::default()
        } else {
            let v: Vec<EmbedItem> = self
                .embeds
                .iter()
                .map(|e| EmbedItem {
                    has_color: e.color.is_some(),
                    color: slint_color(e.color.unwrap_or(0)),
                    provider: e.provider.as_str().into(),
                    title: e.title.as_str().into(),
                    url: e.url.as_str().into(),
                    spans: if e.spans.is_empty() {
                        ModelRc::default()
                    } else {
                        span_items(&e.spans, &e.emojis, img)
                    },
                    thumb: image_of(e.thumb.as_ref(), img),
                    thumb_w: side(e.thumb.as_ref(), |r| r.w),
                    thumb_h: side(e.thumb.as_ref(), |r| r.h),
                    big: image_of(e.big.as_ref(), img),
                    big_w: side(e.big.as_ref(), |r| r.w),
                    big_h: side(e.big.as_ref(), |r| r.h),
                    reveal: self.reveal(e.blurred),
                })
                .collect();
            ModelRc::new(VecModel::from(v))
        };
        let reactions = if self.reactions.is_empty() {
            ModelRc::default()
        } else {
            let v: Vec<ReactionItem> = self
                .reactions
                .iter()
                .map(|r| ReactionItem {
                    key: r.key.as_str().into(),
                    emoji: r.label.as_str().into(),
                    count: i32::try_from(r.count).unwrap_or(i32::MAX),
                    me: r.me,
                    image: image_of(r.image.as_ref(), img),
                })
                .collect();
            ModelRc::new(VecModel::from(v))
        };
        MessageItem {
            plugin_author_color: crate::plugins::author_color(self),
            name_style: names::look(self.author_id),
            id: self.id.as_str().into(),
            author: self.author.as_str().into(),
            time: self.time.as_str().into(),
            spans,
            edited: self.edited,
            reply_to: self.reply_to.as_str().into(),
            reply_avatar: image_of(self.reply_avatar.as_deref(), img),
            reactions,
            group_start: self.group_start,
            mentions_me: self.mentions_me,
            pending: self.pending,
            failed: self.failed,
            mine: self.mine,
            avatar: image_of(self.avatar.as_ref(), img),
            initials: self.initials.as_str().into(),
            attachments,
            embeds,
            more_embeds: i32::try_from(self.more_embeds).unwrap_or(i32::MAX),
            time_full: self.time_full.as_str().into(),
            new_marker: self.new_marker,
            day_label: self.day_label.as_str().into(),
            earlier_unread: self.earlier_unread,
            controls: if self.controls.is_empty() {
                ModelRc::default()
            } else {
                span_items(&self.controls, &[], img)
            },
            gallery: if gallery.is_empty() {
                ModelRc::default()
            } else {
                ModelRc::new(VecModel::from(gallery))
            },
            gallery_h,
            invites: if self.invites.is_empty() {
                ModelRc::default()
            } else {
                let v: Vec<_> = self.invites.iter().map(|i| i.item(img)).collect();
                ModelRc::new(VecModel::from(v))
            },
            music: if self.music.is_empty() {
                ModelRc::default()
            } else {
                let v: Vec<_> = self.music.iter().map(|n| n.item(&self.id)).collect();
                ModelRc::new(VecModel::from(v))
            },
        }
    }
}

/// Display name of a channel; a hidden one is never named.
fn channel_name(store: &Store, id: u64) -> Option<String> {
    if !store.channel_visible(id) {
        return Some(HIDDEN_CHANNEL.into());
    }
    store.channel_ref(id).map(|c| display_line(c.name))
}

/// Name of the open conversation, for its header and the editor. A DM whose
/// name draws nothing goes by the other person's `display_name`.
fn open_title(store: &Store, id: u64) -> String {
    let name = channel_name(store, id).unwrap_or_default();
    if dl_core::text::visible(&name) {
        return name;
    }
    store
        .dm(id)
        .and_then(|d| d.recipients().first())
        .map_or(name, |u| display_line(u.display_name()))
}

/// Display name of user `id` as seen from channel `open` (in `guild`):
/// ourselves, the guild's member cache (op 8 profiles), the other side of
/// a DM, or the newest message of theirs in the open channel (M9).
pub fn user_name(store: &Store, guild: Option<u64>, open: Option<u64>, id: u64) -> Option<String> {
    if let Some((name, _)) = guild.and_then(|g| store.user_display(g, id)) {
        return Some(display_line(&name));
    }
    let me = store.me();
    if id == me.id {
        return Some(display_line(me.display_name()));
    }
    if let Some(c) = store
        .dms()
        .iter()
        .find(|c| c.dm_avatar().is_some_and(|a| a.0 == id))
    {
        return Some(display_line(&c.name));
    }
    let author = open.and_then(|ch| {
        store
            .messages(ch)
            .iter()
            .rev()
            .find(|m| m.author.id == id)
            .map(|m| display_line(m.author.display_name()))
    });
    author.or_else(|| group_member(store, id).map(|u| display_line(u.display_name())))
}

/// Alguien de uno de nuestros grupos de MD.
fn group_member(store: &Store, id: u64) -> Option<&User> {
    let mut people = store.dms().iter().flat_map(|c| c.recipients());
    people.find(|u| u.id == id)
}

/// A user's display name and avatar hash.
pub type UserInfo = (String, Option<CompactString>);

/// Name and avatar hash of a user, for voice members and callers: the
/// guild profile that came with the voice state, else what the Store
/// knows (me, a DM partner, the author of a cached message in `guild` or
/// the DMs).
pub fn user_info(
    store: &Store,
    user: u64,
    guild: Option<u64>,
) -> Option<(String, Option<CompactString>)> {
    if let Some((name, hash)) = guild.and_then(|g| store.user_display(g, user)) {
        return Some((display_line(&name), hash));
    }
    let me = store.me();
    if me.id == user {
        return Some((display_line(me.display_name()), me.avatar.clone()));
    }
    let guild_channels = guild
        .and_then(|g| store.guilds().iter().find(|x| x.id == g))
        .map(|g| g.channels.as_slice())
        .unwrap_or_default();
    let author = guild_channels.iter().chain(store.dms()).find_map(|c| {
        store
            .messages(c.id)
            .iter()
            .rev()
            .find(|m| m.author.id == user)
    });
    if let Some(m) = author {
        return Some((
            display_line(m.author.display_name()),
            m.author.avatar.clone(),
        ));
    }
    store
        .dms()
        .iter()
        .find(|d| d.dm_avatar().is_some_and(|(u, _)| *u == user))
        .map(|d| (display_line(&d.name), d.dm_avatar().map(|a| a.1.clone())))
        .or_else(|| {
            group_member(store, user).map(|u| (display_line(u.display_name()), u.avatar.clone()))
        })
}

/// Names and avatar hashes of voice members per guild and user (`None`:
/// not found), so a speaking change does not scan the cached messages
/// again. Bounded: busy servers churn through many members.
#[derive(Default)]
pub struct VoiceNames(HashMap<(u64, u64), Option<UserInfo>>);

impl VoiceNames {
    pub fn get(&mut self, store: &Store, guild: u64, user: u64) -> Option<UserInfo> {
        if self.0.len() > MAX_NAMES {
            self.0.clear();
        }
        self.0
            .entry((guild, user))
            .or_insert_with(|| user_info(store, user, Some(guild)))
            .clone()
    }

    /// A `VoiceStates` update for `users` of `guild`. Their guild profile
    /// (cheap) is read again, since a VOICE_STATE_UPDATE may bring a new
    /// one; with `changed` (the list changed) the whole lookup is redone.
    /// `true` if a name or avatar shown changed.
    pub fn refresh(
        &mut self,
        store: &Store,
        guild: u64,
        users: impl Iterator<Item = u64>,
        changed: bool,
    ) -> bool {
        let mut renamed = false;
        for user in users {
            let fresh = match store.user_display(guild, user) {
                Some((name, hash)) => Some((display_line(&name), hash)),
                None if changed => user_info(store, user, Some(guild)),
                None => continue,
            };
            // Not cached: not shown yet, `get` looks it up when it is.
            if let Some(old) = self.0.get_mut(&(guild, user))
                && *old != fresh
            {
                *old = fresh;
                renamed = true;
            }
        }
        renamed
    }

    /// Profiles of `guild` arrived (GUILD_MEMBERS_CHUNK after our op 8):
    /// the cached names of that guild, also «Alguien», are read again.
    /// `true` if one shown changed.
    pub fn refresh_guild(&mut self, store: &Store, guild: u64) -> bool {
        let mut renamed = false;
        for (&(g, user), old) in self.0.iter_mut() {
            if g != guild {
                continue;
            }
            let fresh = user_info(store, user, Some(guild));
            if *old != fresh {
                *old = fresh;
                renamed = true;
            }
        }
        renamed
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }
}

/// Do Not Disturb: incoming calls do not play the ring tone.
pub fn dnd(store: &Store) -> bool {
    store.my_status() == "dnd"
}

/// The last `VoiceStates` list of each voice channel: who speaks (only
/// the call we are in has rings) and whether anything changed since.
/// Bounded: channels whose list is empty are dropped.
#[derive(Default)]
pub struct Speaking(HashMap<u64, Vec<(u64, bool, bool, bool)>>);

impl Speaking {
    /// From a `VoiceStates` update; `true` if the list (members, rings,
    /// mute or deaf) changed, i.e. the channel list must be redrawn.
    pub fn set(&mut self, channel: u64, users: &[(u64, bool, bool, bool)]) -> bool {
        let before = self.0.get(&channel).map(Vec::as_slice).unwrap_or_default();
        if before == users {
            return false;
        }
        if users.is_empty() {
            self.0.remove(&channel);
        } else {
            self.0.insert(channel, users.to_vec());
        }
        true
    }

    pub fn is(&self, channel: u64, user: u64) -> bool {
        self.0
            .get(&channel)
            .is_some_and(|v| v.iter().any(|u| u.0 == user && u.1))
    }

    pub fn clear(&mut self, channel: u64) {
        self.0.remove(&channel);
    }
}

/// `VoiceConnected` into the panel. Moved by the server (B-2): our
/// session no longer sends the old channel's list, so its rings go now.
pub fn voice_connected(panel: &mut VoicePanel, speaking: &mut Speaking, update: &UiUpdate) {
    if let UiUpdate::VoiceConnected { channel, .. } = update
        && let Some(old) = crate::call::moved_from(panel.channel, *channel)
    {
        speaking.clear(old);
    }
    panel.apply(update);
}

/// Read state of a channel, for the lists.
fn read_of(store: &Store, c: &Channel) -> (bool, u32) {
    (store.channel_unread(c), store.mention_count(c.id))
}

fn server_read(store: &Store, sel: Selection) -> (bool, u32) {
    match sel {
        Selection::Dms => store.dms_unread(),
        Selection::Guild(g) => store.guild_unread(g, now_ms()),
    }
}

/// Drops pending rows Discord already echoed or that are too old. A row
/// whose message id is known (REST answered) waits for exactly that id;
/// otherwise the echo is the first message from me with the same text, sent
/// after it, that no other row claimed (`taken`: ids already confirmed, and
/// ids other pending rows wait for). Returns (message id, pending key) for
/// each confirmation.
pub fn confirm_pending(
    pending: &mut Vec<Pending>,
    msgs: &[Message],
    me: u64,
    taken: &[u64],
) -> Vec<(u64, String)> {
    let mut used: Vec<u64> = taken.to_vec();
    used.extend(pending.iter().filter_map(|p| p.message));
    let mut confirmed = Vec::new();
    pending.retain(|p| {
        let hit = match p.message {
            Some(id) => msgs.iter().find(|m| m.id == id),
            None => msgs.iter().find(|m| {
                m.channel_id == p.channel
                    && m.author.id == me
                    && !used.contains(&m.id)
                    && snowflake_ms(m.id) + 5_000 >= p.sent_ms
                    && m.content.trim() == dl_core::rest::split_silent(&p.content).1.trim()
            }),
        };
        match hit {
            Some(m) => {
                used.push(m.id);
                confirmed.push((m.id, format!("p{}", p.seq)));
                false
            }
            None => true,
        }
    });
    confirmed
}

fn role_name(store: &Store, guild: u64, id: u64) -> Option<String> {
    let roles = store.guild_roles(guild);
    roles.iter().find(|r| r.0 == id).map(|r| display_line(r.1))
}

/// A quién se responde y qué decía: del mensaje `id` si está cargado o, si
/// no, de la copia que Discord manda con la respuesta.
fn reply_line(
    store: &Store,
    guild: Option<u64>,
    id: u64,
    msgs: &[Message],
    quoted: Option<&dl_core::message_extra::Quoted>,
    user: &dyn Fn(u64) -> Option<String>,
    chan: &dyn Fn(u64) -> Option<String>,
) -> String {
    use crate::compose::{Mentions, Named, collapse};
    let (author, text) = match (
        msgs.binary_search_by_key(&id, |m| m.id)
            .ok()
            .map(|i| &msgs[i]),
        quoted,
    ) {
        (Some(x), _) => (&x.author, dl_core::message_extra::quote(x)),
        (None, Some(q)) if store.is_blocked(q.author.id) => return t!("Mensaje bloqueado").into(),
        (None, Some(q)) => (&q.author, q.text.clone()),
        (None, None) => return t!("El mensaje original no está disponible").into(),
    };
    let name = |n: Named| match n {
        Named::User(id) => user(id),
        Named::Channel(id) => chan(id),
    };
    let text = collapse(&text, &name, &mut Mentions::default());
    format!(
        "@{}  {}",
        display_line(&store.user_look(guild, author).0),
        dl_core::text::preview(&text)
    )
}

/// Rows for the open channel: cached messages, then this channel's pending
/// ones. `aliases` maps confirmed message ids to the pending row key.
pub fn build_rows(
    store: &Store,
    channel: u64,
    pending: &[Pending],
    aliases: &[(u64, String)],
    now: u64,
    offset_min: i32,
    scale: f32,
) -> Vec<RowData> {
    let msgs = store.messages(channel);
    let me = store.me();
    let guild = store.channel_ref(channel).and_then(|c| c.guild);
    let known = |id: u64| user_name(store, guild, Some(channel), id);
    let chan = |id: u64| channel_name(store, id);
    let reply_avatar = |id, quoted: Option<&dl_core::message_extra::Quoted>| {
        let user = msgs
            .binary_search_by_key(&id, |m| m.id)
            .ok()
            .map(|i| &msgs[i].author)
            .or_else(|| quoted.map(|q| &q.author))?;
        if store.is_blocked(user.id) {
            return None;
        }
        let (_, hash) = store.user_look(guild, user);
        let hash = hash.as_deref()?;
        let side = scaled(16, scale);
        Some(Box::new(ImageReq {
            url: cdn::avatar(user.id, hash, side)?,
            key: ImageKey::Avatar(user.id, hash.into(), side_key(side)),
            w: side,
            h: side,
        }))
    };
    let mut rows = Vec::with_capacity(msgs.len() + pending.len());
    let mut prev: Option<(u64, u64)> = None;
    for m in msgs {
        if crate::plugins::hide_message(store, m) {
            continue;
        }
        let ms = snowflake_ms(m.id);
        let day_label = messages::day_label(prev, ms, now, offset_min);
        let start =
            !day_label.is_empty() || group_start(prev, m.author.id, ms, m.referenced_id.is_some());
        prev = Some((m.author.id, ms));
        let extra = m.extra.as_deref();
        // Discord manda el nombre de cada mencionado con el mensaje; un id
        // que no es de nadie puede ser de un rol.
        let user = |id: u64| {
            known(id)
                .or_else(|| {
                    let names = &extra?.names;
                    names.iter().find(|n| n.0 == id).map(|n| display_line(&n.1))
                })
                .or_else(|| role_name(store, guild?, id))
                .or_else(|| crate::plugins::unknown_user(id))
        };
        let reply_to = m.referenced_id.map_or_else(String::new, |r| {
            let quoted = extra.and_then(|x| x.quoted.as_deref());
            reply_line(store, guild, r, msgs, quoted, &user, &chan)
        });
        let key = aliases
            .iter()
            .find(|a| a.0 == m.id)
            .map_or_else(|| m.id.to_string(), |a| a.1.clone());
        let (author, avatar) = store.user_look(guild, &m.author);
        let author = display_line(&author);
        let mut ids = Vec::new();
        let mut spans = messages::rich_spans(&m.content, &user, &chan, &mut ids);
        let mut embeds: Vec<EmbedData> = m
            .embeds
            .iter()
            .take(MAX_EMBEDS_SHOWN)
            .enumerate()
            .map(|(i, e)| embed_data(m.id, i as u8, e, &user, &chan, scale))
            .collect();
        let mut more_embeds = u32::try_from(m.embeds.len() - embeds.len()).unwrap_or(0);
        let mut attachments: Vec<AttachmentData> =
            m.attachments.iter().map(attachment_data).collect();
        chat_video::add_links(m, &spans, &mut attachments, &mut embeds);
        let mut reply_to = reply_to;
        let mut controls = Vec::new();
        messages::extend_row(
            m,
            &user,
            &chan,
            scale,
            &mut messages::Rich {
                spans: &mut spans,
                emojis: &mut ids,
                attachments: &mut attachments,
                embeds: &mut embeds,
                more_embeds: &mut more_embeds,
                reply_to: &mut reply_to,
                controls: &mut controls,
                me: me.id,
            },
        );
        if spans.is_empty() && attachments.is_empty() && embeds.is_empty() && controls.is_empty() {
            spans.push(messages::unsupported(m));
        }
        rows.push(RowData {
            key,
            id: m.id.to_string(),
            reply_avatar: m
                .referenced_id
                .and_then(|id| reply_avatar(id, extra.and_then(|x| x.quoted.as_deref()))),
            author_id: m.author.id,
            initials: initials(&author).chars().take(2).collect(),
            avatar: avatar_req(m.author.id, avatar.as_deref(), scale),
            emojis: ids.into_iter().map(|id| emoji_req(id, scale)).collect(),
            attachments,
            more_embeds,
            embeds,
            loaded: 0,
            author,
            time: format_time(ms, now, offset_min, !start),
            time_full: messages::full_time(ms, offset_min),
            new_marker: false,
            earlier_unread: false,
            controls,
            invites: Vec::new(),
            music: rich::lily::notes(&m.content),
            spans,
            edited: m.edited,
            reply_to,
            reactions: m
                .reactions
                .iter()
                .map(|r| reaction_data(&r.emoji, r.count, r.me, scale))
                .collect(),
            group_start: start,
            day_label,
            mentions_me: m.mentions_me(),
            pending: false,
            failed: false,
            mine: m.author.id == me.id,
        });
        let replied = m
            .referenced_id
            .and_then(|r| msgs.iter().find(|x| x.id == r))
            .map(|x| (x, display_line(&store.user_look(guild, &x.author).0)));
        let reply = replied.as_ref().map(|(x, name)| (*x, name.as_str()));
        crate::plugins::paint(rows.last_mut().unwrap(), m, reply, now, offset_min);
        crate::plugins::decorate(store, m, rows.last_mut().unwrap());
    }
    for p in pending.iter().filter(|p| p.channel == channel) {
        let day_label = messages::day_label(prev, p.sent_ms, now, offset_min);
        let start =
            !day_label.is_empty() || group_start(prev, me.id, p.sent_ms, p.reply_to.is_some());
        prev = Some((me.id, p.sent_ms));
        let key = format!("p{}", p.seq);
        let (author, avatar) = store.user_look(guild, me);
        let author = display_line(&author);
        let mut ids = Vec::new();
        let shown = dl_core::rest::split_silent(&p.content).1;
        let mut spans = spans_and_emoji(shown, &known, &chan, &mut ids);
        if spans.is_empty() {
            spans.push(placeholder());
        }
        rows.push(RowData {
            id: key.clone(),
            key,
            author_id: me.id,
            initials: initials(&author).chars().take(2).collect(),
            avatar: avatar_req(me.id, avatar.as_deref(), scale),
            emojis: ids.into_iter().map(|id| emoji_req(id, scale)).collect(),
            attachments: Vec::new(),
            embeds: Vec::new(),
            more_embeds: 0,
            loaded: 0,
            author,
            time: format_time(p.sent_ms, now, offset_min, !start),
            time_full: messages::full_time(p.sent_ms, offset_min),
            new_marker: false,
            earlier_unread: false,
            controls: Vec::new(),
            invites: Vec::new(),
            music: Vec::new(),
            spans,
            edited: false,
            reply_avatar: p.reply_to.and_then(|id| reply_avatar(id, None)),
            reply_to: match p.reply_to {
                Some(r) => reply_line(store, guild, r, msgs, None, &known, &chan),
                None => String::new(),
            },
            reactions: Vec::new(),
            group_start: start,
            day_label,
            mentions_me: false,
            pending: !p.failed,
            failed: p.failed,
            mine: true,
        });
    }
    rows
}

/// Index of the row with message id `id` (a jump target), if loaded.
fn row_index(rows: &[RowData], id: &str) -> Option<i32> {
    if id.is_empty() {
        return None;
    }
    rows.iter()
        .position(|r| r.id == id)
        .and_then(|i| i32::try_from(i).ok())
}

/// Brings `model` (mirrored by `keys`: row key + fingerprint) to `rows`
/// with the fewest row changes: removed rows go, new rows are inserted in
/// place and only changed rows are rebuilt. Rows keep their relative order.
pub fn reconcile(
    model: &VecModel<MessageItem>,
    keys: &mut Vec<(String, u64)>,
    rows: &[RowData],
    img: ImageLookup,
) {
    let new: Vec<(&str, u64)> = rows
        .iter()
        .map(|r| (r.key.as_str(), r.fingerprint()))
        .collect();
    if keys.is_empty() || model.row_count() != keys.len() {
        model.set_vec(rows.iter().map(|r| r.to_item(img)).collect::<Vec<_>>());
        *keys = new.iter().map(|(k, f)| ((*k).to_owned(), *f)).collect();
        return;
    }
    for i in (0..keys.len()).rev() {
        if !new.iter().any(|(k, _)| *k == keys[i].0) {
            keys.remove(i);
            model.remove(i);
        }
    }
    // The walk below needs the kept rows in the same relative order as in
    // `rows`; if they moved, rebuild everything.
    let kept_in_new_order = new
        .iter()
        .filter(|(k, _)| keys.iter().any(|(o, _)| o == k))
        .map(|(k, _)| *k);
    if !kept_in_new_order.eq(keys.iter().map(|(k, _)| k.as_str())) {
        model.set_vec(rows.iter().map(|r| r.to_item(img)).collect::<Vec<_>>());
        *keys = new.iter().map(|(k, f)| ((*k).to_owned(), *f)).collect();
        return;
    }
    for (i, (row, (key, fp))) in rows.iter().zip(&new).enumerate() {
        match keys.get(i) {
            Some((k, f)) if k == key => {
                if f != fp {
                    model.set_row_data(i, row.to_item(img));
                    keys[i].1 = *fp;
                }
            }
            _ => {
                model.insert(i, row.to_item(img));
                keys.insert(i, ((*key).to_owned(), *fp));
            }
        }
    }
    // Defensive: duplicated keys in `rows` cannot leave extra rows behind.
    while keys.len() > rows.len() {
        keys.pop();
        model.remove(keys.len());
    }
}

/// Replaces `model`'s rows only where they differ.
fn sync_model<T: Clone + PartialEq + 'static>(model: &VecModel<T>, items: Vec<T>) {
    if model.row_count() != items.len() {
        model.set_vec(items);
        return;
    }
    for (i, item) in items.into_iter().enumerate() {
        if model.row_data(i).as_ref() != Some(&item) {
            model.set_row_data(i, item);
        }
    }
}

// ------------------------------------------------------------------ inbox

/// Urgent updates kept at most (errors beyond this are dropped; Ready,
/// send results and LoggedOut always fit).
const MAX_URGENT: usize = 256;
/// Terminal updates kept at most even when nothing replaceable is left.
const MAX_URGENT_HARD: usize = 1024;
/// Decoded images waiting for the UI; the oldest go first when full.
const MAX_IMAGES: usize = 8;
/// Balloons waiting for the UI; extra ones are dropped (they would be
/// grouped into «N mensajes nuevos» anyway).
const MAX_NOTES: usize = 32;
/// Distinct channels or guilds remembered between two UI wake-ups.
const MAX_KEYS: usize = 256;

/// Updates from the network thread waiting for the UI. Coalesced: one
/// `Messages` per channel, one `Channels` per guild, the latest typing
/// notice, and one UI wake-up pending at a time, so a burst cannot pile up
/// work in the event loop's unbounded queue.
#[derive(Default)]
pub struct Inbox {
    woken: bool,
    urgent: Vec<UiUpdate>,
    guilds: bool,
    /// The member list changed (coalesced: one redraw per batch).
    members: bool,
    channels: Vec<u64>,
    messages: Vec<u64>,
    typing: Option<UiUpdate>,
    /// Only the latest percent matters.
    upload: Option<u8>,
    /// Only the newest picture: an older one is dropped with its lease.
    video: Option<UiUpdate>,
    /// Our own camera, small: the newest only.
    preview: Option<UiUpdate>,
    notes: Vec<UiUpdate>,
    /// Apart from `urgent`, so images never crowd out an error.
    images: VecDeque<UiUpdate>,
    /// Keys of images dropped from `images`, reported as `ImageDropped`.
    dropped: Vec<ImageKey>,
}

impl Inbox {
    /// Queues `u`; `true` when the UI has to be woken for it.
    pub fn push(&mut self, u: UiUpdate) -> bool {
        let unique = |v: &mut Vec<u64>, id: u64| {
            if !v.contains(&id) && v.len() < MAX_KEYS {
                v.push(id);
            }
        };
        match u {
            UiUpdate::Guilds => self.guilds = true,
            UiUpdate::MemberList => self.members = true,
            UiUpdate::Channels(g) => unique(&mut self.channels, g),
            UiUpdate::Messages(ch) => unique(&mut self.messages, ch),
            UiUpdate::Typing { .. } => self.typing = Some(u),
            UiUpdate::UploadProgress(p) => self.upload = Some(p),
            UiUpdate::VideoFrame { .. } => self.video = Some(u),
            UiUpdate::CameraPreview(_) => self.preview = Some(u),
            UiUpdate::Notify { .. } => {
                if self.notes.len() < MAX_NOTES {
                    self.notes.push(u);
                }
            }
            UiUpdate::Image { .. } => {
                if self.images.len() >= MAX_IMAGES
                    && let Some(UiUpdate::Image { key, .. }) = self.images.pop_front()
                    && self.dropped.len() < MAX_KEYS
                {
                    self.dropped.push(key);
                }
                self.images.push_back(u);
            }
            // Only the latest member list of a channel matters.
            UiUpdate::VoiceStates { channel, .. } => {
                let old = self.urgent.iter().position(
                    |old| matches!(old, UiUpdate::VoiceStates { channel: c, .. } if *c == channel),
                );
                match old {
                    // Replaced in place, so a full queue never loses it.
                    Some(i) => self.urgent[i] = u,
                    // Also bounded: many busy channels while the window is hidden.
                    None if self.urgent.len() < MAX_URGENT => self.urgent.push(u),
                    None => {}
                }
            }
            // E08: only the latest state of the connection matters, but
            // never across a disconnect or a reconnect (final review I9):
            // only a `VoiceConnected` that is still the last connection
            // event is replaced.
            UiUpdate::VoiceConnected { .. } => {
                let last = self.urgent.iter().rposition(|old| {
                    matches!(
                        old,
                        UiUpdate::VoiceConnected { .. }
                            | UiUpdate::VoiceReconnecting { .. }
                            | UiUpdate::VoiceDisconnected { .. }
                    )
                });
                match last {
                    Some(i) if matches!(self.urgent[i], UiUpdate::VoiceConnected { .. }) => {
                        self.urgent[i] = u;
                    }
                    _ => self.urgent.push(u),
                }
            }
            UiUpdate::ReactionNames { .. } if self.urgent.len() >= MAX_URGENT => {}
            UiUpdate::Error(_) | UiUpdate::VideoUnsupported { .. } | UiUpdate::ImageFailed(_)
                if self.urgent.len() >= MAX_URGENT => {}
            // One READY is enough: the UI reads the Store after it.
            UiUpdate::Ready if self.urgent.contains(&UiUpdate::Ready) => {}
            // Same for our own user (SESSIONS_REPLACE can be frequent).
            UiUpdate::Me if self.urgent.contains(&UiUpdate::Me) => {}
            // Amigos: la interfaz lee el Store entero con el primero.
            UiUpdate::Social(crate::bridge::SocialReply::Changed) if self.urgent.contains(&u) => {}
            // I5: terminal events never go, but the queue stays bounded:
            // a full queue gives up its oldest replaceable entry first.
            other => {
                if self.urgent.len() >= MAX_URGENT {
                    let spare = self.urgent.iter().position(|u| {
                        matches!(
                            u,
                            UiUpdate::Error(_)
                                | UiUpdate::VideoUnsupported { .. }
                                | UiUpdate::ImageFailed(_)
                        )
                    });
                    match spare {
                        Some(i) => {
                            self.urgent.remove(i);
                        }
                        None if self.urgent.len() >= MAX_URGENT_HARD => {
                            return !std::mem::replace(&mut self.woken, true);
                        }
                        None => {}
                    }
                }
                self.urgent.push(other);
            }
        }
        !std::mem::replace(&mut self.woken, true)
    }

    /// Everything queued, urgent first; the next push wakes the UI again.
    pub fn drain(&mut self) -> Vec<UiUpdate> {
        self.woken = false;
        let mut out = std::mem::take(&mut self.urgent);
        if std::mem::take(&mut self.guilds) {
            out.push(UiUpdate::Guilds);
        }
        out.extend(self.channels.drain(..).map(UiUpdate::Channels));
        out.extend(self.messages.drain(..).map(UiUpdate::Messages));
        if std::mem::take(&mut self.members) {
            out.push(UiUpdate::MemberList);
        }
        out.extend(self.typing.take());
        out.extend(self.upload.take().map(UiUpdate::UploadProgress));
        out.extend(self.video.take());
        out.extend(self.preview.take());
        out.append(&mut self.notes);
        out.extend(self.dropped.drain(..).map(UiUpdate::ImageDropped));
        out.extend(self.images.drain(..));
        out
    }
}

// --------------------------------------------------------------- controller

/// Starts the network thread for a token. `main` passes `net::spawn`; the
/// mock example passes a local fake.
pub type Spawner =
    Rc<dyn Fn(Token, Box<dyn Fn(UiUpdate) + Send>, mpsc::Receiver<UiCommand>) -> NetHandle>;

const UPLOAD_WAIT: &str = "Espera a que termine la subida en curso.";
const FILES_DROPPED: &str =
    "Los archivos que no se enviaron no caben con los elegidos; se quedan los más recientes.";
/// Conversations that can hold files of a failed upload at once (paths and
/// sizes only, never their bytes).
const MAX_PARKED: usize = 8;
const FILES_KEPT: &str = "Los archivos quedaron en la conversación donde los elegiste.";

/// Whether `text` can go with the chosen files (`reply`: the message it
/// answers, or empty; it must already be sent).
pub fn files_send_check(text: &str, reply: &str) -> Result<(), &'static str> {
    if is_pending_id(reply) {
        return Err(t!(NOT_SENT_YET));
    }
    too_long(dl_core::rest::split_silent(text).1)
}

/// A failed upload's `text` back in a draft that may hold newer text:
/// both are kept, the returned one first.
fn join_draft(draft: &str, text: &str) -> String {
    if draft.is_empty() {
        text.to_owned()
    } else if draft.contains(text) {
        draft.to_owned()
    } else {
        format!("{text}\n{draft}")
    }
}

/// The upload in flight: its files leave the composer at once.
#[derive(Debug)]
struct InFlight {
    seq: u64,
    channel: u64,
    text: String,
    files: Vec<Picked>,
}

/// How an upload ended, for the controller.
#[derive(Debug, PartialEq, Eq)]
pub enum Finished {
    Sent,
    /// Its files went back to `channel` (now or when it is opened); the
    /// text goes back to that conversation's draft.
    Failed {
        channel: u64,
        text: String,
        /// Some returned files did not fit with the ones waiting there.
        notice: Option<&'static str>,
    },
}

/// Files chosen for the next message, and the upload in flight (one at a
/// time; texts never wait for it).
#[derive(Default)]
pub struct Attach {
    files: Vec<Picked>,
    upload: Option<InFlight>,
    /// Files of failed uploads, one set per conversation (at most
    /// `MAX_PARKED`, oldest dropped first), returned when it opens.
    parked: Vec<(u64, Vec<Picked>)>,
    /// The picker is open: a second click does nothing.
    picking: bool,
    /// Progress of a large upload.
    percent: Option<u8>,
    /// The last failed files went back to the chips on screen.
    returned: bool,
}

impl Attach {
    /// Adds the chosen files unless the whole set breaks a limit; then
    /// nothing is added.
    pub fn add(&mut self, new: Vec<Picked>) -> Result<(), &'static str> {
        let mut all = self.files.clone();
        all.extend(new);
        files::check(&all)?;
        self.files = all;
        Ok(())
    }

    /// Files chosen in the picker opened from `origin` (I15): into the
    /// chips when that conversation is still `open`, otherwise kept for it
    /// (returned when it opens again). `Ok(true)` when they were kept apart.
    pub fn add_for(
        &mut self,
        origin: Option<u64>,
        open: Option<u64>,
        new: Vec<Picked>,
    ) -> Result<bool, &'static str> {
        if new.is_empty() {
            return Ok(false);
        }
        let Some(origin) = origin.filter(|o| Some(*o) != open) else {
            return self.add(new).map(|()| false);
        };
        let i = self.parked.iter().position(|p| p.0 == origin);
        let mut all = i.map(|i| self.parked[i].1.clone()).unwrap_or_default();
        all.extend(new);
        // Checked before touching the parked set: a refused batch keeps
        // what was already kept for that conversation.
        files::check(&all)?;
        if let Some(i) = i {
            self.parked.remove(i);
        }
        if self.parked.len() == MAX_PARKED {
            self.parked.remove(0);
        }
        self.parked.push((origin, all));
        Ok(true)
    }

    pub fn remove(&mut self, i: usize) {
        if i < self.files.len() {
            self.files.remove(i);
        }
    }

    /// Moves the chips into a new upload `seq`, unless one is in flight.
    pub fn start(&mut self, seq: u64, channel: u64, text: &str) -> Result<(), &'static str> {
        if self.upload.is_some() {
            return Err(t!(UPLOAD_WAIT));
        }
        self.percent = None;
        for f in &mut self.files {
            f.thumb = None;
        }
        self.upload = Some(InFlight {
            seq,
            channel,
            text: text.to_owned(),
            files: std::mem::take(&mut self.files),
        });
        Ok(())
    }

    /// Undoes `start` when the command could not be queued.
    pub fn unstart(&mut self) {
        if let Some(up) = self.upload.take() {
            self.files = up.files;
        }
    }

    /// The upload `seq` ended. `None` if it is not ours. On failure its
    /// files go back to their conversation: into the chips at once when
    /// it is `open`, otherwise into its waiting set. They are merged with
    /// what is already there when the whole set fits; if not, the newest
    /// set stays (the chips being edited, or the files that just came
    /// back over an older waiting set) and a notice says so.
    pub fn finish(&mut self, seq: u64, ok: bool, open: Option<u64>) -> Option<Finished> {
        let up = self.upload.take_if(|u| u.seq == seq)?;
        if ok {
            // Pasted pictures are temporary files: gone once sent.
            for f in &up.files {
                crate::clipboard::forget(&f.path);
            }
            return Some(Finished::Sent);
        }
        let mut notice = None;
        self.returned = open == Some(up.channel);
        if self.returned {
            let mut all = up.files;
            all.extend(self.files.iter().cloned());
            if files::check(&all).is_ok() {
                self.files = all;
            } else {
                // The chips are now other files: nothing to offer for these.
                self.returned = false;
                notice = Some(t!(FILES_DROPPED));
            }
        } else {
            let i = self.parked.iter().position(|p| p.0 == up.channel);
            let older = i.map(|i| self.parked.remove(i).1).unwrap_or_default();
            let mut all = up.files.clone();
            all.extend(older.iter().cloned());
            let files = if files::check(&all).is_ok() {
                all
            } else {
                notice = Some(t!(FILES_DROPPED));
                up.files
            };
            if self.parked.len() == MAX_PARKED {
                self.parked.remove(0);
            }
            self.parked.push((up.channel, files));
        }
        Some(Finished::Failed {
            channel: up.channel,
            text: up.text,
            notice,
        })
    }

    /// Another conversation opened: chosen files stay with the one they
    /// were chosen in only if they failed to send.
    pub fn switched(&mut self, to: Option<u64>) {
        self.files.clear();
        if let Some(i) = self.parked.iter().position(|p| Some(p.0) == to) {
            self.files = self.parked.remove(i).1;
        }
    }

    /// «Enviando 2 archivos (3,0 MB)…» in the upload's own conversation.
    pub fn status(&self, open: Option<u64>) -> String {
        match &self.upload {
            Some(up) if Some(up.channel) == open => {
                let n = up.files.len();
                let bytes: u64 = up.files.iter().map(|f| f.size).sum();
                let size = format_size(u32::try_from(bytes).unwrap_or(u32::MAX));
                let noun = if n == 1 {
                    t!("archivo")
                } else {
                    t!("archivos")
                };
                match self.percent {
                    Some(p) => tf!("Enviando {} {} ({}): {} %", n, noun, size, p),
                    None => tf!("Enviando {} {} ({})…", n, noun, size),
                }
            }
            _ => String::new(),
        }
    }

    /// The other chat side by side took over (`panes`): its files wait for
    /// `from` instead of going, and those of `to` come back.
    pub fn moved(&mut self, from: Option<u64>, to: Option<u64>) {
        let files = std::mem::take(&mut self.files);
        if let Some(i) = self.parked.iter().position(|p| Some(p.0) == to) {
            self.files = self.parked.remove(i).1;
        }
        if let Some(from) = from.filter(|_| !files.is_empty()) {
            if self.parked.len() == MAX_PARKED {
                self.parked.remove(0);
            }
            self.parked.push((from, files));
        }
        self.returned = false;
    }

    pub fn chips(&self) -> Vec<FileChip> {
        Self::chips_of(&self.files)
    }

    /// The chips of a conversation that is not the active one.
    pub fn parked_chips(&self, open: Option<u64>) -> Vec<FileChip> {
        let found = self.parked.iter().find(|p| Some(p.0) == open);
        found.map(|p| Self::chips_of(&p.1)).unwrap_or_default()
    }

    fn chips_of(files: &[Picked]) -> Vec<FileChip> {
        files
            .iter()
            .map(|f| FileChip {
                name: display_line(file_preview::split(&f.name).0).into(),
                spoiler: file_preview::split(&f.name).1,
                size: format_size(u32::try_from(f.size).unwrap_or(u32::MAX)).into(),
                thumb: f.thumb.as_ref().map(thumb_image).unwrap_or_default(),
            })
            .collect()
    }
}

/// A chip preview as a Slint image (copied: 16 KiB at most).
fn thumb_image(t: &files::Thumb) -> slint::Image {
    slint::Image::from_rgba8(slint::SharedPixelBuffer::clone_from_slice(
        &t.rgba, t.width, t.height,
    ))
}

#[derive(Default)]
struct State {
    history: navigation::History,
    selection: Option<Selection>,
    open: Option<u64>,
    /// Mirror of the messages model: row key and fingerprint.
    rows: Vec<(String, u64)>,
    pending: Vec<Pending>,
    aliases: Vec<(u64, String)>,
    next_seq: u64,
    typing: TypingThrottle,
    /// Who «está escribiendo…» names, until their message arrives.
    typing_user: Option<u64>,
    /// Channel opened automatically on server selection, and the next
    /// readable ones to try if Discord refuses it (403).
    auto_open: Option<u64>,
    auto_candidates: Vec<u64>,
    /// The rows behind the messages model (same order).
    data: Vec<RowData>,
    /// Ids of rows that came on screen lately (most recent last), asked
    /// again when an image of theirs was dropped.
    shown: VecDeque<String>,
    images: ImageTracker,
    /// `@Nombre` forms picked in the editor and the syntax they send.
    mentions: crate::compose::Mentions,
    /// Open suggestions under the editor.
    suggest: picker::Suggest,
    /// What the emoji picker is for (empty: the editor).
    picker_target: String,
    /// «Nuevo mensaje directo» and the member search.
    people: people::People,
    /// Last message read in the open channel when it was opened: the
    /// «Nuevos» separator goes after it until another channel opens.
    unread_mark: Option<u64>,
    /// The enlarged picture being loaded or shown.
    lightbox: Option<ImageKey>,
}

/// Rows remembered as on screen.
const MAX_SHOWN: usize = 64;
/// What has to be redrawn after a batch of images.
const DIRTY_MESSAGES: u8 = 1;
const DIRTY_SERVERS: u8 = 2;
const DIRTY_CHANNELS: u8 = 4;
const DIRTY_REASK: u8 = 8;

struct Controller {
    generation: u64,
    window: AppWindow,
    store: Arc<Mutex<Store>>,
    commands: mpsc::Sender<UiCommand>,
    stop: crate::net::StopHandle,
    join: RefCell<Option<JoinHandle<()>>>,
    state: RefCell<State>,
    /// [`Store::looks_version`] de los mensajes dibujados.
    looks: Cell<u32>,
    servers: Rc<VecModel<ServerItem>>,
    channels: Rc<VecModel<ChannelItem>>,
    /// Rows of the active chat (`panes` swaps it with the other side's).
    messages: RefCell<Rc<VecModel<MessageItem>>>,
    typing_timer: RefCell<Timer>,
    announcement: Timer,
    /// The second chat, when there are two side by side.
    panes: panes::Sides,
    /// Runs only while there are pending rows.
    pending_timer: Timer,
    offset_min: i32,
    spawner: Spawner,
    /// `false` while the window is hidden in the tray.
    visible: Cell<bool>,
    balloons: RefCell<BalloonQueue>,
    /// Fires once to show the balloons held by the rate limit.
    balloon_timer: Timer,
    /// Sends the video panel's size once it stops changing.
    panel_timer: Timer,
    /// Retries a read acknowledgement held back by the 3 s limit.
    ack_timer: Timer,
    /// Unsent text of other conversations (most recent last).
    drafts: RefCell<Vec<(u64, String)>>,
    /// Decoded images; emptied when the window hides into the tray.
    images: RefCell<crate::images::ImageCache>,
    /// Channels of the cached images (M6: freed with their channel).
    owners: RefCell<ImageOwners>,
    /// `DIRTY_*` flags set by the images of the current batch.
    dirty: Cell<u8>,
    /// Rows reported on screen, handled once the event is over.
    shown_queue: RefCell<Vec<String>>,
    /// Asks again for images lost on the way (queue full, no answer):
    /// runs only while requests are out or could not be sent.
    reask_timer: Timer,
    /// Voice panel, its member lists and who speaks.
    panel: RefCell<VoicePanel>,
    watch_timer: Timer,
    speaking: RefCell<Speaking>,
    /// One model per voice channel with members, kept so a speaking change
    /// updates rows in place (and the ring fades) instead of rebuilding them.
    voice_models: RefCell<HashMap<u64, Rc<VecModel<VoiceMember>>>>,
    /// Incoming private call: state, window, tone and its 30 s limit.
    ringer: RefCell<Ringer>,
    ring_window: RefCell<Option<RingWindow>>,
    ring_player: RefCell<Option<RingPlayer>>,
    ring_timer: Timer,
    /// Focus and modifiers of the main window, for the shortcuts.
    hotkeys: RefCell<hotkeys::State>,
    keys: RefCell<ShortcutKeys>,
    /// Names and avatar hashes of voice members. Emptied when messages,
    /// the DM list or READY change what can be found.
    names: RefCell<VoiceNames>,
    /// The call's video: what we watch, the picture on screen and what we
    /// send.
    video: RefCell<VideoView>,
    /// Files chosen for the next message (chips above the composer).
    attach: RefCell<Attach>,
    file_chips: RefCell<Rc<VecModel<FileChip>>>,
    /// Autocompletion under the editor and the emoji picker.
    suggest_model: Rc<VecModel<crate::SuggestItem>>,
    people_model: Rc<VecModel<crate::SuggestItem>>,
    /// Waits for typing to pause before a member search.
    search_timer: Timer,
    /// The network thread has ended (`NetStopped`): logout works without it.
    net_stopped: Cell<bool>,
    /// «Mi perfil» and the status menu.
    profile: RefCell<profile::ProfileState>,
    /// The member list panel and its card.
    members: RefCell<members::MembersState>,
    member_rows: Rc<VecModel<crate::MemberRow>>,
}

/// The stream shown big: a camera or a Go Live of `user`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Focus {
    user: u64,
    stream: bool,
}

/// Final review C4: hiding the window ends every capture of ours and the
/// video we watch, also one still starting that the UI has not heard of
/// yet (A1 review): the stops always go, whatever the flags say. Nothing
/// is captured or decoded without its controls on screen.
fn hide_commands() -> [UiCommand; 3] {
    let off = |target| UiCommand::Share {
        target,
        on: false,
        channel: None,
    };
    [
        off(ShareTarget::Camera),
        off(ShareTarget::Screen),
        // N5: «no view» stops a camera focus and a Go Live alike.
        UiCommand::FocusCamera(None),
    ]
}

impl VideoView {
    fn set_sharing(&mut self, target: ShareTarget, on: bool) {
        match target {
            ShareTarget::Screen => self.screen = on,
            ShareTarget::Camera => self.camera = on,
        }
    }
}

#[derive(Default)]
struct VideoView {
    focus: Option<Focus>,
    /// The picture in the window and its pool lease (see `video::Shown`).
    shown: crate::video::Shown,
    unsupported: bool,
    screen: bool,
    camera: bool,
    /// Last panel size sent, in physical pixels.
    panel: (u32, u32),
    /// The newest size, sent after [`PANEL_SETTLE`] without changes.
    pending_panel: Option<(u32, u32)>,
}

/// How long the video panel's size must stay put before the decoder
/// rescales to it.
const PANEL_SETTLE: Duration = Duration::from_millis(150);

thread_local! {
    static CURRENT: RefCell<Option<Rc<Controller>>> = const { RefCell::new(None) };
    static LOGIN: RefCell<Option<LoginWindow>> = const { RefCell::new(None) };
    /// QR sign-in worker of the login window on screen, and where it leads.
    static QR: RefCell<Option<(crate::qr_login::QrHandle, Spawner)>> = const { RefCell::new(None) };
    /// Discord's own sign-in page, while it is open.
    static WEB: RefCell<Option<(crate::web_login::WebHandle, Spawner)>> = const { RefCell::new(None) };
    static GENERATION: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Crea una ventana pequeña que flota: ni roba el foco ni sale en la barra
/// de tareas.
pub(crate) fn floating<T>(make: impl FnOnce() -> T) -> T {
    NO_ACTIVATE.set(true);
    call_view::TOOL_WINDOW.set(true);
    let made = make();
    NO_ACTIVATE.set(false);
    call_view::TOOL_WINDOW.set(false);
    made
}

/// Una ventana que se crea para escribir en ella: con foco y fuera de la barra
/// de tareas.
pub(crate) fn popup<T>(make: impl FnOnce() -> T) -> T {
    call_view::TOOL_WINDOW.set(true);
    let made = make();
    call_view::TOOL_WINDOW.set(false);
    made
}

pub(crate) fn refresh_call_colors() {
    crate::music::recolor();
    if let Some(c) = current() {
        if let Some(ring) = c.ring_window.borrow().as_ref() {
            crate::plugins::inherit(&c.window, &ring.global::<crate::Theme>());
        }
        call_view::refresh_colors(&c);
    }
}

fn current() -> Option<Rc<Controller>> {
    CURRENT.with(|c| c.borrow().clone())
}

/// LilyMusic con datos de muestra, sin motor ni red.
#[cfg(feature = "mock")]
#[allow(dead_code)] // solo la app falsa
pub fn music_script(mode: &str) {
    if let Some(c) = current() {
        crate::music::demo(&c.window, mode);
    }
}

#[cfg(windows)]
pub(crate) fn season_changed() {
    if let Some(c) = current() {
        crate::season::refresh(&c.window);
    }
}

fn lock(store: &Mutex<Store>) -> MutexGuard<'_, Store> {
    store.lock().unwrap_or_else(|p| p.into_inner())
}

/// Waits for the thread at most `limit`; a thread still running is left
/// detached (it holds no UI state).
/// Joins a finished or finishing network thread on a short-lived thread.
fn reap(handle: JoinHandle<()>) {
    let _ = std::thread::Builder::new()
        .name("fin-red".into())
        .stack_size(64 * 1024)
        .spawn(move || join_within(handle, JOIN_LIMIT));
}

fn join_within(handle: JoinHandle<()>, limit: Duration) {
    let start = Instant::now();
    while !handle.is_finished() {
        if start.elapsed() > limit {
            eprintln!("ui: el hilo de red no terminó a tiempo");
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = handle.join();
}

/// Creates the tray icon (Abrir / Salir, balloons). Call once before the
/// event loop; run the loop with `slint::run_event_loop_until_quit`, since
/// closing the window only hides it.
pub fn install_tray() {
    let installed = tray::install(|event| {
        // Bloqueada, el menú solo enseña la pantalla o cierra DisCol. Otra
        // copia que se abre llega como `Open`.
        let asks = match event {
            TrayEvent::Open => Act::Show,
            TrayEvent::Quit => Act::Quit,
            TrayEvent::Settings | TrayEvent::Logout => Act::Other,
        };
        if current().is_some_and(|c| !space::allows(&c, asks)) {
            return show_main();
        }
        match event {
            TrayEvent::Open => show_main(),
            TrayEvent::Settings => settings::open_from_tray(),
            TrayEvent::Quit => quit_app(),
            TrayEvent::Logout => {
                if let Some(c) = current() {
                    c.logout();
                }
            }
        }
    });
    if !installed {
        eprintln!("ui: aún no hay icono en la bandeja; se reintenta cada 5 s");
    }
}

/// Shows the main window (or the login window when signed out).
pub fn show_main() {
    if let Some(c) = current() {
        c.show_window();
    } else {
        LOGIN.with(|l| {
            if let Some(login) = l.borrow().as_ref() {
                let _ = login.show();
                if let Some(h) = crate::system::native_hwnd(login.window()) {
                    crate::system::bring_to_front(h);
                }
            }
        });
    }
}

/// Our own game or music changed (`activity`, on the UI thread).
pub fn activity_changed() {
    if let Some(c) = current() {
        extras::activity_changed(&c);
    }
}

/// Hides the main window into the tray, as its close button does.
#[allow(
    dead_code,
    reason = "used by the app_mock example to measure RAM while hidden"
)]
pub fn hide_main() {
    if let Some(c) = current() {
        c.release_rows();
        let _ = c.window.hide();
    }
}

pub fn settings_script(page: i32) {
    if let Some(c) = current() {
        let settings = c.window.global::<crate::Settings>();
        settings.set_shown(true);
        settings.invoke_go(page.clamp(0, 20));
    }
}

fn channel_selection(s: &Store, ch: u64) -> Option<Selection> {
    let channel = s.channel_ref(ch)?;
    (s.channel_visible(ch) && is_openable(channel.kind))
        .then(|| channel.guild.map_or(Selection::Dms, Selection::Guild))
}

/// Focus may arrive before history, or the store may be one update ahead
/// of the view. Leave the slot free until the target row has been presented.
fn view_ack(store: &mut Store, ch: u64, rows: &[RowData], now: Instant) -> Ack {
    // I11: the newest row really on screen, never the channel's latest id.
    let Some(last) = rows
        .iter()
        .rev()
        .find(|row| !row.pending && !row.failed)
        .and_then(|row| row.id.parse::<u64>().ok())
    else {
        return Ack::No;
    };
    store.plan_ack_visible(ch, last, now)
}

/// Shows the main window on channel `ch`, selecting its server.
pub fn show_channel(ch: u64) {
    let Some(c) = current() else {
        show_main();
        return;
    };
    // Un aviso pulsado, o «volver» en la flotante: bloqueada no abre nada.
    if !space::allows(&c, Act::Other) {
        c.show_window();
        return;
    }
    let sel = channel_selection(&lock(&c.store), ch);
    if let Some(sel) = sel {
        space::leave(&c);
        if c.state.borrow().selection != Some(sel) {
            c.select_context(sel);
        }
        {
            let mut state = c.state.borrow_mut();
            state.auto_open = None;
            state.auto_candidates.clear();
        }
        // Set the destination before restoring focus. Messages will trigger
        // the normal read check once the conversation has been rendered.
        c.open(ch);
    }
    c.show_window();
}

/// The app mock's scripted «+»: these files, as if chosen in the picker
/// (sizes are read off the UI thread, like the real picker does).
#[cfg(feature = "mock")]
#[allow(dead_code)]
pub fn attach_files(paths: Vec<std::path::PathBuf>) {
    let Some((generation, origin)) = current().map(|c| (c.generation, c.state.borrow().open))
    else {
        return;
    };
    std::thread::spawn(move || {
        let described = files::describe(paths).map(files::with_thumbs);
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(c) = current().filter(|c| c.generation == generation) {
                c.files_chosen_for(origin, described);
            }
        });
    });
}

/// The app mock's scripted text actions (no clicks, for captures).
#[cfg(feature = "mock")]
#[allow(dead_code)]
#[derive(Debug, Clone, Copy)]
pub enum TextScript {
    /// The editor's emoji button.
    EmojiPicker,
    /// «Reaccionar» on the newest message of the open conversation.
    ReactPicker,
    /// Types this into the editor, cursor at the end (autocompletion).
    Type(&'static str),
    /// Picks the first suggestion.
    AcceptSuggestion,
    /// «Nuevo mensaje directo» with this search typed in.
    People(&'static str),
    /// Opens the first person of that dialog.
    PickPerson,
    /// Wheel notches up over the message list, as a user would.
    ScrollUp(u8),
}

#[cfg(feature = "mock")]
#[allow(dead_code)]
pub fn text_script(action: TextScript) {
    let Some(c) = current() else {
        return;
    };
    match action {
        TextScript::EmojiPicker => c.open_picker(""),
        TextScript::ReactPicker => {
            let last = c
                .state
                .borrow()
                .data
                .iter()
                .rev()
                .find(|r| !r.pending && !r.failed)
                .map(|r| r.id.clone());
            if let Some(id) = last {
                c.open_picker(&id);
            }
        }
        TextScript::Type(text) => {
            c.set_draft(text);
            c.window.invoke_focus_composer_at(text.len() as i32);
            c.composer_query(text, text.len());
        }
        TextScript::AcceptSuggestion => {
            let text = c.draft().to_string();
            let pos = c.accept_suggestion(0, &text, text.len());
            let _ = pos;
        }
        TextScript::People(query) => {
            c.open_people();
            c.window.set_people_query(query.into());
            c.people_search(query);
        }
        TextScript::PickPerson => c.people_chosen(0),
        TextScript::ScrollUp(notches) => {
            use slint::platform::WindowEvent;
            let position = slint::LogicalPosition::new(700.0, 300.0);
            let w = c.window.window();
            w.dispatch_event(WindowEvent::PointerMoved { position });
            for _ in 0..notches {
                w.dispatch_event(WindowEvent::PointerScrolled {
                    position,
                    delta_x: 0.0,
                    delta_y: 120.0,
                });
            }
        }
    }
}

/// The app mock's scripted «+»: the real picker.
#[cfg(feature = "mock")]
#[allow(dead_code)]
pub fn open_picker() {
    if let Some(c) = current() {
        c.pick_files();
    }
}

/// The app mock's scripted text in the open conversation, with no files.
#[cfg(feature = "mock")]
#[allow(dead_code)]
pub fn send_text(text: &str) {
    let Some(c) = current() else {
        return;
    };
    let Some(open) = c.state.borrow().open else {
        return;
    };
    c.send(text, "", &open.to_string());
}

/// The app mock's scripted Enter: sends the editor's text and files.
#[cfg(feature = "mock")]
#[allow(dead_code)]
pub fn send_draft() {
    let Some(c) = current() else {
        return;
    };
    let Some(open) = c.state.borrow().open else {
        return;
    };
    let text = c.draft();
    if c.send(&text, "", &open.to_string()) {
        c.set_draft(SharedString::new());
    }
}

/// A voice action without a click, for the app mock's scripted runs.
#[cfg(feature = "mock")]
#[allow(dead_code)]
#[derive(Debug, Clone, Copy)]
pub enum VoiceScript {
    Join(u64),
    Mute,
    Deaf,
    HangUp,
    /// Accept the call that rings.
    Accept,
    /// Move the pointer over the panel's shield (inside our own window,
    /// through Slint), so the privacy code tooltip shows for a capture.
    ShowPrivacy,
    /// A tile of the video stage: someone's camera, or their Go Live.
    FocusCamera(u64),
    WatchStream(u64),
    StopWatching,
    /// The «Pantalla» and «Cámara» buttons.
    ToggleScreen,
    ToggleCamera,
    /// The quality dialog with this resolution picked (0 = 720p … 2 = 2K).
    ShareQuality(i32),
    /// The focused video over the whole window, or back.
    Fullscreen(bool),
    /// The focused video in its own window, or back.
    Popout(bool),
}

// Only the mock example scripts voice; the app has buttons.
#[cfg(feature = "mock")]
#[allow(dead_code)]
pub fn voice_script(action: VoiceScript) {
    let Some(c) = current() else {
        return;
    };
    match action {
        VoiceScript::Join(ch) => {
            c.join_voice(ch);
        }
        VoiceScript::Mute => c.shortcut(Shortcut::Mute),
        VoiceScript::Deaf => c.shortcut(Shortcut::Deaf),
        VoiceScript::HangUp => c.hang_up(),
        VoiceScript::Accept => {
            let ring = c.ringer.borrow().current();
            if let Some(ring) = ring {
                c.answer(ring.channel);
            }
        }
        VoiceScript::ShowPrivacy => {
            let w = c.window.window();
            let size = w.size().to_logical(w.scale_factor());
            // Server rail (72 px), then the panel's status line.
            let position = slint::LogicalPosition::new(72. + 40., size.height - 44.);
            w.dispatch_event(slint::platform::WindowEvent::PointerMoved { position });
        }
        VoiceScript::FocusCamera(user) => c.set_focus(Some(Focus {
            user,
            stream: false,
        })),
        VoiceScript::WatchStream(user) => c.set_focus(Some(Focus { user, stream: true })),
        VoiceScript::StopWatching => {
            auto_camera::closed_by_hand(&c);
            c.set_focus(None);
        }
        // Scripted: as if «Compartir» was pressed in the quality dialog.
        VoiceScript::ToggleScreen if !c.video.borrow().screen => {
            c.open_share_dialog();
            // `DL_MOCK_VENTANA`: the window whose title contains this.
            if let Ok(title) = std::env::var("DL_MOCK_VENTANA") {
                let sources = c.window.get_share_sources();
                let found = sources.iter().position(|s| s.contains(title.as_str()));
                eprintln!("mock: ventana en la lista: {}", found.is_some());
                c.share_pick_source(found.map_or(-1, |i| i as i32));
            } else {
                c.share_pick_source(0);
            }
            c.share_confirm();
        }
        VoiceScript::ToggleScreen => c.toggle_share(ShareTarget::Screen),
        VoiceScript::ToggleCamera => c.toggle_share(ShareTarget::Camera),
        VoiceScript::ShareQuality(q) => {
            c.open_share_dialog();
            c.share_pick(q);
        }
        VoiceScript::Fullscreen(on) => c.set_video_full(on),
        VoiceScript::Popout(true) => call_view::detach(&c),
        VoiceScript::Popout(false) => call_view::attach(&c),
    }
}

/// We are in a voice channel or a private call.
pub fn in_call() -> bool {
    current().is_some_and(|c| c.panel.borrow().channel.is_some())
}

/// Orderly exit: stops the network thread (at most [`JOIN_LIMIT`]),
/// removes the tray icon and leaves the event loop.
pub fn quit_app() {
    let join = close_all();
    match join {
        // The windows are gone at once; the loop ends once the network
        // thread has (final review I4: the UI thread never waits).
        Some(j) => {
            let spawned = std::thread::Builder::new()
                .name("salir".into())
                .stack_size(64 * 1024)
                .spawn(move || {
                    join_within(j, JOIN_LIMIT);
                    let _ = slint::invoke_from_event_loop(|| {
                        let _ = slint::quit_event_loop();
                    });
                });
            if spawned.is_err() {
                let _ = slint::quit_event_loop();
            }
        }
        None => {
            let _ = slint::quit_event_loop();
        }
    }
}

/// Stops the network thread, hides every window and removes the tray
/// icon; hands back the thread to join. Safe to call twice.
fn close_all() -> Option<JoinHandle<()>> {
    crate::music::shutdown();
    let join = CURRENT.with(|c| c.borrow_mut().take()).and_then(|c| {
        panes::hide_float(&c);
        c.stop.shutdown();
        c.balloon_timer.stop();
        chat_video::stop(&c);
        let _ = c.window.hide();
        c.join.borrow_mut().take()
    });
    LOGIN.with(|l| {
        if let Some(login) = l.borrow_mut().take() {
            login.invoke_clear_input();
            let _ = login.hide();
        }
    });
    tray::remove();
    join
}

/// Held by `main` for the whole run: however it ends (an error from the
/// first window or from the event loop included), the tray icon goes and
/// the network thread is stopped (final review I19).
pub struct CleanupGuard;

impl Drop for CleanupGuard {
    fn drop(&mut self) {
        if let Some(j) = close_all() {
            // The process is exiting: a short wait lets it say goodbye.
            join_within(j, JOIN_LIMIT);
        }
        // Pasted pictures not sent are temporary files.
        crate::clipboard::clean_up();
        crate::guard::clean_on_exit();
        // Las aplicaciones bajadas recuperan su volumen.
        crate::duck::shutdown();
    }
}

thread_local! {
    /// The next window is created inactive (the ring window).
    static NO_ACTIVATE: Cell<bool> = const { Cell::new(false) };
    static BACKEND_SELECTED: Cell<bool> = const { Cell::new(false) };
}

/// The winit backend, with a hook that creates the ring window inactive
/// (`with_active(false)`: Windows shows it with SW_SHOWNOACTIVATE). If a
/// backend is already set, the ring window gives the focus back instead.
/// Before the first window; later calls do nothing.
fn select_backend() {
    if BACKEND_SELECTED.replace(true) {
        return;
    }
    let selected = slint::BackendSelector::new()
        .backend_name("winit".into())
        .with_winit_window_attributes_hook(|attrs| {
            let attrs = if NO_ACTIVATE.get() {
                attrs.with_active(false)
            } else {
                attrs
            };
            // La ventana flotante de la llamada, sin botón en la barra.
            call_view::window_attributes(attrs)
        })
        .select();
    if let Err(e) = selected {
        eprintln!("ui: backend sin gancho de ventanas: {e}");
    }
    symbol_fallback();
}

/// Letras decorativas (𝓓𝓪𝓶) y símbolos (☆): el motor de texto solo busca
/// otra fuente por escritura, y esos caracteres no tienen ninguna, así que
/// los nombres escritos con ellos salían en blanco. Windows trae la fuente;
/// se carga la primera vez que hace falta.
fn symbol_fallback() {
    use slint::fontique_012::{fontique, shared_collection};
    let mut fonts = shared_collection();
    // Primero la de Windows: lo que no tengan las letras de la app (flechas,
    // otros alfabetos) sale como siempre.
    let ids = ["Segoe UI", t!("Segoe UI Symbol")].map(|name| fonts.family_id(name));
    let ids: Vec<_> = ids.into_iter().flatten().collect();
    if ids.is_empty() {
        return;
    }
    for script in [*b"Zyyy", *b"Zinh", *b"Latn"] {
        let script = fontique::Script::from_bytes(script);
        fonts.append_fallbacks(
            fontique::FallbackKey::new(script, None),
            ids.iter().copied(),
        );
    }
}

/// First screen: the saved token opens the main window, otherwise login.
pub fn start(spawner: Spawner) -> Result<(), slint::PlatformError> {
    select_backend();
    // A logout whose deletion failed: never sign in by itself.
    if token::logout_pending() {
        return match token::delete_checked() {
            Ok(()) => {
                token::clear_logout_pending();
                show_login(spawner, "")
            }
            Err(_) => show_login(spawner, t!(LOGOUT_NOT_DELETED)),
        };
    }
    match token::load_checked() {
        Ok(Some(t)) => {
            settings::arm_start_hidden();
            open_app(spawner, t)
        }
        Ok(None) => show_login(spawner, ""),
        Err(e) => show_login(spawner, &e.to_string()),
    }
}

/// Shows the login window with an optional notice.
pub fn show_login(spawner: Spawner, notice: &str) -> Result<(), slint::PlatformError> {
    let login = LoginWindow::new()?;
    idioma::bundle();
    names::apply_font(&login.global::<crate::Theme>());
    visual::login(&login.global::<crate::Theme>());
    crate::plugins::login_theme(&login);
    login.set_error(notice.into());
    start_qr(Rc::clone(&spawner));
    let weak = login.as_weak();
    let web_spawner = Rc::clone(&spawner);
    login.on_web(move || {
        if let Some(login) = weak.upgrade() {
            start_web(Rc::clone(&web_spawner), &login);
        }
    });
    let weak = login.as_weak();
    login.on_submit(move |raw| {
        let Some(login) = weak.upgrade() else {
            return;
        };
        let cleaned = sanitize_token(&raw).map(Token::new);
        // The field never keeps the token, valid or not.
        login.invoke_clear_input();
        drop(raw);
        let token = match cleaned {
            Ok(v) => v,
            Err(msg) => {
                login.set_error(msg.into());
                return;
            }
        };
        enter(Rc::clone(&spawner), token, &login);
    });
    // Closing the login window while signed out ends the app; the tray
    // has nothing to keep running.
    let weak = login.as_weak();
    login.window().on_close_requested(move || {
        if let Some(login) = weak.upgrade() {
            login.invoke_clear_input();
        }
        WEB.with(|w| w.borrow_mut().take());
        if current().is_none() {
            slint::Timer::single_shot(Duration::ZERO, quit_app);
        }
        CloseRequestResponse::HideWindow
    });
    login.show()?;
    crate::season::titlebar::palette(login.window(), &login.global::<crate::Theme>());
    LOGIN.with(|l| *l.borrow_mut() = Some(login));
    Ok(())
}

/// Leaves the login window for the main one with `token` (pasted or from
/// the QR). Saved by the network thread only after Discord accepts it.
fn enter(spawner: Spawner, token: Token, login: &LoginWindow) {
    if let Err(e) = open_app(spawner, token) {
        eprintln!("ui: no se pudo abrir la ventana principal: {e}");
        login.set_error(t!("No se pudo abrir la ventana principal.").into());
        return;
    }
    QR.with(|q| q.borrow_mut().take());
    WEB.with(|w| w.borrow_mut().take());
    let _ = login.hide();
    // Dropped later: the caller may be a closure owned by the window.
    slint::Timer::single_shot(Duration::ZERO, || {
        LOGIN.with(|l| l.borrow_mut().take());
    });
}

/// Opens Discord's own sign-in page in the helper's window.
fn start_web(spawner: Spawner, login: &LoginWindow) {
    login.set_error("".into());
    let started = crate::web_login::spawn(|event| {
        let _ = slint::invoke_from_event_loop(move || on_web(event));
    });
    match started {
        Ok(handle) => {
            WEB.with(|w| *w.borrow_mut() = Some((handle, spawner)));
            login.set_web_open(true);
        }
        Err(_) => login.set_error(t!("No se pudo abrir la ventana de inicio de sesión.").into()),
    }
}

fn on_web(event: crate::web_login::WebEvent) {
    use crate::web_login::WebEvent;
    // Gone if the login window was closed or the QR code was used first.
    let Some((_handle, spawner)) = WEB.with(|w| w.borrow_mut().take()) else {
        return;
    };
    let Some(login) = LOGIN
        .with(|l| l.borrow().as_ref().map(|w| w.as_weak()))
        .and_then(|w| w.upgrade())
    else {
        return;
    };
    login.set_web_open(false);
    match event {
        WebEvent::Token(token) => enter(spawner, token, &login),
        WebEvent::Closed => {}
        WebEvent::Failed(text) => login.set_error(text.into()),
    }
}

/// Starts (or restarts) the QR code of the login window.
fn start_qr(spawner: Spawner) {
    // Tests and the offline mock never reach Discord.
    if cfg!(test) || cfg!(feature = "mock") {
        return;
    }
    let handle = crate::qr_login::spawn(|event| {
        let _ = slint::invoke_from_event_loop(move || on_qr(event));
    });
    // Replacing the old pair stops its worker.
    QR.with(|q| *q.borrow_mut() = Some((handle, spawner)));
}

fn on_qr(event: crate::qr_login::QrEvent) {
    use crate::qr_login::QrEvent;
    let Some(login) = LOGIN
        .with(|l| l.borrow().as_ref().map(|w| w.as_weak()))
        .and_then(|w| w.upgrade())
    else {
        return;
    };
    match event {
        QrEvent::Code(url) => match crate::qr_login::render(&url, 4) {
            Some(buf) => {
                login.set_qr(slint::Image::from_rgb8(buf));
                login.set_qr_ready(true);
                login.set_qr_status(t!("Escanéalo con la app de Discord del móvil.").into());
            }
            None => login.set_qr_status(t!("No se pudo dibujar el código.").into()),
        },
        QrEvent::Scanned(user) => {
            let who = if user.is_empty() {
                t!("tu cuenta").to_owned()
            } else {
                user
            };
            login.set_qr_status(
                tf!(
                    "Escaneado ({}). Confirma «Iniciar sesión» en el móvil.",
                    who
                )
                .into(),
            );
        }
        QrEvent::Waiting(text) => {
            login.set_qr_ready(false);
            login.set_qr_status(text.into());
        }
        QrEvent::Token(token) => {
            let Some(spawner) = QR.with(|q| q.borrow().as_ref().map(|(_, s)| Rc::clone(s))) else {
                return;
            };
            login.set_qr_status(t!("Entrando…").into());
            enter(spawner, token, &login);
        }
    }
}

/// Opens the main window and starts the network thread.
pub fn open_app(spawner: Spawner, token: Token) -> Result<(), slint::PlatformError> {
    select_backend();
    let window = AppWindow::new()?;
    idioma::bundle();
    let generation = GENERATION.with(|g| {
        g.set(g.get() + 1);
        g.get()
    });
    let (commands, rx) = mpsc::channel(COMMAND_CAPACITY);
    let inbox = Arc::new(Mutex::new(Inbox::default()));
    let on_update: Box<dyn Fn(UiUpdate) + Send> = Box::new(move |u| {
        // Runs on the network thread; the event loop may be gone at exit.
        let wake = inbox.lock().unwrap_or_else(|p| p.into_inner()).push(u);
        if !wake {
            return;
        }
        let inbox = Arc::clone(&inbox);
        let _ = slint::invoke_from_event_loop(move || {
            let batch = inbox.lock().unwrap_or_else(|p| p.into_inner()).drain();
            if let Some(c) = current().filter(|c| c.generation == generation) {
                for u in batch {
                    c.on_update(u);
                }
                c.flush_images();
            }
        });
    });
    let net = spawner(token, on_update, rx);
    let servers = Rc::new(VecModel::default());
    let channels = Rc::new(VecModel::default());
    let messages = Rc::new(VecModel::default());
    window.set_servers(ModelRc::from(Rc::clone(&servers)));
    window.set_channels(ModelRc::from(Rc::clone(&channels)));
    window.set_messages(ModelRc::from(Rc::clone(&messages)));
    window.set_reduce_motion(settings::reduce_motion());
    let ctrl = Rc::new(Controller {
        generation,
        window,
        store: net.store,
        commands,
        stop: net.stop,
        join: RefCell::new(Some(net.join)),
        state: RefCell::new(State::default()),
        looks: Cell::new(0),
        servers,
        channels,
        messages: RefCell::new(messages),
        typing_timer: RefCell::default(),
        announcement: Timer::default(),
        panes: panes::Sides::default(),
        pending_timer: Timer::default(),
        offset_min: crate::system::utc_offset_minutes(),
        spawner,
        visible: Cell::new(true),
        balloons: RefCell::new(BalloonQueue::default()),
        balloon_timer: Timer::default(),
        panel_timer: Timer::default(),
        ack_timer: Timer::default(),
        drafts: RefCell::new(Vec::new()),
        images: RefCell::default(),
        owners: RefCell::default(),
        dirty: Cell::new(0),
        shown_queue: RefCell::new(Vec::new()),
        reask_timer: Timer::default(),
        panel: RefCell::default(),
        watch_timer: Timer::default(),
        speaking: RefCell::default(),
        voice_models: RefCell::default(),
        ringer: RefCell::default(),
        ring_window: RefCell::new(None),
        ring_player: RefCell::new(None),
        ring_timer: Timer::default(),
        hotkeys: RefCell::default(),
        keys: RefCell::default(),
        names: RefCell::default(),
        video: RefCell::default(),
        attach: RefCell::default(),
        file_chips: RefCell::default(),
        suggest_model: Rc::new(VecModel::default()),
        people_model: Rc::new(VecModel::default()),
        members: RefCell::default(),
        member_rows: Rc::new(VecModel::default()),
        search_timer: Timer::default(),
        net_stopped: Cell::new(false),
        profile: RefCell::default(),
    });
    ctrl.connect_callbacks();
    crate::animated_bg::connect(&ctrl.window);
    {
        let weak = Rc::downgrade(&ctrl);
        crate::perfmon::connect(&ctrl.window, move |limit| {
            let Some(c) = weak.upgrade() else { return 0 };
            let mut images = c.images.borrow_mut();
            if let Some(mb) = limit {
                images.set_limit(mb);
            }
            images.retained_bytes()
        });
    }
    crate::updater::connect(&ctrl.window);
    crate::plugins::connect(&ctrl.window, {
        let weak = Rc::downgrade(&ctrl);
        move || {
            if let Some(c) = weak.upgrade() {
                let empty = || {
                    c.state.borrow_mut().rows.clear();
                    c.messages.borrow().set_vec(Vec::new());
                };
                empty();
                panes::in_idle(&c, empty);
                let _ = crate::plugins::relationships(&lock(&c.store), true);
                c.refresh_plugin_title();
                c.refresh_messages();
            }
        }
    });
    // «Arrancar en la bandeja»: la ventana se abre desde el icono.
    let start_hidden = settings::take_start_hidden();
    if start_hidden {
        ctrl.visible.set(false);
        crate::music::window(None);
    } else {
        ctrl.window.show()?;
        crate::season::shown(&ctrl.window);
        ctrl.window.global::<crate::Backdrop>().invoke_wake();
    }
    crate::season::first_open(&ctrl.window, start_hidden);
    // Replacing a previous controller (should not happen) stops it first.
    if let Some(old) = CURRENT.with(|c| c.borrow_mut().replace(Rc::clone(&ctrl))) {
        old.stop.shutdown();
        let _ = old.window.hide();
    }
    hotkeys::connect(&ctrl);
    Ok(())
}

impl Controller {
    fn connect_callbacks(self: &Rc<Self>) {
        chat_video::connect(self);
        let w = &self.window;
        let weak = Rc::downgrade(self);
        let with = move |f: &dyn Fn(&Controller)| {
            if let Some(c) = weak.upgrade() {
                f(&c);
            }
        };
        let cb = with.clone();
        w.on_power_changed(move || cb(&visual::power_changed));
        let cb = with.clone();
        w.on_select_server(move |id| cb(&|c| c.select_server(&id)));
        let cb = with.clone();
        w.on_select_channel(move |id| {
            cb(&|c| {
                if let Ok(ch) = id.parse() {
                    c.state.borrow_mut().auto_open = None;
                    if !forum::open(c, ch) {
                        c.open(ch);
                    }
                }
            })
        });
        w.set_files(ModelRc::from(Rc::clone(&*self.file_chips.borrow())));
        file_preview::connect(self);
        let cb = with.clone();
        w.on_pick_files(move || cb(&|c| c.pick_files()));
        let cb = with.clone();
        w.global::<BigFiles>().on_cancel(move || {
            cb(&|c| {
                if let Some(up) = &c.attach.borrow().upload {
                    crate::net::cancel_upload(up.seq);
                }
            })
        });
        let cb = with.clone();
        w.on_remove_file(move |i| {
            cb(&|c| {
                if let Ok(i) = usize::try_from(i) {
                    let pasted = c.attach.borrow().files.get(i).map(|f| f.path.clone());
                    c.attach.borrow_mut().remove(i);
                    if let Some(path) = pasted {
                        crate::clipboard::forget(&path);
                    }
                    c.refresh_files();
                }
            })
        });
        let weak_c = Rc::downgrade(self);
        w.on_send(move |text, reply, channel| {
            weak_c
                .upgrade()
                .is_some_and(|c| c.send(&text, &reply, &channel))
        });
        let weak_c = Rc::downgrade(self);
        w.on_edit(move |id, text, channel| {
            weak_c
                .upgrade()
                .is_some_and(|c| c.edit(&id, &text, &channel))
        });
        let cb = with.clone();
        w.on_logout(move || cb(&|c| c.logout()));
        let cb = with.clone();
        w.on_delete(move |id| cb(&|c| c.delete(&id)));
        let cb = with.clone();
        w.on_react(move |id, key| cb(&|c| c.react(&id, &key, false)));
        w.set_suggestions(ModelRc::from(Rc::clone(&self.suggest_model)));
        let cb = with.clone();
        w.on_composer_query(move |text, cursor| {
            cb(&|c| c.composer_query(&text, usize::try_from(cursor).unwrap_or(0)))
        });
        let cb = with.clone();
        w.on_close_suggestions(move || cb(&|c| c.clear_suggestions()));
        let weak_c = Rc::downgrade(self);
        w.on_accept_suggestion(move |i, text, cursor| {
            let cursor = usize::try_from(cursor).unwrap_or(0);
            let pos = weak_c.upgrade().map_or(cursor, |c| {
                c.accept_suggestion(usize::try_from(i).unwrap_or(usize::MAX), &text, cursor)
            });
            i32::try_from(pos).unwrap_or(0)
        });
        let cb = with.clone();
        w.on_open_picker(move |target| cb(&|c| c.open_picker(&target)));
        let cb = with.clone();
        w.on_close_picker(move || cb(&|c| c.close_picker()));
        let weak_c = Rc::downgrade(self);
        w.on_picker_chosen(move |i, text, cursor| {
            let cursor = usize::try_from(cursor).unwrap_or(0);
            let pos = weak_c.upgrade().map_or(cursor, |c| {
                c.picker_chosen(usize::try_from(i).unwrap_or(usize::MAX), &text, cursor)
            });
            i32::try_from(pos).unwrap_or(0)
        });
        w.set_people(ModelRc::from(Rc::clone(&self.people_model)));
        w.set_member_rows(ModelRc::from(Rc::clone(&self.member_rows)));
        let cb = with.clone();
        w.on_new_dm(move || cb(&|c| c.open_people()));
        let cb = with.clone();
        w.on_people_search(move |q| cb(&|c| c.people_search(&q)));
        let cb = with.clone();
        w.on_people_chosen(move |i| {
            cb(&|c| c.people_chosen(usize::try_from(i).unwrap_or(usize::MAX)))
        });
        let cb = with.clone();
        w.on_close_people(move || cb(&|c| c.close_people()));
        let cb = with.clone();
        w.on_load_newer(move || cb(&|c| c.load_newer()));
        let cb = with.clone();
        w.on_retry(move |id| cb(&|c| c.retry(&id)));
        let cb = with.clone();
        w.on_recover(move |id| cb(&|c| c.recover(&id)));
        let cb = with.clone();
        w.on_discard(move |id| cb(&|c| c.discard(&id)));
        let cb = with.clone();
        w.on_load_older(move || {
            cb(&|c| {
                if let Some(ch) = c.state.borrow().open {
                    c.command(UiCommand::LoadOlder(ch));
                }
            })
        });
        let cb = with.clone();
        w.on_typing(move || cb(&|c| c.typing()));
        let cb = with.clone();
        w.on_join_voice(move |id| {
            cb(&|c| {
                if let Ok(ch) = id.parse() {
                    c.join_voice(ch);
                }
            })
        });
        let cb = with.clone();
        w.on_toggle_mute(move || cb(&|c| c.shortcut(Shortcut::Mute)));
        let cb = with.clone();
        w.on_toggle_deaf(move || cb(&|c| c.shortcut(Shortcut::Deaf)));
        let cb = with.clone();
        w.on_hang_up(move || cb(&|c| c.hang_up()));
        // Feature 17: microphone, speakers and each person's volume.
        let audio = w.global::<crate::AudioSettings>();
        let cb = with.clone();
        audio.on_opened(move || cb(&|c| c.open_audio_settings()));
        let cb = with.clone();
        audio.on_pick_input(move |i| cb(&|c| c.pick_audio_device(true, i)));
        let cb = with.clone();
        audio.on_pick_output(move |i| cb(&|c| c.pick_audio_device(false, i)));
        // Volumes, local mutes, noise levels and call sounds: `audio_ui`.
        let cb = with.clone();
        w.on_join_stream(move |channel, id| {
            cb(&|c| {
                if let (Ok(ch), Ok(user)) = (channel.parse(), id.parse()) {
                    c.join_stream(ch, user);
                }
            })
        });
        let cb = with.clone();
        w.on_stop_watching(move || {
            cb(&|c| {
                auto_camera::closed_by_hand(c);
                c.set_focus(None);
            })
        });
        let cb = with.clone();
        w.on_toggle_screen(move || cb(&|c| c.toggle_share(ShareTarget::Screen)));
        let cb = with.clone();
        w.on_share_pick(move |q| cb(&|c| c.share_pick(q)));
        let cb = with.clone();
        w.on_share_pick_fps(move |i| cb(&|c| c.share_pick_fps(i)));
        let cb = with.clone();
        w.on_share_pick_source(move |i| cb(&|c| c.share_pick_source(i)));
        let cb = with.clone();
        w.on_share_confirm(move || cb(&|c| c.share_confirm()));
        let cb = with.clone();
        w.on_share_cancel(move || cb(&|c| c.close_share_dialog()));
        let cb = with.clone();
        w.on_video_fullscreen(move |on| cb(&|c| c.set_video_full(on)));
        let cb = with.clone();
        w.on_toggle_camera(move || cb(&|c| c.toggle_share(ShareTarget::Camera)));
        let cb = with.clone();
        w.on_video_panel(move |lw, lh| cb(&|c| c.video_panel(lw, lh)));
        let cb = with.clone();
        w.on_start_call(move || {
            cb(&|c| {
                if !privacy_ui::ask_call(c) {
                    c.start_call();
                }
            })
        });
        let cb = with.clone();
        w.on_open_url(move |url| cb(&|c| c.open_url(&url)));
        crate::music::bind(w);
        let cb = with.clone();
        w.global::<crate::PluginShop>().on_search_image(move |id| {
            cb(&|c| {
                if let Some(url) =
                    crate::plugins::ports::search_url(&messages::copy_text(c, "text", &id))
                {
                    privacy_ui::open_link(c, &url, "");
                }
            })
        });
        let cb = with.clone();
        w.global::<crate::PluginShop>()
            .on_reactors(move |id, emoji| {
                cb(&|c| {
                    let (Some(channel), Ok(message)) = (c.state.borrow().open, id.parse::<u64>())
                    else {
                        return;
                    };
                    let limit = crate::plugins::ports::reaction_limit();
                    if limit > 0
                        && !extras::streamer_on(c)
                        && lock(&c.store).messages(channel).iter().any(|m| {
                            m.id == message && m.reactions.iter().any(|r| r.emoji == emoji.as_str())
                        })
                    {
                        c.command(UiCommand::ReactionUsers {
                            channel,
                            message,
                            emoji: emoji.to_string(),
                            limit,
                        });
                    }
                })
            });
        let cb = with.clone();
        w.on_open_image(move |id, url| cb(&|c| messages::open_image(c, &id, &url)));
        let cb = with.clone();
        w.on_close_image(move || cb(&|c| messages::close_image(c)));
        let weak_c = Rc::downgrade(self);
        w.on_message_copy(move |what, id| {
            weak_c
                .upgrade()
                .map(|c| messages::copy_text(&c, &what, &id).into())
                .unwrap_or_default()
        });
        // Row of a loaded message (Ctrl+F and pinned jumps): the model
        // mirrors `state.data` one to one.
        let weak_c = Rc::downgrade(self);
        w.on_message_index(move |id| {
            weak_c
                .upgrade()
                .and_then(|c| {
                    let here = row_index(&c.state.borrow().data, &id);
                    here.or_else(|| panes::idle_index(&c, &id))
                })
                .unwrap_or(-1)
        });
        // Called while Slint builds the list: only noted here, the
        // requests go out once the event is over.
        let weak_c = Rc::downgrade(self);
        w.on_message_shown(move |id| {
            let Some(c) = weak_c.upgrade() else {
                return;
            };
            let Ok(mut q) = c.shown_queue.try_borrow_mut() else {
                return;
            };
            if q.len() >= MAX_SHOWN {
                return;
            }
            let first = q.is_empty();
            q.push(id.to_string());
            drop(q);
            if first {
                let generation = c.generation;
                slint::Timer::single_shot(Duration::ZERO, move || {
                    if let Some(c) = current().filter(|c| c.generation == generation) {
                        c.rows_shown();
                    }
                });
            }
        });
        let weak_c = Rc::downgrade(self);
        w.on_message_content(move |id| {
            weak_c
                .upgrade()
                .map(|c| c.own_content(&id))
                .unwrap_or_default()
        });
        // Focus back on the window: acknowledge what the user now sees.
        // Deferred so the Store and the state are not borrowed in the
        // middle of winit's event.
        // Ctrl+Shift+M / Ctrl+Shift+D: winit only sends keys to the focused
        // window, so they never act outside it (no global hook).
        let weak_c: Weak<Controller> = Rc::downgrade(self);
        let mut pinch = attachment_tools::Pinch::default();
        let mut navigation = navigation::Input::default();
        let mut wheel = scroll::Wheel::default();
        w.window().on_winit_window_event(move |_, event| {
            let Some(c) = weak_c.upgrade() else {
                return EventResult::Propagate;
            };
            if space::input(&c, event) {
                return EventResult::Propagate;
            }
            if pinch.input(&c.window, event) {
                return EventResult::PreventDefault;
            }
            if wheel.input(&c.window, event) {
                return EventResult::PreventDefault;
            }
            if crate::season::input(&c.window, event) || hotkeys::input(&c, event) {
                return EventResult::PreventDefault;
            }
            if navigation.handle(&c, event) {
                return EventResult::PreventDefault;
            }
            sidebar::input(&c, event);
            match event {
                WindowEvent::Focused(focused) => {
                    if *focused && crate::guard::hidden() && !tray::active() {
                        c.show_window();
                    }
                    hotkeys::focus(&c, *focused);
                    c.keys.borrow_mut().focus(*focused);
                    crate::animated_bg::set_focused(*focused);
                    call_view::main_focus(&c, *focused);
                    space::focus(&c, *focused);
                    extras::focus(&c, *focused);
                    selector::focus(&c, *focused);
                    chat_gif::focus(&c, *focused);
                    crate::music::focus(*focused);
                    if !*focused {
                        return EventResult::Propagate;
                    }
                    let weak = weak_c.clone();
                    slint::Timer::single_shot(Duration::ZERO, move || {
                        if let Some(c) = weak.upgrade() {
                            c.focus_gained();
                        }
                    });
                }
                // Files dragged over the window: attached when dropped.
                WindowEvent::HoveredFile(_) => editor::hovering(&c, true),
                WindowEvent::HoveredFileCancelled => editor::hovering(&c, false),
                WindowEvent::DroppedFile(path) => editor::dropped(&c, path.clone()),
                WindowEvent::KeyboardInput { event, .. }
                    if event.physical_key == PhysicalKey::Code(KeyCode::F1)
                        && crate::plugins::enabled("NoF1") =>
                {
                    return EventResult::PreventDefault;
                }
                // Lily sigue al ratón con la mirada.
                WindowEvent::CursorMoved { position, .. } => {
                    let scale = f64::from(c.window.window().scale_factor());
                    let (x, y) = (position.x / scale, position.y / scale);
                    crate::music::cursor(x as f32, y as f32);
                }
                WindowEvent::ModifiersChanged(m) => {
                    let m = m.state();
                    c.keys
                        .borrow_mut()
                        .modifiers(m.control_key(), m.shift_key(), m.alt_key());
                }
                WindowEvent::KeyboardInput { event, .. }
                    if event.state == ElementState::Pressed && !event.repeat =>
                {
                    let key = match event.physical_key {
                        PhysicalKey::Code(KeyCode::KeyM) => 'm',
                        PhysicalKey::Code(KeyCode::KeyD) => 'd',
                        _ => return EventResult::Propagate,
                    };
                    if !hotkeys::factory(&c, key) {
                        return EventResult::Propagate;
                    }
                    let action = c.keys.borrow().key(key);
                    if let Some(action) = action {
                        let weak = weak_c.clone();
                        slint::Timer::single_shot(Duration::ZERO, move || {
                            if let Some(c) = weak.upgrade() {
                                c.shortcut(action);
                            }
                        });
                        return EventResult::PreventDefault;
                    }
                }
                _ => {}
            }
            EventResult::Propagate
        });
        // Closing hides the window into the tray; the network thread keeps
        // running for notifications. «Salir» in the tray menu ends the app.
        // Without a tray icon there would be no way back: closing quits.
        let weak_c: Weak<Controller> = Rc::downgrade(self);
        w.window().on_close_requested(move || {
            match close_action(tray::active()) {
                CloseAction::HideToTray => {
                    if let Some(c) = weak_c.upgrade() {
                        c.revoke_video();
                        c.release_rows();
                    }
                }
                CloseAction::Quit => slint::Timer::single_shot(Duration::ZERO, quit_app),
            }
            CloseRequestResponse::HideWindow
        });
        profile::connect(self);
        quick::connect(self);
        members::connect(self);
        names::connect(self);
        card::connect(self);
        menu::connect(self);
        servers::connect(self);
        invites::connect(self);
        moderation::connect(self);
        roles::connect(self);
        guild_settings::connect(self);
        settings::connect(self);
        idioma::connect(self);
        visual::connect(self);
        call_view::connect(self);
        audio_ui::connect(self);
        diagnostics::connect(&self.window);
        image_rest::connect(self);
        editor::connect(self);
        extras::connect(self);
        social::connect(self);
        inbox::connect(self);
        video_ui::connect(self);
        rich::connect(self);
        threads::connect(self);
        forum::connect(self);
        search::connect(self);
        voice_notes::connect(self);
        selector::connect(self);
        chat_gif::connect(self);
        messages::connect(self);
        soundboard::connect(self);
        sounds_ui::connect(self);
        crate::sounds::connect(&self.window);
        privacy_ui::connect(self);
        modes_ui::connect(self);
        spell_ui::connect(self);
        sidebar::connect(self);
        panes::connect(self);
        space::connect(self);
    }

    /// C4: hidden, nothing is captured or watched (see [`hide_commands`]).
    fn revoke_video(&self) {
        for cmd in hide_commands() {
            self.command(cmd);
        }
        {
            let mut v = self.video.borrow_mut();
            v.camera = false;
            v.screen = false;
        }
        self.clear_focus();
        self.refresh_voice();
    }

    /// Frees the message rows while hidden; the Store keeps the data.
    fn release_rows(&self) {
        panes::hide_float(self);
        crate::season::hidden(&self.window);
        space::hidden(self);
        hotkeys::focus(self, false);
        crate::system::remember_window(self.window.window());
        self.visible.set(false);
        self.window.global::<crate::Sidebar>().set_awake(false);
        crate::animated_bg::hidden();
        names::hidden(self);
        chat_video::stop(self);
        crate::music::window(None);
        chat_gif::focus(self, false);
        photo_color::clear();
        menu::hidden();
        extras::hidden(self);
        voice_notes::hidden(self);
        soundboard::hidden(self);
        self.close_picker();
        // «Desactivar optimización en segundo plano»: rows and pictures
        // stay, so the window comes back without reloading anything.
        if crate::plugins::no_trim() {
            return;
        }
        social::hidden(self);
        let open = self.state.borrow().open;
        self.clear_messages(open);
        panes::in_idle(self, || self.clear_rows());
        self.images.borrow_mut().clear();
        privacy_ui::clear_avatars();
        self.owners.borrow_mut().clear();
        self.state.borrow_mut().images = ImageTracker::default();
        // The icons in the lists hold their pixels too.
        self.refresh_servers();
        self.refresh_channels();
        card::hidden(self);
        members::refresh_images(self);
        // Once the window and its buffers are gone, hand the idle pages
        // back to Windows; skipped if the window came back meanwhile.
        let generation = self.generation;
        slint::Timer::single_shot(TRIM_DELAY, move || {
            if current().is_some_and(|c| c.generation == generation && !c.visible.get()) {
                crate::system::trim_working_set();
            }
        });
    }

    /// Shows the window again (restored and in front) and rebuilds the
    /// rows from the Store.
    fn show_window(&self) -> bool {
        let was_hidden = !self.visible.replace(true);
        crate::system::before_show(self.window.window());
        if let Err(e) = self.window.show() {
            eprintln!("ui: no se pudo mostrar la ventana: {e}");
            self.visible.set(!was_hidden);
            return false;
        }
        chat_gif::focus(self, true);
        privacy_ui::restore(self);
        // The window was rebuilt on show (`system::prepare_process`).
        crate::system::after_show(self.window.window());
        if let Some(h) = crate::system::native_hwnd(self.window.window()) {
            crate::system::bring_to_front(h);
            crate::music::window(Some(h));
        }
        if was_hidden {
            arrivals::discard(self, self.state.borrow().open);
            crate::season::shown(&self.window);
            names::shown(self);
            self.window.global::<crate::Backdrop>().invoke_wake();
            self.refresh_servers();
            self.refresh_channels();
            self.refresh_messages();
            members::refresh_images(self);
            space::shown(self);
        }
        true
    }

    /// `ch` is in front of the user: open in the focused window, in either
    /// side when both fit.
    fn watching(&self, ch: u64) -> bool {
        // Bajo el inicio o la pantalla de bloqueo no se lee nada.
        if space::covering(self) && !panes::float_focused(self) {
            return false;
        }
        if self.focused() == Some(ch) {
            return !panes::visiting(self) || self.window.get_dual();
        }
        panes::idle_side(self, ch).is_some()
            && !panes::visiting(self)
            && self.window.get_dual()
            && self.focused_window()
    }

    fn focused_window(&self) -> bool {
        self.visible.get()
            && crate::system::is_foreground(crate::system::native_hwnd(self.window.window()))
    }

    fn focused(&self) -> Option<u64> {
        let visible = self.visible.get();
        let main = self.focused_window() && !space::covering(self);
        let focus = main || (!panes::visiting(self) && panes::float_focused(self));
        focused_channel(visible, focus, self.state.borrow().open)
    }

    /// A message `should_notify` accepted (see `net::notification`); it is
    /// dropped when its channel is the one in the focused window.
    fn notify(&self, note: Note) {
        if crate::guard::hidden() {
            return;
        }
        if !self.still_wanted(&note) {
            return;
        }
        let offer = self.balloons.borrow_mut().offer(note, Instant::now());
        match offer {
            Offer::Show(n) => self.show_balloon(n),
            Offer::Wait(delay) => {
                if !self.balloon_timer.running() {
                    let generation = self.generation;
                    self.balloon_timer
                        .start(TimerMode::SingleShot, delay, move || {
                            if let Some(c) = current().filter(|c| c.generation == generation) {
                                // The user may have opened one of those
                                // channels, or lost access, meanwhile: only
                                // those notes are dropped.
                                let held = c
                                    .balloons
                                    .borrow_mut()
                                    .flush(Instant::now(), |n| c.still_wanted(n));
                                if let Some(n) = held {
                                    c.show_balloon(n);
                                }
                            }
                        });
                }
            }
        }
    }

    /// Checked again right before a balloon: not the focused channel, the
    /// channel still known and visible, and the settings still allow it.
    fn still_wanted(&self, note: &Note) -> bool {
        if self.watching(note.channel) {
            return false;
        }
        let s = lock(&self.store);
        if !crate::notify::allowed(crate::notify::prefs(), dnd(&s)) {
            return false;
        }
        let Some(c) = s.channel_ref(note.channel) else {
            return false;
        };
        if !s.channel_visible(note.channel) || c.guild != note.guild {
            return false;
        }
        let msg = Message {
            id: 0,
            channel_id: note.channel,
            author: User {
                id: note.author,
                ..Default::default()
            },
            content: Default::default(),
            timestamp: Default::default(),
            edited: false,
            referenced_id: None,
            mentions: note.mentions,
            reactions: Default::default(),
            attachments: Default::default(),
            embeds: Default::default(),
            kind: 0,
            extra: None,
        };
        let cx = NotifyContext {
            me: s.me().id,
            focused: None,
            guild: note.guild,
            guild_default: note.guild.and_then(|g| s.guild_default_notifications(g)),
            now_ms: now_ms(),
        };
        should_notify(&msg, s.settings(), cx)
    }

    fn show_balloon(&self, note: Note) {
        // Un aviso con sonido propio va sin el de Windows.
        let own = crate::sounds::notice(note.guild, note.author);
        let windows = crate::notify::prefs().sound
            && crate::sounds::may_sound()
            && crate::sounds::notification(note.mentions != Default::default(), own);
        self.channel_balloon(note.channel, &note.title, &note.body, windows);
    }

    fn channel_balloon(&self, channel: u64, title: &str, body: &str, sound: bool) {
        if crate::guard::hidden() {
            return;
        }
        let (title, body) = extras::balloon(self, title, body);
        let (title, body) = space::balloon(self, title, body);
        let destination = tray::Destination {
            generation: self.generation,
            channel,
        };
        tray::balloon_for(title, body, sound, move || {
            match destination.live_channel(current().map(|c| c.generation)) {
                Some(ch) => show_channel(ch),
                None => show_main(),
            }
        });
    }

    fn on_update(&self, update: UiUpdate) {
        space::on_update(self, &update);
        if matches!(
            &update,
            UiUpdate::Ready | UiUpdate::Social(crate::bridge::SocialReply::Changed)
        ) {
            let note = crate::plugins::relationships(
                &lock(&self.store),
                matches!(&update, UiUpdate::Ready),
            );
            if let Some(note) = note {
                self.show_error(&note);
            }
        }
        if matches!(&update, UiUpdate::MemberList) {
            sidebar::sync_offline(self, &lock(&self.store));
        }
        if matches!(&update, UiUpdate::MemberList) && crate::plugins::enabled("MemberCount") {
            self.refresh_plugin_title();
        }
        if social::on_update(self, &update)
            || members::on_update(self, &update)
            || card::on_update(self, &update)
            || profile::on_update(self, &update)
            || menu::on_update(self, &update)
            || guild_settings::on_update(self, &update)
            || invites::on_update(self, &update)
            || servers::on_update(self, &update)
            || moderation::on_update(self, &update)
            || threads::on_update(self, &update)
            || search::on_update(self, &update)
            || voice_notes::on_update(self, &update)
            || chat_gif::on_update(self, &update)
            || selector::on_update(self, &update)
            || soundboard::on_update(self, &update)
        {
            return;
        }
        forum::on_update(self, &update);
        sounds_ui::on_update(self, &update);
        crate::sounds::on_update(&update);
        match update {
            UiUpdate::Ready => {
                crate::plugins::account(&self.window, &lock(&self.store).me().username);
                profile::refresh_me(self);
                editor::ready(self);
                self.names.borrow_mut().clear();
                self.release_emptied();
                self.refresh_servers();
                let sel = self.state.borrow().selection;
                match sel {
                    None if panes::restore(self) => {}
                    None => {
                        let first = lock(&self.store).guilds().first().map(|g| g.id);
                        self.select(first.map_or(Selection::Dms, Selection::Guild));
                    }
                    Some(_) => {
                        // READY emptied the message cache: load the open
                        // channel again so new messages keep showing.
                        self.enforce_access();
                        self.refresh_channels();
                        // The active one last: its pictures go first.
                        let mut visible = panes::channels(self);
                        visible.swap(panes::side(self), 2);
                        for open in visible {
                            if let Some(cmd) = reopen_command(open, |ch| self.can_open(ch)) {
                                self.command(cmd);
                            }
                        }
                    }
                }
            }
            UiUpdate::Guilds => {
                self.refresh_servers();
                let sel = self.state.borrow().selection;
                if let Some(Selection::Guild(g)) = sel {
                    let exists = lock(&self.store).guilds().iter().any(|x| x.id == g);
                    if !exists {
                        self.select(Selection::Dms);
                        return;
                    }
                }
                rich::presences_changed(self);
                self.enforce_access();
                // READY_SUPPLEMENTAL brings voice members; GUILD_UPDATE names.
                let in_call = self.panel.borrow().channel.is_some();
                let (channels, voice) = views_after_guilds(sel, in_call);
                if channels {
                    self.refresh_channels();
                }
                if voice {
                    self.refresh_voice();
                }
            }
            UiUpdate::Channels(g) => {
                if g == 0 {
                    // DM partners' names and avatars may have changed.
                    self.names.borrow_mut().clear();
                }
                // Voice members' profiles may have arrived (op 8).
                let renamed = g != 0 && {
                    let s = lock(&self.store);
                    self.names.borrow_mut().refresh_guild(&s, g)
                };
                let sel = self.state.borrow().selection;
                let matches = match sel {
                    Some(Selection::Dms) => g == 0,
                    Some(Selection::Guild(id)) => id == g,
                    None => false,
                };
                // Permissions may have hidden the open channel.
                self.enforce_access();
                if matches {
                    // Also redraws the video stage of our call.
                    self.refresh_channels();
                } else if renamed {
                    self.refresh_stage();
                }
                // Los apodos y avatares del servidor (op 8) llegan después
                // que los mensajes.
                let looks = lock(&self.store).looks_version();
                if matches && self.looks.replace(looks) != looks {
                    self.refresh_messages();
                }
                self.refresh_servers();
            }
            UiUpdate::Messages(ch) => {
                if self.state.borrow().open != Some(ch) && panes::idle_side(self, ch).is_none() {
                    rich::wrote(self, ch);
                }
                rich::lily::messages_changed(self, ch);
                self.names.borrow_mut().clear();
                self.release_emptied();
                panes::on_channel(self, ch, || {
                    self.refresh_rows();
                    self.maybe_ack(ch);
                });
                // Unread marks may have changed.
                self.refresh_channels();
                self.refresh_servers();
            }
            UiUpdate::Typing {
                channel,
                user_id,
                user,
            } => {
                rich::typing(self, channel);
                panes::on_channel(self, channel, || {
                    self.state.borrow_mut().typing_user = Some(user_id);
                    let who = display_line(&user);
                    self.window
                        .set_typing_text(tf!("{} está escribiendo…", who).into());
                    let generation = self.generation;
                    self.typing_timer.borrow().start(
                        TimerMode::SingleShot,
                        TYPING_INTERVAL,
                        move || {
                            if let Some(c) = current().filter(|c| c.generation == generation) {
                                panes::on_channel(&c, channel, || {
                                    c.window.set_typing_text(SharedString::new());
                                });
                            }
                        },
                    );
                });
            }
            UiUpdate::Notify {
                channel,
                guild,
                author,
                mentions,
                title,
                body,
            } => self.notify(Note {
                channel,
                guild,
                author,
                mentions,
                title,
                body,
            }),
            UiUpdate::Sent { seq, .. } if self.upload_done(seq, true) => {}
            UiUpdate::SendFailed { seq } if self.upload_done(seq, false) => {}
            UiUpdate::UploadProgress(percent) => {
                self.attach.borrow_mut().percent = Some(percent);
                self.refresh_files();
            }
            UiUpdate::UploadTooBig => {
                if self.attach.borrow().returned {
                    self.window.global::<BigFiles>().set_offer(true);
                } else {
                    self.show_error(t!(
                        "Los archivos pasan de tu límite de Discord y no se enviaron."
                    ));
                }
            }
            UiUpdate::Sent { seq, message } => {
                // Also a late answer to a row the TTL marked failed.
                let found = settle_pending(&mut self.state.borrow_mut().pending, seq, Ok(message));
                if found {
                    self.refresh_messages();
                }
            }
            UiUpdate::SendFailed { seq } => {
                // The row stays, marked, with its text (I14); retry allowed.
                let failed = settle_pending(&mut self.state.borrow_mut().pending, seq, Err(()));
                if failed {
                    self.refresh_messages();
                }
            }
            UiUpdate::ChannelDenied(ch) => self.channel_denied(ch),
            UiUpdate::NewerLoaded { channel } => {
                panes::on_channel(self, channel, || self.refresh_has_newer());
            }
            UiUpdate::DmOpened(ch) => self.dm_opened(ch),
            UiUpdate::Members { seq, found } => self.members_found(seq, found),
            UiUpdate::OlderLoaded { channel, start } => {
                panes::on_channel(self, channel, || {
                    // M1: the list may ask again (failed or empty page).
                    let n = self.window.get_older_epoch();
                    self.window.set_older_epoch(n.wrapping_add(1));
                    if start {
                        self.window.set_history_start(true);
                    }
                });
            }
            UiUpdate::Image { key, pixels } => self.image_arrived(key, pixels),
            UiUpdate::ImageFailed(key) => self.state.borrow_mut().images.failed(&key),
            UiUpdate::ImageDropped(key) => {
                self.state.borrow_mut().images.dropped(&key);
                self.dirty.set(self.dirty.get() | DIRTY_REASK);
            }
            UiUpdate::ReactionNames {
                channel,
                message,
                names,
            } => {
                if self.state.borrow().open == Some(channel)
                    && crate::plugins::enabled("WhoReacted")
                    && !extras::streamer_on(self)
                    && self
                        .state
                        .borrow()
                        .data
                        .iter()
                        .any(|r| r.id.parse::<u64>() == Ok(message))
                {
                    self.show_error(&names);
                }
            }
            UiUpdate::Error(text) => self.show_error(&text),
            // Los atiende `menu::on_update`.
            UiUpdate::Pins { .. } => {}
            // Los atiende `servers::on_update`.
            UiUpdate::Server(_) => {}
            // Los atiende `moderation::on_update`.
            UiUpdate::Roles(_) => {}
            // Los atiende `social::on_update`.
            UiUpdate::Social(_) => {}
            // Los atienden `threads::on_update` y `search::on_update`.
            UiUpdate::Threads(_) | UiUpdate::Search(_) | UiUpdate::Jumped { .. } => {}
            // Voz, selector y soundboard ya miraron si era suyo.
            UiUpdate::Media(_) => {}
            UiUpdate::VoiceStates { channel, users } => {
                sidebar::voice_changed(channel, !users.is_empty());
                let changed = self.speaking.borrow_mut().set(channel, &users);
                if self.panel.borrow().channel == Some(channel) {
                    let me = lock(&self.store).me().id;
                    crate::music::duck(users.iter().any(|u| u.0 != me && u.1));
                }
                // A VOICE_STATE_UPDATE may bring a new nick or avatar.
                let renamed = {
                    let s = lock(&self.store);
                    s.channel_ref(channel)
                        .and_then(|c| c.guild)
                        .is_some_and(|g| {
                            let users = users.iter().map(|u| u.0);
                            self.names.borrow_mut().refresh(&s, g, users, changed)
                        })
                };
                let flags = auto_camera::flags_changed(self, channel);
                // Membership comes from the Store; this list adds the rings.
                if (changed || renamed || flags)
                    && matches!(self.state.borrow().selection, Some(Selection::Guild(_)))
                {
                    self.refresh_channels();
                } else if self.panel.borrow().channel == Some(channel) {
                    // Cameras and Go Lives come with the voice states too.
                    self.refresh_stage();
                }
                call_view::voice_states(self, channel);
            }
            UiUpdate::VoiceConnected { channel, .. } => {
                voice_connected(
                    &mut self.panel.borrow_mut(),
                    &mut self.speaking.borrow_mut(),
                    &update,
                );
                // «Llamar» rings once the call is confirmed.
                let ring = self.panel.borrow_mut().take_ring();
                if let Some(cmd) = ring {
                    self.command(cmd);
                }
                let watch = self.panel.borrow_mut().take_watch();
                if let Some(user) = watch {
                    self.set_focus(Some(Focus { user, stream: true }));
                }
                // Answered (here or by joining the DM call): stop ringing.
                self.stop_ring(Some(channel));
                self.refresh_voice();
            }
            // I10: the network side dropped the focused video.
            UiUpdate::FocusCleared => self.clear_focus(),
            // C3: the connection is being set up again; our captures and
            // the stream we watched were stopped with it.
            UiUpdate::VoiceReconnecting { .. } => {
                self.panel.borrow_mut().apply(&update);
                self.clear_focus();
                self.refresh_voice();
            }
            UiUpdate::VoiceDisconnected { .. } => {
                let old = self.panel.borrow().channel;
                let notice = self.panel.borrow_mut().apply(&update);
                if let Some(ch) = old {
                    self.speaking.borrow_mut().clear(ch);
                }
                crate::music::duck(false);
                {
                    let mut v = self.video.borrow_mut();
                    v.focus = None;
                    v.unsupported = false;
                    v.screen = false;
                    v.camera = false;
                    v.shown
                        .clear(|image| call_popout::show(&self.window, image));
                }
                self.refresh_voice();
                if let Some(text) = notice {
                    self.show_error(&text);
                }
            }
            UiUpdate::VideoFrame {
                user,
                stream,
                info,
                frame,
            } => self.video_frame(Focus { user, stream }, info, frame.0),
            UiUpdate::CameraPreview(rgb) => call_view::camera_preview(self, &rgb),
            UiUpdate::VideoUnsupported { user, stream } => {
                let focused = self.video.borrow().focus == Some(Focus { user, stream });
                if focused {
                    self.video.borrow_mut().unsupported = true;
                    self.refresh_stage();
                }
            }
            UiUpdate::StreamEnded { user } => {
                let watching = self.video.borrow().focus == Some(Focus { user, stream: true });
                if watching {
                    self.clear_focus();
                    self.show_error(t!("La transmisión terminó."));
                }
            }
            UiUpdate::Sharing { target, on } => {
                {
                    let mut v = self.video.borrow_mut();
                    match target {
                        ShareTarget::Screen => v.screen = on,
                        ShareTarget::Camera => v.camera = on,
                    }
                }
                // The camera stopped by itself (helper gone, failed start):
                // the network side must not keep wishing it on, or the
                // next video change would start it again unasked.
                if target == ShareTarget::Camera && !on {
                    self.command(UiCommand::Share {
                        target,
                        on: false,
                        channel: None,
                    });
                }
                self.refresh_voice();
            }
            UiUpdate::IncomingCall { channel, from } => {
                self.incoming_call(channel, from);
                call_view::calls_changed(self);
            }
            UiUpdate::CallStopped(channel) => {
                self.stop_ring(Some(channel));
                call_view::calls_changed(self);
            }
            UiUpdate::LoggedOut {
                requested,
                token_deleted,
            } => {
                if token_deleted {
                    space::signed_out();
                }
                self.logged_out(match (requested, token_deleted) {
                    (_, false) => t!(LOGOUT_NOT_DELETED),
                    (true, true) => t!(LOGOUT_DONE),
                    (false, true) => t!(LOGGED_OUT_NOTICE),
                });
            }
            UiUpdate::NetStopped => {
                self.net_stopped.set(true);
                self.show_error(t!(NET_STOPPED));
            }
            // Handled by `members::on_update`, `card::on_update` and `profile::on_update`.
            UiUpdate::MemberList | UiUpdate::UserCard { .. } | UiUpdate::UserNote { .. } => {}
            UiUpdate::Profile(_)
            | UiUpdate::ProfileSaved
            | UiUpdate::ProfileFailed(_)
            | UiUpdate::Me => {}
        }
    }

    /// Asks the network thread to log out; once it has ended (I3) the
    /// token is deleted here, on a worker thread, and the login shown.
    fn logout(&self) {
        crate::music::shutdown();
        if !self.net_stopped.get() {
            self.stop.logout();
            return;
        }
        let generation = self.generation;
        std::thread::spawn(move || {
            let deleted = token::forget();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(c) = current().filter(|c| c.generation == generation) {
                    if deleted {
                        space::signed_out();
                    }
                    c.logged_out(if deleted {
                        t!(LOGOUT_DONE)
                    } else {
                        t!(LOGOUT_NOT_DELETED)
                    });
                }
            });
        });
    }

    /// Acknowledges the open channel when the user is looking at it and it
    /// has unread messages; the Store allows one ack per 3 s per channel,
    /// a held one is retried when the wait ends.
    fn maybe_ack(&self, ch: u64) {
        // Also the other side: each acknowledges with its own rows.
        if !self.watching(ch) || self.state.borrow().open != Some(ch) {
            return;
        }
        let ack = view_ack(
            &mut lock(&self.store),
            ch,
            &self.state.borrow().data,
            Instant::now(),
        );
        match ack {
            // The lists change when the network thread reports the ack
            // accepted (`Channels`); a full queue leaves the channel unread.
            Ack::Now(message) => {
                let sent = self.commands.try_send(UiCommand::MarkRead {
                    channel: ch,
                    message,
                });
                if sent.is_err() {
                    lock(&self.store).ack_failed(ch);
                }
            }
            Ack::Later(wait) if !self.ack_timer.running() => {
                let generation = self.generation;
                self.ack_timer.start(TimerMode::SingleShot, wait, move || {
                    if let Some(c) = current().filter(|c| c.generation == generation) {
                        c.ack_open();
                    }
                });
            }
            Ack::Later(_) | Ack::No => {}
        }
    }

    /// Acknowledges what is open, in both sides.
    fn ack_open(&self) {
        let ack = || {
            let open = self.state.borrow().open;
            if let Some(ch) = open {
                self.maybe_ack(ch);
            }
        };
        ack();
        panes::in_idle(self, ack);
    }

    /// A known, openable channel the user may see.
    fn can_open(&self, ch: u64) -> bool {
        channel_selection(&lock(&self.store), ch).is_some()
    }

    /// Closes the open channel if it became hidden, denied or unknown: its
    /// rows, title and draft go, and «No tienes acceso» shows instead.
    fn enforce_access(&self) {
        panes::enforce_idle(self);
        let Some(ch) = self.state.borrow().open else {
            return;
        };
        if self.can_open(ch) {
            return;
        }
        self.clear_messages(None);
        // Its unsent text goes too: the conversation is no longer ours.
        self.drafts.borrow_mut().retain(|d| d.0 != ch);
        self.state.borrow_mut().auto_open = None;
        self.window.set_channel_title(SharedString::new());
        self.window.set_empty_text(t!(NO_ACCESS).into());
        self.refresh_channels();
    }

    /// Keeps the editor's text for `from` and loads `to`'s draft; reply and
    /// edit state never carry over to another conversation.
    fn switch_draft(&self, from: Option<u64>, to: Option<u64>) {
        if let Some(from) = from {
            self.keep_draft(from, &self.draft());
        }
        let mut drafts = self.drafts.borrow_mut();
        let text = to
            .and_then(|to| {
                let i = drafts.iter().position(|d| d.0 == to)?;
                Some(drafts.remove(i).1)
            })
            .unwrap_or_default();
        drop(drafts);
        // Chosen files belong to the conversation they were chosen in; an
        // upload in flight still ends (and reports) on its own.
        self.attach.borrow_mut().switched(to);
        self.refresh_files();
        self.window.invoke_reset_composer();
        editor::switched(self);
        self.set_draft(text);
        self.window
            .set_composer_channel(to.map(|c| c.to_string()).unwrap_or_default().into());
    }

    /// Keeps `text` as the unsent draft of `ch`.
    fn keep_draft(&self, ch: u64, text: &str) {
        let mut drafts = self.drafts.borrow_mut();
        drafts.retain(|d| d.0 != ch);
        if !text.trim().is_empty() {
            if drafts.len() == MAX_DRAFTS {
                drafts.remove(0);
            }
            drafts.push((ch, text.to_owned()));
        }
    }

    /// The editor's text in the side the state describes.
    fn draft(&self) -> SharedString {
        let g = self.window.global::<crate::Panes>();
        panes::draft(&g, panes::side(self))
    }

    fn set_draft(&self, text: impl Into<SharedString>) {
        let g = self.window.global::<crate::Panes>();
        panes::set_draft(&g, panes::side(self), text.into());
    }

    /// Stops the clip that plays in the chat if its message is one of these.
    fn stop_clip_of(&self, mine: &dyn Fn(&str) -> bool) {
        let playing = self.window.global::<crate::ChatVideo>().get_message();
        if mine(&playing) {
            chat_video::stop(self);
        }
    }

    fn logged_out(&self, notice: &str) {
        panes::hide_float(self);
        chat_video::stop(self);
        // The thread is ending (it sent LoggedOut or NetStopped): reaped
        // apart, so the UI never waits for it (final review I4).
        if let Some(j) = self.join.borrow_mut().take() {
            reap(j);
        }
        // Show the login first so the event loop keeps a window open.
        if let Err(e) = show_login(Rc::clone(&self.spawner), notice) {
            eprintln!("ui: no se pudo abrir el inicio de sesión: {e}");
        }
        let _ = self.window.hide();
        let generation = self.generation;
        slint::Timer::single_shot(Duration::ZERO, move || {
            CURRENT.with(|c| {
                let mut c = c.borrow_mut();
                if c.as_ref().is_some_and(|x| x.generation == generation) {
                    c.take();
                }
            });
        });
    }

    /// Discord refused to open `ch` (403). An automatic pick silently moves
    /// on to the next readable channel; a channel the user chose gets a
    /// notice; a late answer for a channel already left is ignored.
    fn channel_denied(&self, ch: u64) {
        if panes::idle_side(self, ch).is_some() {
            self.show_error(t!(NO_ACCESS));
            panes::enforce_idle(self);
            return;
        }
        let mut st = self.state.borrow_mut();
        match denied_action(ch, st.open, st.auto_open) {
            Denied::Ignore => {}
            Denied::Notice => {
                drop(st);
                self.show_error(t!(NO_ACCESS));
                // The network thread marked it denied: close it.
                self.enforce_access();
            }
            Denied::TryNext => {
                let next = (!st.auto_candidates.is_empty()).then(|| st.auto_candidates.remove(0));
                st.auto_open = next;
                let sel = st.selection;
                drop(st);
                match next {
                    Some(next) => self.open(next),
                    None => {
                        self.clear_messages(None);
                        self.refresh_channels();
                        self.window.set_empty_text(empty_text(sel).into());
                    }
                }
            }
        }
    }

    fn show_error(&self, text: &str) {
        self.window.set_error_text(text.into());
        self.window.invoke_show_toast();
    }

    /// Queues a command; a full queue is reported to the user. Voice
    /// commands take the one ordered wish channel (E02, C1): hanging up,
    /// muting or stopping a share gets through at once, in order.
    fn command(&self, cmd: UiCommand) -> bool {
        let outgoing = matches!(&cmd, UiCommand::RingCall { .. });
        match crate::net::route(&self.stop, &self.commands, cmd) {
            crate::net::Routed::Sent => {
                if outgoing {
                    crate::sounds::outgoing();
                }
                true
            }
            crate::net::Routed::Full => {
                self.show_error(t!(QUEUE_FULL));
                false
            }
            crate::net::Routed::Closed => false,
        }
    }

    fn refresh_servers(&self) {
        let sel = self.state.borrow().selection;
        let scale = self.scale();
        let s = lock(&self.store);
        let mut items = server_items(s.guilds(), sel, &|x| server_read(&s, x));
        let mut wanted = Vec::new();
        let closed = sidebar::closed_guilds(&s);
        {
            let mut cache = self.images.borrow_mut();
            // Item 0 is the DM button.
            for (item, g) in items.iter_mut().skip(1).zip(s.guilds()) {
                let Some(req) = g
                    .icon
                    .as_deref()
                    .and_then(|h| guild_icon_req(g.id, h, scale))
                else {
                    continue;
                };
                match cache.get(&req.key) {
                    Some(px) => item.icon = px.image(),
                    // Dentro de una carpeta cerrada: al abrirla.
                    None if closed.contains(&g.id) => {}
                    None => wanted.push(req),
                }
            }
        }
        // Las solicitudes de amistad cuentan en el botón de MD.
        items[0].mentions = items[0].mentions.saturating_add(social::pending(self, &s));
        menu::after_servers(self, &s, &items);
        let items = sidebar::with_folders(self, &s, items, &mut wanted);
        drop(s);
        sync_model(&self.servers, items);
        self.request(wanted);
    }

    fn refresh_channels(&self) {
        let (sel, open) = {
            let st = self.state.borrow();
            (st.selection, st.open)
        };
        let page = forum::shown().filter(|_| panes::page_here(self));
        let s = lock(&self.store);
        let read = |c: &Channel| read_of(&s, c);
        let items = match sel {
            Some(Selection::Dms) => dm_channel_items(s.dms(), open, &read),
            Some(Selection::Guild(g)) => s
                .guilds()
                .iter()
                .find(|x| x.id == g)
                .map(|x| guild_rows(&s, &x.channels, open.or(page), &read))
                .unwrap_or_default(),
            None => Vec::new(),
        };
        let mut items = items;
        let mut wanted = Vec::new();
        if sel == Some(Selection::Dms) {
            let scale = self.scale();
            let mut cache = self.images.borrow_mut();
            for item in &mut items {
                // By id through the Store's index (final review I4: no
                // scan of every DM per row).
                let Some(req) = item
                    .id
                    .parse::<u64>()
                    .ok()
                    .and_then(|id| s.dm(id))
                    .and_then(|d| match d.dm_avatar()? {
                        // Id 0: el icono de un grupo.
                        (0, hash) => social::group_icon_req(d.id, hash, scale),
                        (user, hash) => list_avatar_req(*user, hash, scale),
                    })
                else {
                    continue;
                };
                match cache.get(&req.key) {
                    Some(px) => item.avatar = px.image(),
                    None => wanted.push(req),
                }
            }
        }
        if sel == Some(Selection::Dms) {
            call_view::mark_dm_rows(&s, &mut items);
            rich::dress_dms(&s, &mut items);
        }
        if let Some(Selection::Guild(g)) = sel {
            self.fill_voice(&s, g, &mut items, &mut wanted);
        }
        self.window
            .global::<crate::Sidebar>()
            .set_awake(self.visible.get());
        sidebar::sync_offline(self, &s);
        sidebar::dress(&mut items);
        wanted.extend(sidebar::banner(self, &s, sel));
        menu::after_channels(self, &s, sel);
        drop(s);
        sync_model(&self.channels, items);
        self.request(wanted);
        self.refresh_title();
        panes::in_idle(self, || self.refresh_title());
        threads::refresh_bar(self);
        // The call screen is in the main side, whichever shows its DM.
        let in_call = self.panel.borrow().channel;
        let here = sel == Some(Selection::Dms) && open.is_some() && open == in_call;
        let aside = in_call.filter(|&ch| panes::idle_side(self, ch).is_some());
        let aside = aside.is_some_and(|ch| lock(&self.store).dm(ch).is_some());
        self.window.set_call_open(here);
        self.window.set_call_here(here || aside);
        self.refresh_stage();
        social::sync(self);
    }

    /// Title and kind of the open conversation.
    fn refresh_title(&self) {
        self.refresh_plugin_title();
        let (sel, open) = {
            let st = self.state.borrow();
            (st.selection, st.open)
        };
        let s = lock(&self.store);
        let title = open.map(|ch| open_title(&s, ch)).unwrap_or_default();
        let group = open
            .and_then(|ch| s.dm(ch))
            .is_some_and(|d| d.kind == ChannelKind::GroupDm);
        let lock_text = open
            .and_then(|ch| composer_lock(&s, ch))
            .unwrap_or_default();
        let is_thread = open.is_some_and(|ch| s.thread(ch).is_some());
        drop(s);
        let w = &self.window;
        w.set_channel_title(title.into());
        w.set_group_open(group);
        w.set_composer_locked(lock_text.into());
        w.set_thread_open(is_thread);
        w.set_dm_open(sel == Some(Selection::Dms));
        privacy_ui::dm_warning(self);
    }

    /// The video stage: who is in the call, with camera or Go Live, and
    /// the stream shown big.
    fn refresh_stage(&self) {
        call_view::refresh(self);
        auto_camera::check(self);
    }

    /// Una pulsación de «En directo» también entra en la llamada.
    fn join_stream(&self, ch: u64, user: u64) {
        let joining = self.panel.borrow().channel == Some(ch);
        if !joining && !self.join_voice(ch) {
            self.show_error(t!("No se pudo entrar al canal para ver el directo."));
            return;
        }
        let ready = self.panel.borrow_mut().watch(user);
        if let Some(user) = ready {
            self.set_focus(Some(Focus { user, stream: true }));
            return;
        }
        let generation = self.generation;
        self.watch_timer
            .start(TimerMode::SingleShot, Duration::from_secs(15), move || {
                if let Some(c) = current().filter(|c| c.generation == generation)
                    && c.panel.borrow_mut().cancel_watch()
                {
                    c.show_error(t!(
                        "No se abrió el directo. La conexión de voz tardó más de 15 segundos."
                    ));
                }
            });
    }

    /// Watch a camera or a Go Live (`None`: nothing). One stream at a time.
    fn set_focus(&self, focus: Option<Focus>) {
        self.watch_timer.stop();
        self.panel.borrow_mut().cancel_watch();
        let old = self.video.borrow().focus;
        if old == focus {
            return;
        }
        let cmd = match (old, focus) {
            (_, Some(Focus { user, stream: true })) => UiCommand::WatchStream(user),
            (
                _,
                Some(Focus {
                    user,
                    stream: false,
                }),
            ) => UiCommand::FocusCamera(Some(user)),
            (Some(Focus { stream: true, .. }), None) => UiCommand::StopWatching,
            (_, None) => UiCommand::FocusCamera(None),
        };
        if !self.command(cmd) {
            return;
        }
        {
            let mut v = self.video.borrow_mut();
            v.focus = focus;
            v.unsupported = false;
            // The old stream's picture goes, and with it its lease.
            v.shown
                .clear(|image| call_popout::show(&self.window, image));
        }
        self.refresh_stage();
    }

    /// The stream we watched ended on the network side.
    fn clear_focus(&self) {
        {
            let mut v = self.video.borrow_mut();
            v.focus = None;
            v.unsupported = false;
            v.shown
                .clear(|image| call_popout::show(&self.window, image));
        }
        self.refresh_stage();
    }

    fn video_frame(
        &self,
        from: Focus,
        info: crate::video::StreamInfo,
        frame: crate::video::FrameRef,
    ) {
        let mut v = self.video.borrow_mut();
        if v.focus != Some(from) {
            // A late picture of the previous focus (also the same user's
            // camera after switching to their Go Live): drop its lease.
            return;
        }
        let first = v.shown.is_empty() || v.unsupported;
        v.unsupported = false;
        // Property first, then the old lease (H3: no copy on write).
        v.shown
            .replace(frame, |image| call_popout::show(&self.window, image));
        drop(v);
        call_view::stream_label(self, info);
        if first {
            self.refresh_stage();
        }
    }

    fn toggle_share(&self, target: ShareTarget) {
        self.share(target, true);
    }

    /// The quality dialog's «Compartir»: starts the screen share (never
    /// stops one).
    fn start_share(&self, target: ShareTarget) {
        self.share(target, false);
    }

    /// `toggle`: the button (stops a running share, and asks the quality
    /// before a screen share); otherwise only starts.
    fn share(&self, target: ShareTarget, toggle: bool) {
        if crate::guard::hidden() {
            return;
        }
        let on = {
            let v = self.video.borrow();
            match target {
                ShareTarget::Screen => !v.screen,
                ShareTarget::Camera => !v.camera,
            }
        };
        let (connected, channel) = {
            let p = self.panel.borrow();
            (p.connected, p.channel)
        };
        // A1 review N3: stopping is always possible; starting needs a call.
        if on && !connected || !on && !toggle {
            return;
        }
        // Bloqueada no se enciende nada; ni la cámara al contestar.
        if on && !space::allows(self, Act::Other) {
            return;
        }
        // A screen share asks for the screen and quality first.
        if on && toggle && target == ShareTarget::Screen {
            self.open_share_dialog();
            return;
        }
        // Shown at once, so «Parar» is there while it starts (C4, N2); a
        // refused or failed start turns it off again.
        self.video.borrow_mut().set_sharing(target, on);
        let sent = self.command(UiCommand::Share {
            target,
            on,
            channel: channel.filter(|_| on),
        });
        if !sent {
            self.video.borrow_mut().set_sharing(target, !on);
        }
        self.refresh_voice();
    }

    /// The big panel's size, from Slint in logical pixels. It changes on
    /// every frame of the stage's height animation and while the window
    /// is dragged: only the size it settles on goes to the decoder.
    fn video_panel(&self, lw: f32, lh: f32) {
        let scale = self.scale();
        let px = |l: f32| (l * scale).round().clamp(1.0, 4096.0) as u32;
        self.video.borrow_mut().pending_panel = Some((px(lw), px(lh)));
        let generation = self.generation;
        // Restarts the wait if it was running.
        self.panel_timer
            .start(TimerMode::SingleShot, PANEL_SETTLE, move || {
                if let Some(c) = current().filter(|c| c.generation == generation) {
                    c.send_panel();
                }
            });
    }

    fn send_panel(&self) {
        let panel = {
            let mut v = self.video.borrow_mut();
            let Some(panel) = v.pending_panel.take() else {
                return;
            };
            if std::mem::replace(&mut v.panel, panel) == panel {
                return;
            }
            panel
        };
        self.command(UiCommand::VideoPanel {
            w: panel.0,
            h: panel.1,
        });
    }

    /// Members (avatar, name, speaking ring) under each voice channel of
    /// guild `g`, and the call we are in.
    fn fill_voice(&self, s: &Store, g: u64, items: &mut [ChannelItem], wanted: &mut Vec<ImageReq>) {
        let scale = self.scale();
        let in_call = self.panel.borrow().channel;
        let speaking = self.speaking.borrow();
        let mut models = self.voice_models.borrow_mut();
        let mut cache = self.images.borrow_mut();
        let mut names = self.names.borrow_mut();
        let mut kept = Vec::new();
        for item in items.iter_mut().filter(|i| i.kind == "voice") {
            let Ok(ch) = item.id.parse::<u64>() else {
                continue;
            };
            item.in_call = in_call == Some(ch);
            let members: Vec<VoiceMember> = s
                .voice()
                .in_channel(ch)
                .map(|v| {
                    let (name, hash) = names
                        .get(s, g, v.user)
                        .unwrap_or_else(|| (t!("Alguien").into(), None));
                    let mut avatar = slint::Image::default();
                    if let Some(req) = hash.as_deref().and_then(|h| {
                        voice_avatar_req(v.user, h, visual::list(VOICE_AVATAR_SIDE), scale)
                    }) {
                        match cache.get(&req.key) {
                            Some(px) => avatar = px.image(),
                            None => wanted.push(req),
                        }
                    }
                    VoiceMember {
                        id: v.user.to_string().into(),
                        initials: initials(&name).chars().take(2).collect::<String>().into(),
                        name: name.into(),
                        avatar,
                        speaking: speaking.is(ch, v.user),
                        mute: v.mute,
                        deaf: v.deaf,
                        stream: v.stream,
                        camera: v.video,
                    }
                })
                .collect();
            if members.is_empty() {
                continue;
            }
            let model = models.entry(ch).or_default();
            sync_model(model, members);
            item.members = ModelRc::from(Rc::clone(model));
            kept.push(ch);
        }
        models.retain(|ch, _| kept.contains(ch));
    }

    /// The voice panel and the call highlights, after a voice change.
    fn refresh_voice(&self) {
        hotkeys::sync(self);
        let (title, status, connected, muted, deaf, privacy) = {
            let p = self.panel.borrow();
            let title = p.channel.map(|ch| {
                let s = lock(&self.store);
                let name = channel_name(&s, ch).unwrap_or_else(|| t!("Llamada").into());
                match s.channel_ref(ch).and_then(|c| c.guild) {
                    Some(g) => {
                        let guild = s
                            .guilds()
                            .iter()
                            .find(|x| x.id == g)
                            .map(|x| display_line(&x.name))
                            .unwrap_or_default();
                        format!("{name} / {guild}")
                    }
                    None => tf!("Llamada con {}", name),
                }
            });
            (
                title.unwrap_or_default(),
                p.status(),
                p.connected,
                p.mic_off(),
                p.deaf,
                p.privacy_text(),
            )
        };
        self.window.set_voice_title(title.into());
        self.window.set_voice_status(status.into());
        self.window.set_voice_connected(connected);
        self.window.set_voice_muted(muted);
        self.window.set_voice_deafened(deaf);
        self.window.set_voice_privacy(privacy.into());
        {
            let v = self.video.borrow();
            self.window.set_sharing_screen(v.screen);
            self.window.set_sharing_camera(v.camera);
        }
        self.refresh_share_bar();
        extras::streamer_changed(self);
        soundboard::call_changed(self);
        self.refresh_channels();
    }

    /// A click on a voice channel, «Llamar» or «Aceptar».
    /// `true` if the join was queued.
    fn join_voice(&self, ch: u64) -> bool {
        let guild = {
            let s = lock(&self.store);
            if !s.channel_visible(ch) {
                return false;
            }
            match s.channel_ref(ch) {
                Some(c) => c.guild,
                None => return false,
            }
        };
        if self.panel.borrow().channel == Some(ch) {
            return false;
        }
        let before = self.panel.borrow().clone();
        let cmd = self.panel.borrow_mut().join(guild, ch);
        hotkeys::sync(self);
        let queued = self.command(cmd);
        if !queued {
            // A2-02: the old call goes on; keep its panel and hang-up.
            self.panel.borrow_mut().restore(before);
        }
        self.stop_ring(Some(ch));
        self.refresh_voice();
        queued
    }

    /// Feature 17: fills the audio settings. The popup shows at once with
    /// the people of the call; the device lists come from another thread
    /// (A2-04: WASAPI may be slow) and fill in when they arrive.
    fn open_audio_settings(&self) {
        let audio = self.window.global::<crate::AudioSettings>();
        let in_call = self.panel.borrow().channel.is_some();
        audio.set_in_call(in_call);
        audio_ui::fill(&self.window);
        let volumes: Vec<crate::UserVolume> = match self.panel.borrow().channel {
            Some(ch) => {
                let s = lock(&self.store);
                let me = s.me().id;
                let guild = s.channel_ref(ch).and_then(|c| c.guild);
                s.voice()
                    .in_channel(ch)
                    .filter(|v| v.user != me)
                    .map(|v| crate::UserVolume {
                        id: v.user.to_string().into(),
                        name: user_info(&s, v.user, guild)
                            .map_or_else(|| t!("Alguien").into(), |(name, _)| name)
                            .into(),
                        percent: i32::from(crate::audio_prefs::user(v.user).volume),
                        muted: crate::audio_prefs::user(v.user).muted,
                    })
                    .collect()
            }
            None => Vec::new(),
        };
        audio.set_volumes(ModelRc::new(VecModel::from(volumes)));
        let asked = AUDIO_ROWS.with_borrow_mut(|rows| {
            rows.asked += 1;
            rows.asked
        });
        let weak = self.window.as_weak();
        let _ = std::thread::Builder::new()
            .name("audio-settings".into())
            .spawn(move || {
                let (inputs, outputs) = crate::audio::list_devices();
                let _ = weak.upgrade_in_event_loop(move |w| {
                    // A newer opening already asked again.
                    if AUDIO_ROWS.with_borrow(|rows| rows.asked) != asked {
                        return;
                    }
                    let (input, output) = crate::audio::chosen_devices();
                    let audio = w.global::<crate::AudioSettings>();
                    let model = |labels: Vec<String>| {
                        let items: Vec<SharedString> =
                            labels.into_iter().map(SharedString::from).collect();
                        ModelRc::new(VecModel::from(items))
                    };
                    let (labels, ins, index) = crate::audio::settings_rows(&inputs, input.as_ref());
                    audio.set_inputs(model(labels));
                    audio.set_input_index(i32::try_from(index).unwrap_or(0));
                    let (labels, outs, index) =
                        crate::audio::settings_rows(&outputs, output.as_ref());
                    audio.set_outputs(model(labels));
                    audio.set_output_index(i32::try_from(index).unwrap_or(0));
                    AUDIO_ROWS.with_borrow_mut(|rows| {
                        rows.inputs = ins;
                        rows.outputs = outs;
                    });
                });
            });
    }

    /// Feature 17: the microphone (`input`) or the speakers chosen in the
    /// settings; the other direction keeps its choice (A2-01). A call in
    /// progress keeps its devices until the next one (R31).
    fn pick_audio_device(&self, input: bool, index: i32) {
        let choice = AUDIO_ROWS.with_borrow(|rows| {
            let list = if input { &rows.inputs } else { &rows.outputs };
            usize::try_from(index)
                .ok()
                .and_then(|i| list.get(i).cloned())
        });
        // Rows not filled in yet: nothing to choose from.
        let Some(choice) = choice else {
            return;
        };
        if input {
            crate::audio::set_input(choice);
        } else {
            crate::audio::set_output(choice);
        }
    }

    fn hang_up(&self) {
        let cmd = self.panel.borrow_mut().hang_up();
        if let Some(cmd) = cmd {
            self.command(cmd);
        }
        self.refresh_voice();
    }

    /// Mute or deafen (buttons or keyboard), also outside a call: the
    /// network thread keeps the flags for the next one.
    fn shortcut(&self, action: Shortcut) {
        if crate::guard::hidden() {
            return;
        }
        if action == Shortcut::Mute && hotkeys::manual(self) {
            return;
        }
        let cmds = match action {
            Shortcut::Mute => self.panel.borrow_mut().toggle_mute(),
            Shortcut::Deaf => self.panel.borrow_mut().toggle_deaf(),
        };
        for cmd in cmds {
            self.command(cmd);
        }
        self.refresh_voice();
    }

    /// `IncomingCall`: balloon, ring window and tone, for at most 30 s.
    fn incoming_call(&self, channel: u64, from: Option<u64>) {
        if crate::guard::hidden() {
            return;
        }
        let in_call = self.panel.borrow().channel;
        // Do Not Disturb silences the tone only: balloon and window stay.
        let dnd = dnd(&lock(&self.store));
        let ring = self
            .ringer
            .borrow_mut()
            .incoming(channel, from, in_call, dnd, Instant::now());
        let Some(start) = ring else {
            return;
        };
        let ring = start.ring;
        // A call that replaces another one (I-2): its window, tone and
        // timer go first, so no window is left behind.
        self.close_ring();
        let name = self.caller_name(channel, from);
        self.channel_balloon(
            channel,
            t!("Llamada entrante"),
            &tf!("{} te está llamando", name),
            true,
        );
        // Shown without taking the focus from whatever the user is in.
        NO_ACTIVATE.set(true);
        let window = RingWindow::new();
        NO_ACTIVATE.set(false);
        match window {
            Ok(w) => {
                // Before showing: the window animates nothing with reduce-motion.
                w.set_reduce_motion(self.window.global::<crate::Theme>().get_reduce_motion());
                crate::plugins::inherit(&self.window, &w.global::<crate::Theme>());
                let generation = self.generation;
                w.on_accept(move || {
                    if let Some(c) = current().filter(|c| c.generation == generation) {
                        c.answer(channel);
                    }
                });
                // Decline and the close button always hide their own window,
                // whatever rings now.
                let own = w.as_weak();
                w.on_decline(move || {
                    if let Some(w) = own.upgrade() {
                        let _ = w.hide();
                    }
                    if let Some(c) = current().filter(|c| c.generation == generation) {
                        c.decline(channel);
                    }
                });
                // The close button declines too.
                w.window().on_close_requested(move || {
                    if let Some(c) = current().filter(|c| c.generation == generation) {
                        c.decline(channel);
                    }
                    CloseRequestResponse::HideWindow
                });
                *self.ring_window.borrow_mut() = Some(w);
                self.refresh_ring_window();
                // Showing activates the window: if the user was typing in
                // ours, the keyboard focus goes back to it at once (Windows
                // does not let us take it from another app anyway).
                let main = crate::system::native_hwnd(self.window.window());
                let typing_here = crate::system::is_foreground(main);
                if let Some(w) = self.ring_window.borrow().as_ref()
                    && let Err(e) = w.show()
                {
                    eprintln!("ui: no se pudo mostrar el timbre: {e}");
                }
                if typing_here && let Some(h) = main {
                    crate::system::bring_to_front(h);
                }
            }
            Err(e) => eprintln!("ui: no se pudo crear el timbre: {e}"),
        }
        *self.ring_player.borrow_mut() = if ring.sound {
            RingPlayer::start()
        } else {
            None
        };
        let generation = self.generation;
        self.ring_timer
            .start(TimerMode::SingleShot, crate::call::RING_MAX, move || {
                if let Some(c) = current().filter(|c| c.generation == generation)
                    && c.ringer.borrow_mut().expire(Instant::now())
                {
                    c.close_ring();
                }
            });
    }

    /// «Aceptar» en el timbre, o su atajo. Bloqueada se contesta como en un
    /// teléfono: solo la voz, con la cámara apagada (`share` no la enciende) y
    /// sin abrir la conversación ni quitar la pantalla, que tiene los botones
    /// de la llamada.
    fn answer(&self, channel: u64) {
        // C4: a call never runs without its controls.
        if !space::allows(self, Act::Answer) || !self.show_window() {
            return;
        }
        if !space::locked(self) {
            // Como Discord: se abre la conversación de la llamada.
            show_channel(channel);
        }
        self.join_voice(channel);
    }

    /// «Rechazar» or the ring window's X: stop the ring for us only.
    fn decline(&self, channel: u64) {
        let me = lock(&self.store).me().id;
        self.command(crate::call::decline(channel, me));
        self.stop_ring(Some(channel));
    }

    /// Who calls: the caller's name, or the DM's.
    fn caller_name(&self, channel: u64, from: Option<u64>) -> String {
        let s = lock(&self.store);
        from.and_then(|u| user_info(&s, u, None))
            .map(|(name, _)| name)
            .or_else(|| channel_name(&s, channel))
            .unwrap_or_else(|| t!("Alguien").into())
    }

    /// Who calls, in the ring window; the avatar comes once it is loaded.
    /// Under the lock screen, and in streamer mode, it says neither who nor
    /// shows a face.
    fn refresh_ring_window(&self) {
        let Some(ring) = self.ringer.borrow().current() else {
            return;
        };
        let window = self.ring_window.borrow();
        let Some(w) = window.as_ref() else {
            return;
        };
        let private = space::private(self);
        w.set_nameless(private);
        if private {
            w.set_caller(t!("Llamada entrante").into());
            w.set_subtitle(
                if extras::streamer_on(self) {
                    t!("Oculta por el modo streamer.")
                } else {
                    t!("DisCol está bloqueado")
                }
                .into(),
            );
            w.set_initials("".into());
            w.set_avatar(slint::Image::default());
            return;
        }
        let name = self.caller_name(ring.channel, ring.from);
        w.set_caller(name.as_str().into());
        w.set_subtitle(call_view::ring_subtitle(&lock(&self.store), ring.channel).into());
        let hash = {
            let s = lock(&self.store);
            let user = ring.from.or_else(|| {
                s.dm(ring.channel)
                    .and_then(|d| d.dm_avatar().map(|a| a.0).filter(|&u| u != 0))
            });
            user.and_then(|u| user_info(&s, u, None).and_then(|(_, h)| h.map(|h| (u, h))))
        };
        w.set_initials(initials(&name).chars().take(2).collect::<String>().into());
        let Some(req) =
            hash.and_then(|(u, h)| voice_avatar_req(u, &h, RING_AVATAR_SIDE, self.scale()))
        else {
            return;
        };
        let cached = self.images.borrow_mut().get(&req.key).cloned();
        match cached {
            Some(px) => w.set_avatar(px.image()),
            None => {
                drop(window);
                self.request(vec![req]);
            }
        }
    }

    /// Stops the ring of `channel` (any with `None`): window and tone.
    fn stop_ring(&self, channel: Option<u64>) {
        if self.ringer.borrow_mut().stop(channel) {
            self.close_ring();
        }
    }

    fn close_ring(&self) {
        self.ring_timer.stop();
        self.ring_player.borrow_mut().take();
        if let Some(w) = self.ring_window.borrow_mut().take() {
            let _ = w.hide();
            // Freed after the event: this may run inside its own callback.
            slint::Timer::single_shot(Duration::ZERO, move || drop(w));
        }
    }

    fn select_server(&self, id: &str) {
        if sidebar::toggle_folder(self, id) {
            return;
        }
        let sel = if id == DMS_ID {
            Selection::Dms
        } else {
            match id.parse() {
                Ok(g) => Selection::Guild(g),
                Err(_) => return,
            }
        };
        self.select(sel);
    }

    fn select_context(&self, sel: Selection) {
        self.state.borrow_mut().selection = Some(sel);
        self.window.set_dms_selected(sel == Selection::Dms);
        self.refresh_servers();
        let title = match sel {
            Selection::Dms => t!("Mensajes directos").to_owned(),
            Selection::Guild(g) => lock(&self.store)
                .guilds()
                .iter()
                .find(|x| x.id == g)
                .map(|x| display_line(&x.name))
                .unwrap_or_default(),
        };
        self.window.set_server_title(title.into());
        self.refresh_plugin_title();
    }

    fn refresh_plugin_title(&self) {
        let state = self.state.borrow();
        let suffix = match state.selection {
            Some(Selection::Guild(g)) => {
                crate::plugins::server_title(&lock(&self.store), g, state.open)
            }
            _ => String::new(),
        };
        self.window.set_plugin_suffix(suffix.into());
    }

    fn select(&self, sel: Selection) {
        self.select_context(sel);
        // Readable channels in list order: the first opens, the others are
        // tried in turn if Discord refuses it.
        let mut readable: Vec<u64> = {
            let s = lock(&self.store);
            let read = |_: &Channel| (false, 0);
            match sel {
                Selection::Dms => dm_channel_items(s.dms(), None, &read),
                Selection::Guild(g) => s
                    .guilds()
                    .iter()
                    .find(|x| x.id == g)
                    .map(|x| guild_rows(&s, &x.channels, None, &read))
                    .unwrap_or_default(),
            }
            .into_iter()
            .filter(|c| matches!(c.kind.as_str(), "text" | "announcement" | "thread" | "dm"))
            .filter_map(|c| c.id.parse::<u64>().ok())
            .collect()
        };
        // «Mensajes directos» abre la página de amigos, no un MD.
        if sel == Selection::Dms {
            readable.clear();
        }
        // Nor what the other side already shows.
        readable.retain(|ch| panes::idle_side(self, *ch).is_none());
        let first = (!readable.is_empty()).then(|| readable.remove(0));
        {
            let mut st = self.state.borrow_mut();
            st.auto_open = first;
            st.auto_candidates = readable;
        }
        match first {
            Some(ch) => self.open(ch),
            None => {
                self.clear_messages(None);
                self.refresh_channels();
                self.window.set_empty_text(empty_text(Some(sel)).into());
            }
        }
    }

    fn clear_messages(&self, open: Option<u64>) {
        arrivals::discard(self, open);
        let two = panes::split(self);
        if two {
            self.stop_clip_of(&|id| self.state.borrow().data.iter().any(|r| r.id == id));
        } else {
            chat_video::stop(self);
        }
        chat_gif::stop(self);
        let previous = self.state.borrow().open;
        if previous != open {
            self.switch_draft(previous, open);
            // The picker and the suggestions belong to the old conversation.
            self.close_picker();
            menu::conversation_changed(self);
            // Translations, revealed messages and invite cards: the other
            // side may be using them.
            if !two {
                extras::conversation_changed(self);
                social::conversation_changed();
                invites::conversation_changed();
                privacy_ui::conversation_changed();
            }
            voice_notes::conversation_changed(self, open);
            rich::lily::chat_changed();
            self.clear_suggestions();
        }
        {
            let mut st = self.state.borrow_mut();
            if st.open != open {
                // A new opening: failed images get their retry back.
                st.images.new_channel();
                if let Some(ch) = open
                    && self.window.global::<crate::Theme>().get_history_nav()
                {
                    st.history.visit(ch);
                }
            }
            st.open = open;
        }
        self.clear_rows();
        // The upload status belongs to its own conversation.
        self.refresh_files();
        members::context_changed(self);
        forum::left(self);
        if previous != open {
            panes::changed(self);
            threads::conversation_changed(self);
            search::conversation_changed(self);
        }
    }

    /// The rows of the open conversation go; it stays open.
    fn clear_rows(&self) {
        {
            let mut st = self.state.borrow_mut();
            st.unread_mark = None;
            st.rows.clear();
            st.data.clear();
            st.shown.clear();
            st.aliases.clear();
            st.typing_user = None;
        }
        self.messages.borrow().set_vec(Vec::new());
        self.window.set_history_start(false);
        self.typing_timer.borrow().stop();
        self.window.set_typing_text(SharedString::new());
    }

    fn open(&self, ch: u64) {
        if !self.can_open(ch) {
            return;
        }
        quick::visited(ch);
        // Already in the other side: that one becomes the active.
        if let Some(i) = panes::idle_side(self, ch) {
            panes::activate(self, i);
            return;
        }
        if self.state.borrow().open != Some(ch) {
            self.clear_messages(Some(ch));
            messages::remember_unread(self, ch);
            selector::refresh_quick(self);
        }
        self.window.set_empty_text(SharedString::new());
        self.refresh_channels();
        // I11: the read ack comes from `maybe_ack` once rows are shown.
        self.command(UiCommand::OpenChannel { channel: ch });
    }

    /// The window got the keyboard focus back: the open channel may have
    /// unread messages the user now sees.
    fn focus_gained(&self) {
        self.ack_open();
        // Minimizada no se enfocaba ninguna cámara ni se movían los aros.
        auto_camera::check(self);
        call_view::arm_levels(self);
    }

    /// Rows of what is open, in both sides.
    fn refresh_messages(&self) {
        self.refresh_rows();
        panes::in_idle(self, || self.refresh_rows());
    }

    fn refresh_rows(&self) {
        // Hidden in the tray: no rows; `show_window` rebuilds them.
        if !self.visible.get() {
            return;
        }
        let mut st = self.state.borrow_mut();
        let Some(ch) = st.open else {
            return;
        };
        let batch;
        let rows = {
            let mut s = lock(&self.store);
            batch = s.take_arrivals(ch);
            let me = s.me().id;
            let st = &mut *st;
            let taken: Vec<u64> = st.aliases.iter().map(|a| a.0).collect();
            let confirmed = confirm_pending(&mut st.pending, s.messages(ch), me, &taken);
            st.aliases.extend(confirmed);
            if st.aliases.len() > MAX_ALIASES {
                let extra = st.aliases.len() - MAX_ALIASES;
                st.aliases.drain(..extra);
            }
            build_rows(
                &s,
                ch,
                &st.pending,
                &st.aliases,
                now_ms(),
                self.offset_min,
                self.scale(),
            )
        };
        let incoming = batch.messages;
        arrivals::present(&self.window, batch);
        let mut rows = rows;
        threads::decorate(self, ch, &mut rows);
        extras::decorate(self, ch, &mut rows);
        social::hide_blocked(self, ch, &mut rows);
        invites::dress(self, &mut rows);
        gallery::arrange(&mut rows);
        privacy_ui::blur_rows(self, &mut rows);
        if incoming[0] != 0 {
            navigation::announce(self, &incoming, &rows);
        }
        let unread = messages::mark_unread(&mut rows, st.unread_mark);
        self.window
            .set_unread_index(unread.map_or(-1, |i| i32::try_from(i).unwrap_or(-1)));
        let mut cache = self.images.borrow_mut();
        // The open channel owns every cached image it shows, even one first
        // loaded for another channel (M6 must not free it under our feet).
        let mut owners = self.owners.borrow_mut();
        for r in &mut rows {
            r.mark_loaded(&mut |k| {
                let hit = cache.contains(k);
                if hit {
                    owners.add(k, ch);
                }
                hit
            });
        }
        drop(owners);
        let last_before = st.rows.last().map(|k| k.0.clone());
        reconcile(&self.messages.borrow(), &mut st.rows, &rows, &mut |k| {
            cache.get(k).map(|px| px.image())
        });
        drop(cache);
        // A new message from whoever was typing: they are no longer typing.
        let last = rows.last().filter(|r| !r.pending);
        let is_new = last.is_some_and(|r| Some(&r.key) != last_before.as_ref());
        if is_new && st.typing_user.is_some() && last.map(|r| r.author_id) == st.typing_user {
            st.typing_user = None;
            rich::wrote(self, ch);
            self.typing_timer.borrow().stop();
            self.window.set_typing_text(SharedString::new());
        }
        st.data = rows;
        drop(st);
        if !panes::visiting(self) {
            editor::rows_changed(self);
        }
        self.refresh_has_newer();
    }

    /// Window scale factor, for decoding avatars, icons and emoji sharp.
    fn scale(&self) -> f32 {
        self.window.window().scale_factor()
    }

    /// Asks the network thread for images the tracker lets through. Never
    /// while hidden, and never using the last command slots, which belong
    /// to the user's own actions.
    fn request(&self, reqs: Vec<ImageReq>) {
        if reqs.is_empty() || !self.visible.get() {
            return;
        }
        let now = Instant::now();
        let mut st = self.state.borrow_mut();
        for req in reqs {
            self.send_image(&mut st.images, &req, now);
        }
    }

    fn send_image(&self, tracker: &mut ImageTracker, req: &ImageReq, now: Instant) {
        if !tracker.want(&req.key, now) {
            return;
        }
        self.send_wanted(tracker, req);
    }

    /// Sends a request the tracker already counted; if the queue is full,
    /// gives it back and asks again shortly.
    fn send_wanted(&self, tracker: &mut ImageTracker, req: &ImageReq) {
        if self.commands.capacity() <= IMAGE_HEADROOM
            || self.commands.try_send(req.command()).is_err()
        {
            tracker.unsent(&req.key);
            self.arm_reask(REASK_SOON);
        } else {
            self.arm_reask(IMAGE_TTL + REASK_SOON);
        }
    }

    /// Starts the reask timer unless it already runs (a refused request
    /// brings it forward).
    fn arm_reask(&self, delay: Duration) {
        if self.reask_timer.running() && delay > REASK_SOON {
            return;
        }
        let generation = self.generation;
        self.reask_timer
            .start(TimerMode::SingleShot, delay, move || {
                if let Some(c) = current().filter(|c| c.generation == generation) {
                    c.reask();
                }
            });
    }

    /// Requests again what is on screen and still missing: expired requests
    /// count as failed (one retry), refused ones were given back.
    fn reask(&self) {
        if !self.visible.get() {
            return;
        }
        self.reask_rows();
        self.refresh_servers();
        self.refresh_channels();
        social::refresh_images(self);
        let pending = self.state.borrow().images.in_flight(Instant::now());
        if pending && !self.reask_timer.running() {
            self.arm_reask(IMAGE_TTL + REASK_SOON);
        }
    }

    /// Asks again for what is missing in the rows on screen.
    fn reask_rows(&self) {
        let ask = || {
            let ids: Vec<String> = self.state.borrow().shown.iter().cloned().collect();
            self.request_rows(&ids);
        };
        ask();
        panes::in_idle(self, ask);
    }

    /// Rows that came on screen since the last call.
    fn rows_shown(&self) {
        let ids = std::mem::take(&mut *self.shown_queue.borrow_mut());
        let (aside, ids): (Vec<String>, Vec<String>) = ids
            .into_iter()
            .partition(|id| panes::idle_index(self, id).is_some());
        if !aside.is_empty() {
            panes::in_idle(self, || {
                let rows = self.state.borrow();
                let mine: Vec<_> = aside
                    .iter()
                    .filter(|id| row_index(&rows.data, id).is_some())
                    .cloned()
                    .collect();
                drop(rows);
                if !mine.is_empty() {
                    self.side_shown(&mine);
                }
            });
        }
        self.side_shown(&ids);
        image_rest::arm(self);
    }

    fn side_shown(&self, ids: &[String]) {
        {
            let mut st = self.state.borrow_mut();
            for id in ids {
                st.shown.retain(|x| x != id);
                if st.shown.len() >= MAX_SHOWN {
                    st.shown.pop_front();
                }
                st.shown.push_back(id.clone());
            }
        }
        self.request_rows(ids);
        invites::rows_shown(self, ids);
    }

    /// Requests the missing images of these rows (only rows on screen get
    /// here).
    fn request_rows(&self, ids: &[String]) {
        if ids.is_empty() || !self.visible.get() {
            return;
        }
        let now = Instant::now();
        let mut st = self.state.borrow_mut();
        let st = &mut *st;
        let cache = self.images.borrow();
        let shown: Vec<&str> = ids.iter().map(String::as_str).collect();
        // The tracker already counted these: send them as they are.
        let reqs: Vec<ImageReq> = visible_requests(
            &st.data,
            &shown,
            &|k| cache.contains(k),
            &mut st.images,
            now,
        )
        .into_iter()
        .cloned()
        .collect();
        drop(cache);
        for req in reqs {
            self.send_wanted(&mut st.images, &req);
        }
    }

    fn image_arrived(&self, key: ImageKey, pixels: crate::bridge::Pixels) {
        // The enlarged picture never enters the cache.
        if let ImageKey::Full(..) = key {
            messages::lightbox_arrived(self, &key, pixels);
            return;
        }
        {
            let mut st = self.state.borrow_mut();
            if !self.visible.get() {
                // Freed with the window; asked again when it shows.
                st.images.dropped(&key);
                return;
            }
            st.images.loaded(&key);
        }
        if let ImageKey::Clip(hash) = key {
            card::clip_arrived(self, hash);
            return;
        }
        let flag = match key {
            ImageKey::GuildIcon(..) => DIRTY_SERVERS,
            ImageKey::ListAvatar(..)
            | ImageKey::VoiceAvatar(..)
            | ImageKey::Banner(..)
            | ImageKey::Activity(..) => DIRTY_CHANNELS,
            _ => DIRTY_MESSAGES,
        };
        for ch in panes::channels(self).into_iter().flatten() {
            self.owners.borrow_mut().add(&key, ch);
        }
        privacy_ui::remember_avatar(&key, &pixels);
        photo_color::remember(&key, &pixels);
        if !self.images.borrow_mut().insert(key, pixels) {
            return;
        }
        image_rest::arm(self);
        self.dirty.set(self.dirty.get() | flag);
    }

    /// Redraws once what the images of a batch changed.
    fn flush_images(&self) {
        let dirty = self.dirty.replace(0);
        if dirty & DIRTY_SERVERS != 0 {
            self.refresh_servers();
        }
        if dirty & DIRTY_CHANNELS != 0 {
            self.refresh_channels();
            self.refresh_ring_window();
            profile::refresh_images(self);
            guild_settings::refresh_images(self);
            members::refresh_images(self);
            call_view::refresh_images(self);
            social::refresh_images(self);
        }
        if dirty & DIRTY_MESSAGES != 0 {
            self.refresh_messages();
            self.refresh_pick_images();
            selector::refresh_images(self);
            soundboard::refresh_images(self);
        }
        if dirty & (DIRTY_CHANNELS | DIRTY_MESSAGES) != 0 {
            self.refresh_people_images();
            privacy_ui::dm_warning(self);
        }
        if dirty & DIRTY_REASK != 0 {
            self.reask_rows();
            // Icons and DM avatars are asked again by their lists.
            self.refresh_servers();
            self.refresh_channels();
            social::refresh_images(self);
        }
    }

    /// M6: frees the images of channels whose messages left the Store.
    fn release_emptied(&self) {
        let open = panes::channels(self);
        let freed = {
            let s = lock(&self.store);
            let cache = self.images.borrow();
            let mut owners = self.owners.borrow_mut();
            owners.prune(&|k| cache.contains(k));
            owners.release(&|ch| !open.contains(&Some(ch)) && s.messages(ch).is_empty())
        };
        let mut cache = self.images.borrow_mut();
        for key in &freed {
            cache.remove(key);
        }
    }

    /// Calls the open conversation («Llamar»), already confirmed.
    fn start_call(&self) {
        let open = self.state.borrow().open;
        let Some(ch) = open else {
            return;
        };
        let joined = self.panel.borrow().channel == Some(ch);
        if !joined && !self.join_voice(ch) {
            return;
        }
        // Rings now in an open call, else on `VoiceConnected`.
        let ring = self.panel.borrow_mut().ring(ch);
        if let Some(cmd) = ring {
            self.command(cmd);
        }
    }

    /// A click on an attachment or an embed: only http(s) links that one
    /// of the rows on screen carries, in the system browser.
    fn open_url(&self, url: &str) {
        if threads::own_link(self, url) || extras::own_link(self, url) || !web_url_ok(url) {
            return;
        }
        let label = {
            let st = self.state.borrow();
            let mut rows = st.data.iter().filter(|r| r.links().any(|l| l == url));
            let Some(first) = rows.next() else {
                return;
            };
            // The click does not say which row: any misleading label counts.
            let labels = std::iter::once(first).chain(rows);
            labels
                .filter_map(|r| r.link_label(url))
                .collect::<Vec<_>>()
                .join(" ")
        };
        privacy_ui::open_link(self, url, &label);
    }

    /// The editor's channel must be the open one: a draft never goes to
    /// another conversation.
    fn draft_target(&self, draft_channel: &str) -> Option<u64> {
        let open = self.state.borrow().open?;
        if draft_channel != open.to_string() {
            self.show_error(t!(OTHER_DRAFT));
            return None;
        }
        Some(open)
    }

    /// `true` when the message was queued (the editor may be cleared).
    fn send(&self, text: &str, reply: &str, draft_channel: &str) -> bool {
        let Some(ch) = self.draft_target(draft_channel) else {
            return false;
        };
        if let Some(locked) = composer_lock(&lock(&self.store), ch) {
            self.show_error(&format!("{locked}."));
            return false;
        }
        let transformed = {
            let s = lock(&self.store);
            crate::plugins::before_send(text, &s, ch, now_ms())
        };
        let transformed = match transformed {
            Ok(value) => value,
            Err(msg) => {
                self.show_error(msg);
                return false;
            }
        };
        let text = transformed.as_deref().unwrap_or(text);
        let (_, command) = dl_core::rest::split_silent(text);
        match dl_core::rest::poll_command(command) {
            Err(_) => {
                self.show_error(t!("Usa /encuesta Pregunta | Opción 1 | Opción 2. Admite de 2 a 10 opciones de hasta 55 caracteres y una pregunta de hasta 300."));
                return false;
            }
            Ok(Some(_)) if !self.attach.borrow().files.is_empty() => {
                self.show_error(t!("Envía los archivos por separado de la encuesta."));
                return false;
            }
            _ => {}
        }
        if !self.attach.borrow().files.is_empty() {
            return self.send_files(ch, text, reply);
        }
        // `@Ana` → `<@1>` for what was picked from the suggestions.
        let content = self.state.borrow().mentions.expand(text);
        if let Err(e) = check_message(&content) {
            self.show_error(e);
            return false;
        }
        if is_pending_id(reply) {
            self.show_error(t!(NOT_SENT_YET));
            return false;
        }
        let reply_to = reply.parse().ok();
        let seq = {
            let mut st = self.state.borrow_mut();
            st.next_seq += 1;
            st.next_seq
        };
        let cmd = UiCommand::Send {
            channel: ch,
            content: content.clone(),
            reply_to,
            seq,
        };
        if !self.command(cmd) {
            return false;
        }
        self.window
            .global::<crate::Replies>()
            .set_outgoing_id(slint::format!("p{seq}"));
        self.state.borrow_mut().pending.push(Pending {
            seq,
            channel: ch,
            content,
            reply_to,
            sent_ms: now_ms(),
            at: Instant::now(),
            message: None,
            failed: false,
            awaiting: true,
        });
        self.refresh_messages();
        self.arm_pending_sweep();
        true
    }

    /// Sends the chosen files with `text` (may be empty). The chips leave
    /// the composer for a status line, so texts can be sent meanwhile.
    fn send_files(&self, ch: u64, text: &str, reply: &str) -> bool {
        if !self.attach.borrow().files.iter().all(file_preview::valid) {
            self.show_error(t!("Escribe un nombre de archivo válido sin rutas."));
            return false;
        }
        if let Err(e) = files_send_check(text, reply) {
            self.show_error(e);
            return false;
        }
        let seq = {
            let mut st = self.state.borrow_mut();
            st.next_seq += 1;
            st.next_seq
        };
        let mut files = self.attach.borrow().files.clone();
        for f in &mut files {
            f.thumb = None;
        }
        let big = self.window.global::<BigFiles>();
        if !big.get_photo_ok() && crate::guard::strip_photos() && crate::exif::any_dirty(&files) {
            big.set_photo_offer(true);
            return false;
        }
        let outside = big.get_accepted();
        big.set_accepted(false);
        if let Err(e) = self.attach.borrow_mut().start(seq, ch, text) {
            self.show_error(e);
            return false;
        }
        let cmd = UiCommand::SendFiles {
            channel: ch,
            content: text.to_owned(),
            files,
            outside,
            reply_to: reply.parse().ok(),
            seq,
        };
        if !self.command(cmd) {
            self.attach.borrow_mut().unstart();
            self.refresh_files();
            return false;
        }
        self.refresh_files();
        true
    }

    /// The upload `seq` ended. On failure (the notice came as an `Error`)
    /// its files and text go back to their conversation, now or when it
    /// opens again.
    fn upload_done(&self, seq: u64, ok: bool) -> bool {
        let open = self.state.borrow().open;
        let Some(done) = self.attach.borrow_mut().finish(seq, ok, open) else {
            return false;
        };
        if let Finished::Failed {
            channel,
            text,
            notice,
        } = done
        {
            if !text.is_empty() {
                let back = || self.set_draft(join_draft(&self.draft(), &text));
                if !panes::on_channel(self, channel, back) {
                    let mut drafts = self.drafts.borrow_mut();
                    if let Some(d) = drafts.iter_mut().find(|d| d.0 == channel) {
                        d.1 = join_draft(&d.1, &text);
                    } else {
                        if drafts.len() == MAX_DRAFTS {
                            drafts.remove(0);
                        }
                        drafts.push((channel, text));
                    }
                }
            }
            if let Some(n) = notice {
                self.show_error(n);
            }
        }
        self.refresh_files();
        true
    }

    /// Opens the system picker on its own thread; the result comes back
    /// through the event loop. Sizes are read there too, never here.
    fn pick_files(&self) {
        {
            let mut a = self.attach.borrow_mut();
            if a.picking {
                return;
            }
            a.picking = true;
        }
        let generation = self.generation;
        // I15: the files belong to the conversation the picker opened from.
        let origin = self.state.borrow().open;
        let owner = crate::system::native_hwnd(self.window.window());
        let opened = files::pick(owner, move |paths| {
            let described = if paths.is_empty() {
                Ok(Vec::new())
            } else {
                let d = files::describe(paths).map(files::with_thumbs);
                // The pictures decoded for the previews are gone: give the
                // heap back to Windows.
                crate::system::trim_working_set();
                d
            };
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(c) = current().filter(|c| c.generation == generation) {
                    c.attach.borrow_mut().picking = false;
                    c.files_chosen_for(origin, described);
                }
            });
        });
        if !opened {
            self.attach.borrow_mut().picking = false;
            self.show_error(t!("No se pudo abrir el selector de archivos."));
        }
    }

    /// Files chosen in the picker (or by the mock) for the conversation
    /// `origin`: shown as chips unless a limit is broken, then a notice
    /// and nothing is added.
    fn files_chosen_for(&self, origin: Option<u64>, chosen: Result<Vec<Picked>, &'static str>) {
        let open = self.state.borrow().open;
        let added = chosen.and_then(|new| self.attach.borrow_mut().add_for(origin, open, new));
        match added {
            Err(notice) => self.show_error(notice),
            Ok(true) => self.show_error(t!(FILES_KEPT)),
            Ok(false) => {}
        }
        self.refresh_files();
    }

    fn refresh_files(&self) {
        let open = self.state.borrow().open;
        // The other side's files wait with its conversation.
        panes::in_idle(self, || {
            let open = self.state.borrow().open;
            let a = self.attach.borrow();
            sync_model(&self.file_chips.borrow(), a.parked_chips(open));
            self.window.set_upload_status(a.status(open).into());
        });
        let (chips, status) = {
            let a = self.attach.borrow();
            (a.chips(), a.status(open))
        };
        let big = self.window.global::<BigFiles>();
        if chips.is_empty() {
            big.set_offer(false);
            big.set_photo_offer(false);
        }
        big.set_cancellable(self.attach.borrow().percent.is_some());
        sync_model(&self.file_chips.borrow(), chips);
        self.window.set_upload_status(status.into());
    }

    /// Drops pending rows older than the TTL even if no message arrives.
    fn sweep_pending(&self) {
        let (expired, idle) = {
            let mut st = self.state.borrow_mut();
            let expired = expire_pending(&mut st.pending, Instant::now());
            // Failed rows wait for the user: no need to keep sweeping.
            (expired, st.pending.iter().all(|p| p.failed))
        };
        if expired {
            self.refresh_messages();
        }
        if idle {
            self.pending_timer.stop();
        }
    }

    fn arm_pending_sweep(&self) {
        if !self.pending_timer.running() {
            let generation = self.generation;
            self.pending_timer
                .start(TimerMode::Repeated, PENDING_SWEEP, move || {
                    if let Some(c) = current().filter(|c| c.generation == generation) {
                        c.sweep_pending();
                    }
                });
        }
    }

    /// The failed row `id` («p<seq>»), if it is in the open channel.
    fn failed_row(&self, id: &str) -> Option<(u64, u64)> {
        let seq: u64 = id.strip_prefix('p')?.parse().ok()?;
        let st = self.state.borrow();
        let open = st.open?;
        st.pending
            .iter()
            .find(|p| p.seq == seq && p.failed && p.channel == open)
            .map(|p| (seq, p.channel))
    }

    /// «Reintentar»: sends the failed row again under the same row.
    fn retry(&self, id: &str) {
        let Some((seq, channel)) = self.failed_row(id) else {
            return;
        };
        if let Some(locked) = composer_lock(&lock(&self.store), channel) {
            self.show_error(&format!("{locked}."));
            return;
        }
        let (content, reply_to) = {
            let st = self.state.borrow();
            let Some(p) = st.pending.iter().find(|p| p.seq == seq) else {
                return;
            };
            // The first try may still arrive: never send it twice.
            if !can_retry(p) {
                drop(st);
                self.show_error(t!(RETRY_WAIT));
                return;
            }
            (p.content.clone(), p.reply_to)
        };
        let cmd = UiCommand::Send {
            channel,
            content,
            reply_to,
            seq,
        };
        if !self.command(cmd) {
            return;
        }
        if let Some(p) = self
            .state
            .borrow_mut()
            .pending
            .iter_mut()
            .find(|p| p.seq == seq)
        {
            p.failed = false;
            p.awaiting = true;
            p.at = Instant::now();
            p.sent_ms = now_ms();
        }
        self.refresh_messages();
        self.arm_pending_sweep();
    }

    /// «Editar»: the failed text goes back to the editor (kept after what
    /// is there) and the row goes.
    fn recover(&self, id: &str) {
        let Some((seq, _)) = self.failed_row(id) else {
            return;
        };
        let content = {
            let mut st = self.state.borrow_mut();
            let Some(i) = st.pending.iter().position(|p| p.seq == seq) else {
                return;
            };
            st.pending.remove(i).content
        };
        let text = self.editor_form(&content);
        self.set_draft(join_draft(&self.draft(), &text));
        self.window.invoke_focus_composer();
        self.refresh_messages();
    }

    /// «Descartar»: the failed row goes.
    fn discard(&self, id: &str) {
        let Some((seq, _)) = self.failed_row(id) else {
            return;
        };
        self.state.borrow_mut().pending.retain(|p| p.seq != seq);
        self.refresh_messages();
    }

    fn edit(&self, id: &str, text: &str, draft_channel: &str) -> bool {
        if is_pending_id(id) {
            self.show_error(t!(NOT_SENT_YET));
            return false;
        }
        let Some(ch) = self.draft_target(draft_channel) else {
            return false;
        };
        let Ok(message) = id.parse() else {
            return false;
        };
        let content = self.state.borrow().mentions.expand(text);
        if let Err(e) = check_message(&content) {
            self.show_error(e);
            return false;
        }
        self.command(UiCommand::Edit {
            channel: ch,
            message,
            content,
        })
    }

    fn delete(&self, id: &str) {
        if is_pending_id(id) {
            self.show_error(t!(NOT_SENT_YET));
            return;
        }
        let (Some(ch), Ok(message)) = (self.state.borrow().open, id.parse()) else {
            return;
        };
        self.command(UiCommand::Delete {
            channel: ch,
            message,
        });
    }

    /// Toggles the reaction `key` (Discord's full key, M3) on message
    /// `id`; `only_add` (the picker) never removes one already ours.
    fn react(&self, id: &str, key: &str, only_add: bool) {
        if is_pending_id(id) {
            self.show_error(t!(NOT_SENT_YET));
            return;
        }
        let (Some(ch), Ok(message)) = (self.state.borrow().open, id.parse::<u64>()) else {
            return;
        };
        let mine = {
            let s = lock(&self.store);
            let Some(m) = s.messages(ch).iter().find(|m| m.id == message) else {
                return;
            };
            match m.reactions.iter().find(|r| r.emoji == key) {
                Some(r) => r.me,
                None if only_add => false,
                // A chip that is no longer there: nothing to toggle.
                None => return,
            }
        };
        if mine && only_add {
            return;
        }
        self.command(UiCommand::React {
            channel: ch,
            message,
            emoji: key.to_owned(),
            add: !mine,
        });
    }

    fn typing(&self) {
        let mut st = self.state.borrow_mut();
        let Some(ch) = st.open else {
            return;
        };
        if !crate::plugins::silent(ch) && st.typing.allow(ch, Instant::now()) {
            // Not worth a warning: the next keystroke after 8 s retries.
            let _ = self.commands.try_send(UiCommand::Typing(ch));
        }
    }

    fn own_content(&self, id: &str) -> SharedString {
        let (Some(ch), Ok(message)) = (self.state.borrow().open, id.parse::<u64>()) else {
            return SharedString::new();
        };
        let content = {
            let s = lock(&self.store);
            let me = s.me().id;
            s.messages(ch)
                .iter()
                .find(|m| m.id == message && m.author.id == me)
                .map(|m| m.content.to_string())
        };
        content
            .map(|c| self.editor_form(&c).into())
            .unwrap_or_default()
    }

    /// `content` as the editor shows it: known mentions as `@Nombre`,
    /// remembered so sending turns them back.
    fn editor_form(&self, content: &str) -> String {
        let s = lock(&self.store);
        let open = self.state.borrow().open;
        let guild = open.and_then(|ch| s.channel_ref(ch)).and_then(|c| c.guild);
        let name = |n: crate::compose::Named| match n {
            crate::compose::Named::User(id) => user_name(&s, guild, open, id),
            crate::compose::Named::Channel(id) => s
                .channel_visible(id)
                .then(|| s.channel_ref(id).map(|c| display_line(c.name)))
                .flatten(),
        };
        let mut st = self.state.borrow_mut();
        crate::compose::collapse(content, &name, &mut st.mentions)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use compact_str::CompactString;
    use dl_core::model::User;

    fn ch(id: u64, kind: ChannelKind, position: i32, parent: Option<u64>) -> Channel {
        Channel {
            id,
            kind,
            name: CompactString::from(format!("c{id}")),
            position,
            parent_id: parent,
            last_message_id: None,
            dm: None,
        }
    }

    fn sf(ms: u64, n: u64) -> u64 {
        ((ms - DISCORD_EPOCH_MS) << 22) | n
    }

    const T0: u64 = 1_765_000_000_000;

    #[test]
    fn group_start_rules() {
        assert!(group_start(None, 1, T0, false));
        // Same author within 7 minutes: no header.
        assert!(!group_start(Some((1, T0)), 1, T0 + 6 * 60_000, false));
        // Over 7 minutes: header.
        assert!(group_start(Some((1, T0)), 1, T0 + 8 * 60_000, false));
        // A reply always opens one.
        assert!(group_start(Some((1, T0)), 1, T0 + 1_000, true));
        // Another author opens one.
        assert!(group_start(Some((1, T0)), 2, T0 + 1_000, false));
    }

    #[test]
    fn channel_items_order_and_parent() {
        let chs = vec![
            ch(10, ChannelKind::Category, 1, None),
            ch(11, ChannelKind::Voice, 0, Some(10)),
            ch(12, ChannelKind::Text, 5, Some(10)),
            ch(13, ChannelKind::Text, 3, None),
            ch(14, ChannelKind::Category, 0, None),
            ch(15, ChannelKind::Text, 0, Some(14)),
            // Parent is not a known category: shown at the top.
            ch(16, ChannelKind::Text, 9, Some(999)),
        ];
        let items = guild_channel_items(&chs, Some(12), &|_| true, &|_| (false, 0));
        let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["13", "16", "14", "15", "10", "12", "11"]);
        let parents: Vec<&str> = items.iter().map(|i| i.parent.as_str()).collect();
        assert_eq!(parents, ["", "", "", "14", "", "10", "10"]);
        assert_eq!(items[0].kind.as_str(), "text");
        assert_eq!(items[2].kind.as_str(), "category");
        assert_eq!(items[6].kind.as_str(), "voice");
        assert!(items[5].selected);
        assert_eq!(items.iter().filter(|i| i.selected).count(), 1);
    }

    #[test]
    fn hidden_channels_and_their_empty_categories_are_left_out() {
        let chs = vec![
            ch(10, ChannelKind::Category, 0, None),
            ch(11, ChannelKind::Text, 0, Some(10)),
            ch(12, ChannelKind::Text, 1, Some(10)),
            ch(20, ChannelKind::Category, 1, None),
            ch(21, ChannelKind::Text, 0, Some(20)),
            // A category with no channels at all shows when visible.
            ch(30, ChannelKind::Category, 2, None),
            ch(40, ChannelKind::Category, 3, None),
            ch(50, ChannelKind::Text, 0, None),
            ch(51, ChannelKind::Text, 1, None),
        ];
        let hidden = [12u64, 21, 40, 51];
        let items = guild_channel_items(&chs, None, &|id| !hidden.contains(&id), &|_| (false, 0));
        let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["50", "10", "11", "30"]);
    }

    #[test]
    fn late_403_for_a_left_channel_is_ignored() {
        // Auto-opened 5, the user moved to 7: the late 403 for 5 says nothing.
        assert_eq!(denied_action(5, Some(7), None), Denied::Ignore);
        assert_eq!(denied_action(5, None, None), Denied::Ignore);
        // The automatic pick that is still open: try the next one.
        assert_eq!(denied_action(5, Some(5), Some(5)), Denied::TryNext);
        // A channel the user chose: notice.
        assert_eq!(denied_action(7, Some(7), None), Denied::Notice);
        assert_eq!(empty_text(Some(Selection::Guild(1))), NO_TEXT_CHANNELS);
    }

    #[test]
    fn close_quits_without_tray_icon() {
        assert_eq!(close_action(true), CloseAction::HideToTray);
        assert_eq!(close_action(false), CloseAction::Quit);
    }

    #[test]
    fn focus_needs_visible_and_focused_window() {
        assert_eq!(focused_channel(true, true, Some(3)), Some(3));
        assert_eq!(focused_channel(true, false, Some(3)), None);
        assert_eq!(focused_channel(false, true, Some(3)), None);
        assert_eq!(focused_channel(true, true, None), None);
    }

    #[test]
    fn dm_items_most_recent_first() {
        let mut a = ch(1, ChannelKind::Dm, 0, None);
        a.last_message_id = Some(5);
        let mut b = ch(2, ChannelKind::Dm, 0, None);
        b.last_message_id = Some(9);
        let c = ch(3, ChannelKind::GroupDm, 0, None);
        let items = dm_channel_items(&[a, b, c], None, &|c| (c.id == 2, u32::from(c.id == 2)));
        let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["2", "1", "3"]);
        assert!(items.iter().all(|i| i.kind.as_str() == "dm"));
        assert!(items[0].unread && items[0].mentions == 1);
        assert!(!items[1].unread && items[1].mentions == 0);
    }

    #[test]
    fn spans_from_markdown_mentions_resolved() {
        let user = |id: u64| (id == 7).then(|| "Ana".to_owned());
        let chan = |id: u64| (id == 8).then(|| "general".to_owned());
        let s = spans_from_markdown(
            "hola <@7> y <@9> en <#8> **ya** <:cave:123> <#5>",
            &user,
            &chan,
        );
        assert!(s.contains(&("mention", "@Ana\u{1f}7".into())));
        assert!(s.contains(&("mention", "@desconocido\u{1f}9".into())));
        assert!(s.contains(&("mention", "#general".into())));
        assert!(s.contains(&("mention", "#desconocido".into())));
        assert!(s.contains(&("bold", "ya".into())));
        assert!(s.contains(&("emoji-img", ":cave:".into())));
        assert_eq!(s[0], ("text", "hola ".into()));
    }

    #[test]
    fn empty_content_gets_placeholder() {
        let none = |_: u64| None;
        let s = spans_from_markdown("", &none, &none);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].0, "emoji");
    }

    #[test]
    fn typing_throttle_8s() {
        let mut t = TypingThrottle::default();
        let t0 = Instant::now();
        assert!(t.allow(1, t0));
        assert!(!t.allow(1, t0 + Duration::from_secs(3)));
        assert!(!t.allow(1, t0 + Duration::from_millis(7_999)));
        // Another channel has its own window.
        assert!(t.allow(2, t0 + Duration::from_secs(1)));
        assert!(t.allow(1, t0 + Duration::from_secs(8)));
        assert!(!t.allow(1, t0 + Duration::from_secs(9)));
    }

    #[test]
    fn cleaned_login_borrows_the_pasted_text() {
        let raw = "Authorization: \"abc.def\"";
        let cleaned = sanitize_token(raw).unwrap();
        assert_eq!(cleaned.as_ptr(), raw["Authorization: \"".len()..].as_ptr());
    }

    #[test]
    fn login_input_sanitized() {
        assert_eq!(sanitize_token("  abc.def  ").unwrap(), "abc.def");
        assert_eq!(sanitize_token("\"abc.def\"").unwrap(), "abc.def");
        assert_eq!(sanitize_token(" ' \"abc\" ' ").unwrap(), "abc");
        assert_eq!(sanitize_token("Authorization: abc").unwrap(), "abc");
        assert_eq!(sanitize_token("authorization:\"abc\"").unwrap(), "abc");
        assert!(sanitize_token("").is_err());
        assert!(sanitize_token("  \"\"  ").is_err());
        assert!(sanitize_token("ab\u{0}c").is_err());
        assert!(sanitize_token("ab\nc").is_err());
        assert!(sanitize_token(&"x".repeat(201)).is_err());
        assert!(sanitize_token(&"x".repeat(200)).is_ok());
        // Errors never echo the input.
        let e = sanitize_token("secret\u{1}value").unwrap_err();
        assert!(!e.contains("secret"));
    }

    #[test]
    fn message_length_rules() {
        assert!(check_message("").is_err());
        assert!(check_message("   \n").is_err());
        assert!(check_message("a").is_ok());
        assert!(check_message(&"ñ".repeat(2000)).is_ok());
        assert!(check_message(&"ñ".repeat(2001)).is_err());
    }

    #[test]
    fn time_formats() {
        // 2026-12-17 10:05 UTC.
        let ms = 1_797_501_900_000;
        assert_eq!(format_time(ms, ms, 0, false), "10:05");
        assert_eq!(format_time(ms, ms, 60, false), "11:05");
        assert_eq!(format_time(ms, ms + 86_400_000, 0, false), "ayer 10:05");
        assert_eq!(
            format_time(ms, ms + 3 * 86_400_000, 0, false),
            "17/12/2026 10:05"
        );
        assert_eq!(format_time(ms, ms + 3 * 86_400_000, 0, true), "10:05");
    }

    #[test]
    fn initials_and_reaction_labels() {
        assert_eq!(initials("Alpha Den"), "AD");
        assert_eq!(initials("  "), "?");
        assert_eq!(initials("uno dos tres cuatro"), "UDT");
        assert_eq!(reaction_label("🔥"), "🔥");
        assert_eq!(reaction_label("cave:123"), ":cave:");
    }

    fn msg(id: u64, author: u64, content: &str) -> Message {
        Message {
            id,
            channel_id: 5,
            author: User {
                id: author,
                username: CompactString::from(format!("u{author}")),
                ..Default::default()
            },
            content: content.into(),
            timestamp: CompactString::default(),
            edited: false,
            referenced_id: None,
            mentions: dl_core::model::MessageMentions::default(),
            reactions: Default::default(),
            attachments: Default::default(),
            embeds: Default::default(),
            kind: 0,
            extra: None,
        }
    }

    #[test]
    fn pending_confirmed_by_echo() {
        let now = Instant::now();
        let sent = T0;
        let mut pending = vec![
            Pending {
                seq: 1,
                channel: 5,
                content: "hola".into(),
                reply_to: None,
                sent_ms: sent,
                at: now,
                message: None,
                failed: false,
                awaiting: true,
            },
            Pending {
                seq: 2,
                channel: 5,
                content: "hola".into(),
                reply_to: None,
                sent_ms: sent,
                at: now,
                message: None,
                failed: false,
                awaiting: true,
            },
        ];
        // Same text from someone else does not count; one echo confirms one.
        let msgs = [
            msg(sf(sent + 300, 1), 2, "hola"),
            msg(sf(sent + 400, 2), 1, "hola"),
        ];
        let confirmed = confirm_pending(&mut pending, &msgs, 1, &[]);
        assert_eq!(confirmed, vec![(msgs[1].id, "p1".to_owned())]);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].seq, 2);
        // Unanswered past the TTL: the row stays, failed, with its text (I14).
        let late = now + PENDING_TTL + Duration::from_secs(1);
        assert!(expire_pending(&mut pending, late));
        assert_eq!(pending.len(), 1);
        assert!(pending[0].failed);
        assert_eq!(pending[0].content, "hola");
        // A late echo still confirms a failed row.
        let echo = msg(sf(sent + 900, 3), 1, "hola");
        let confirmed = confirm_pending(&mut pending, std::slice::from_ref(&echo), 1, &[]);
        assert_eq!(confirmed, vec![(echo.id, "p2".to_owned())]);
        assert!(pending.is_empty());
    }

    pub(super) fn row(key: &str, text: &str) -> RowData {
        RowData {
            key: key.into(),
            id: key.into(),
            author_id: 1,
            author: "a".into(),
            time: "10:00".into(),
            spans: vec![("text", text.into())],
            edited: false,
            reply_avatar: None,
            reply_to: String::new(),
            reactions: Vec::new(),
            group_start: true,
            day_label: String::new(),
            mentions_me: false,
            pending: false,
            failed: false,
            mine: false,
            initials: "A".into(),
            avatar: None,
            emojis: Vec::new(),
            attachments: Vec::new(),
            embeds: Vec::new(),
            more_embeds: 0,
            loaded: 0,
            time_full: String::new(),
            new_marker: false,
            earlier_unread: false,
            controls: Vec::new(),
            invites: Vec::new(),
            music: Vec::new(),
        }
    }

    fn no_images(_: &ImageKey) -> Option<slint::Image> {
        None
    }

    #[test]
    fn jump_targets_find_their_row() {
        let rows = [row("1", "a"), row("2", "b"), row("3", "c")];
        assert_eq!(row_index(&rows, "3"), Some(2));
        assert_eq!(row_index(&rows, "9"), None);
        assert_eq!(row_index(&rows, ""), None);
    }

    #[test]
    fn reconcile_keeps_unchanged_rows() {
        let model = VecModel::<MessageItem>::default();
        let mut keys = Vec::new();
        reconcile(
            &model,
            &mut keys,
            &[row("2", "b"), row("3", "c")],
            &mut no_images,
        );
        assert_eq!(model.row_count(), 2);
        let spans_before = model.row_data(0).unwrap().spans;
        // Older rows prepended, one edited, one deleted, one appended.
        let rows = [row("1", "a"), row("2", "b"), row("4", "d")];
        reconcile(&model, &mut keys, &rows, &mut no_images);
        let ids: Vec<String> = (0..model.row_count())
            .map(|i| model.row_data(i).unwrap().id.to_string())
            .collect();
        assert_eq!(ids, ["1", "2", "4"]);
        // Row "2" was not rebuilt.
        assert_eq!(model.row_data(1).unwrap().spans, spans_before);
        let rows = [row("1", "a"), row("2", "B"), row("4", "d")];
        reconcile(&model, &mut keys, &rows, &mut no_images);
        let text = model.row_data(1).unwrap().spans.row_data(0).unwrap().text;
        assert_eq!(text.as_str(), "B");
        assert_eq!(keys.len(), 3);
    }

    fn pending(seq: u64, content: &str, sent_ms: u64, at: Instant) -> Pending {
        Pending {
            seq,
            channel: 5,
            content: content.into(),
            reply_to: None,
            sent_ms,
            at,
            message: None,
            failed: false,
            awaiting: true,
        }
    }

    #[test]
    fn old_echo_does_not_confirm_a_resend() {
        let now = Instant::now();
        // «jaja» was sent and confirmed (alias). Sent again 3 s later: the old
        // echo must not confirm the new row.
        let old = msg(sf(T0, 1), 1, "jaja");
        let mut p = vec![pending(2, "jaja", T0 + 3_000, now)];
        let confirmed = confirm_pending(&mut p, std::slice::from_ref(&old), 1, &[old.id]);
        assert!(confirmed.is_empty());
        assert_eq!(p.len(), 1);
        // Its own echo does.
        let new = msg(sf(T0 + 3_200, 2), 1, "jaja");
        let confirmed = confirm_pending(&mut p, &[old.clone(), new.clone()], 1, &[old.id]);
        assert_eq!(confirmed, vec![(new.id, "p2".to_owned())]);
    }

    #[test]
    fn known_message_id_confirms_exactly_that_message() {
        let now = Instant::now();
        let a = msg(sf(T0 + 100, 1), 1, "hola");
        let b = msg(sf(T0 + 200, 2), 1, "hola");
        // REST said p1 is `b`; p2 is still unknown.
        let mut p = vec![pending(1, "hola", T0, now), pending(2, "hola", T0, now)];
        p[0].message = Some(b.id);
        let confirmed = confirm_pending(&mut p, &[a.clone(), b.clone()], 1, &[]);
        assert_eq!(
            confirmed,
            vec![(b.id, "p1".to_owned()), (a.id, "p2".to_owned())]
        );
        assert!(p.is_empty());
    }

    #[test]
    fn reconcile_survives_reordered_keys() {
        let model = VecModel::<MessageItem>::default();
        let mut keys = Vec::new();
        reconcile(
            &model,
            &mut keys,
            &[row("a", "a"), row("p1", "x"), row("p2", "y")],
            &mut no_images,
        );
        // p2's echo arrived (keeps key p2) before p1's: p2 now sits before p1.
        let mut echoed = row("p2", "y");
        echoed.id = "id1".into();
        let rows = [row("a", "a"), echoed, row("p1", "x")];
        reconcile(&model, &mut keys, &rows, &mut no_images);
        let ids: Vec<String> = (0..model.row_count())
            .map(|i| model.row_data(i).unwrap().id.to_string())
            .collect();
        assert_eq!(ids, ["a", "id1", "p1"]);
        let k: Vec<&str> = keys.iter().map(|k| k.0.as_str()).collect();
        assert_eq!(k, ["a", "p2", "p1"]);
        // Duplicated keys cannot leave extra rows behind.
        reconcile(
            &model,
            &mut keys,
            &[row("a", "a"), row("a", "a")],
            &mut no_images,
        );
        assert_eq!(model.row_count(), keys.len());
        assert_eq!(model.row_count(), 2);
    }

    #[test]
    fn pending_ids() {
        assert!(is_pending_id("p12"));
        assert!(!is_pending_id("p"));
        assert!(!is_pending_id("123"));
        assert!(!is_pending_id("px"));
    }

    fn store_from(ready: serde_json::Value) -> Store {
        let mut s = Store::new();
        s.apply_ready(&serde_json::value::to_raw_value(&ready).unwrap())
            .unwrap();
        s
    }

    fn base_ready() -> serde_json::Value {
        serde_json::json!({
            "user": {"id": 1, "username": "me"}, "session_id": "s",
            "resume_gateway_url": "wss://x.invalid",
            "guilds": [{"id": 9, "name": "G\u{202E}x", "channels": [
                {"id": 5, "type": 0, "name": "gen\nral", "last_message_id": "50"},
                {"id": 6, "type": 0, "name": "otro"}
            ]}],
            "read_state": [{"id": 5, "last_message_id": "40", "mention_count": 3}]
        })
    }

    fn post(s: &mut Store, id: u64, channel: u64) {
        let m = serde_json::json!({"id": id, "channel_id": channel, "guild_id": 9,
            "author": {"id": 2, "username": "ana"}, "content": "hola"});
        s.apply_dispatch(
            "MESSAGE_CREATE",
            &serde_json::value::to_raw_value(&m).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn balloon_resolves_dms_threads_and_only_accessible_conversations() {
        let mut ready = base_ready();
        ready["private_channels"] = serde_json::json!([{"id": 7, "type": 1}]);
        ready["guilds"][0]["threads"] =
            serde_json::json!([{"id": 8, "type": 11, "parent_id": 5, "name": "tema"}]);
        ready["guilds"][0]["channels"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({"id": 10, "type": 2}));
        let mut s = store_from(ready);
        assert_eq!(channel_selection(&s, 7), Some(Selection::Dms));
        assert_eq!(channel_selection(&s, 6), Some(Selection::Guild(9)));
        assert_eq!(channel_selection(&s, 8), Some(Selection::Guild(9)));
        assert_eq!(channel_selection(&s, 10), None);
        assert_eq!(channel_selection(&s, 99), None);
        s.deny(5);
        assert_eq!(channel_selection(&s, 5), None);
        assert_eq!(channel_selection(&s, 8), None);
    }

    #[test]
    fn ack_covers_only_rows_on_screen() {
        let mut s = store_from(base_ready());
        let now = Instant::now();
        let mut pending = row("p1", "enviando");
        pending.pending = true;
        assert_eq!(view_ack(&mut s, 5, &[], now), Ack::No);
        assert_eq!(view_ack(&mut s, 5, &[pending], now), Ack::No);
        // Not open (history not in the view): nothing is acknowledged (I11).
        assert_eq!(view_ack(&mut s, 5, &[row("50", "nuevo")], now), Ack::No);
        s.open_channel(5);
        s.insert_history(5, vec![msg(49, 2, "anterior"), msg(50, 2, "nuevo")]);
        // The newest row shown, never the channel's latest id.
        assert_eq!(
            view_ack(&mut s, 5, &[row("49", "anterior")], now),
            Ack::Now(49)
        );
    }

    #[test]
    fn second_ready_reopens_channel_and_new_message_shows() {
        let mut s = store_from(base_ready());
        s.open_channel(5);
        post(&mut s, 51, 5);
        // Second READY (no resume): the cache is gone.
        s.apply_ready(&serde_json::value::to_raw_value(&base_ready()).unwrap())
            .unwrap();
        let cmd = reopen_command(Some(5), |ch| s.channel_visible(ch));
        // Reopened without acknowledging: the app may be in the tray.
        assert_eq!(cmd, Some(UiCommand::OpenChannel { channel: 5 }));
        // What the network thread does with that command.
        s.open_channel(5);
        post(&mut s, 52, 5);
        let rows = build_rows(&s, 5, &[], &[], T0, 0, 1.0);
        assert_eq!(rows.last().map(|r| r.id.as_str()), Some("52"));
        // A channel that cannot be opened any more is not requested.
        assert_eq!(reopen_command(Some(5), |_| false), None);
        assert_eq!(reopen_command(None, |_| true), None);
    }

    #[test]
    fn rows_show_the_server_nick_and_avatar() {
        let mut s = store_from(base_ready());
        s.open_channel(5);
        let (guild, author) = (9, 2);
        let m = serde_json::json!({"id": 51, "channel_id": 5, "guild_id": guild,
            "author": {"id": author, "username": "ana", "avatar": "aa"}, "content": "hola",
            "member": {"nick": "Apodo de aquí", "avatar": "bb"}});
        s.apply_dispatch(
            "MESSAGE_CREATE",
            &serde_json::value::to_raw_value(&m).unwrap(),
        )
        .unwrap();
        let rows = build_rows(&s, 5, &[], &[], T0, 0, 1.0);
        assert_eq!(rows[0].author, "Apodo de aquí");
        let url = format!("{:?}", rows[0].avatar.as_ref().unwrap());
        assert!(
            url.contains(&format!("/guilds/{guild}/users/{author}/avatars/bb")),
            "{url}"
        );
    }

    #[test]
    fn lists_show_unread_and_clean_names() {
        let s = store_from(base_ready());
        let g = &s.guilds()[0];
        let items = guild_channel_items(&g.channels, None, &|_| true, &|c| read_of(&s, c));
        let five = items.iter().find(|i| i.id == "5").unwrap();
        assert!(five.unread);
        assert_eq!(five.mentions, 3);
        assert_eq!(five.name.as_str(), "gen ral");
        let servers = server_items(s.guilds(), None, &|x| server_read(&s, x));
        assert!(servers[1].unread);
        assert_eq!(servers[1].mentions, 3);
        assert_eq!(servers[1].name.as_str(), "G\u{FFFD}x");
        assert!(!servers[0].unread);
    }

    #[test]
    fn hidden_channel_mentions_are_not_named() {
        let mut s = store_from(base_ready());
        assert_eq!(channel_name(&s, 6).as_deref(), Some("otro"));
        s.deny(6);
        assert_eq!(channel_name(&s, 6).as_deref(), Some(HIDDEN_CHANNEL));
    }

    /// Final review C4 and A1 review: hiding the window always sends the
    /// stops, also for a start the UI has not seen confirmed.
    #[test]
    fn hiding_revokes_video() {
        let off = |target| UiCommand::Share {
            target,
            on: false,
            channel: None,
        };
        assert_eq!(
            hide_commands(),
            [
                off(ShareTarget::Camera),
                off(ShareTarget::Screen),
                UiCommand::FocusCamera(None),
            ]
        );
    }

    /// Final review I9: coalescing never moves a new connection before a
    /// disconnect that came between.
    #[test]
    fn inbox_keeps_connect_after_disconnect() {
        let connected = |channel| UiUpdate::VoiceConnected {
            channel,
            ping_ms: 1,
            privacy_code: None,
        };
        let mut inbox = Inbox::default();
        inbox.push(connected(1));
        inbox.push(UiUpdate::VoiceDisconnected {
            reason: "fuera".into(),
        });
        inbox.push(connected(2));
        inbox.push(connected(2));
        let order: Vec<_> = inbox
            .drain()
            .iter()
            .map(|u| match u {
                UiUpdate::VoiceConnected { channel, .. } => format!("C{channel}"),
                UiUpdate::VoiceDisconnected { .. } => "D".into(),
                _ => "?".into(),
            })
            .collect();
        assert_eq!(order, ["C1", "D", "C2"]);
    }

    /// E08: a voice server flooding acks or video notices cannot grow the
    /// UI queue: the latest connection state wins, notices are capped.
    #[test]
    fn inbox_bounds_voice_floods() {
        let mut inbox = Inbox::default();
        for ping in 0..1000 {
            inbox.push(UiUpdate::VoiceConnected {
                channel: 5,
                ping_ms: ping,
                privacy_code: None,
            });
            inbox.push(UiUpdate::VideoUnsupported {
                user: u64::from(ping),
                stream: false,
            });
        }
        let out = inbox.drain();
        let connected: Vec<_> = out
            .iter()
            .filter_map(|u| match u {
                UiUpdate::VoiceConnected { ping_ms, .. } => Some(*ping_ms),
                _ => None,
            })
            .collect();
        assert_eq!(connected, [999]);
        assert!(out.len() <= MAX_URGENT, "{}", out.len());
    }

    #[test]
    fn inbox_coalesces_and_wakes_once() {
        let mut inbox = Inbox::default();
        assert!(inbox.push(UiUpdate::Messages(5)));
        for _ in 0..1000 {
            assert!(!inbox.push(UiUpdate::Messages(5)));
            inbox.push(UiUpdate::Channels(9));
            inbox.push(UiUpdate::Guilds);
            inbox.push(UiUpdate::Typing {
                channel: 5,
                user_id: 2,
                user: "ana".into(),
            });
        }
        inbox.push(UiUpdate::Sent {
            seq: 1,
            message: None,
        });
        for i in 0..100 {
            inbox.push(UiUpdate::Notify {
                channel: i,
                guild: None,
                author: 2,
                mentions: Default::default(),
                title: String::new(),
                body: String::new(),
            });
        }
        let batch = inbox.drain();
        assert_eq!(
            batch[..4],
            [
                UiUpdate::Sent {
                    seq: 1,
                    message: None
                },
                UiUpdate::Guilds,
                UiUpdate::Channels(9),
                UiUpdate::Messages(5)
            ]
        );
        assert!(matches!(batch[4], UiUpdate::Typing { .. }));
        assert_eq!(batch.len(), 5 + MAX_NOTES);
        // Drained: the next update wakes the UI again.
        assert!(inbox.push(UiUpdate::Ready));
        assert_eq!(inbox.drain(), [UiUpdate::Ready]);
    }

    #[test]
    fn images_never_displace_errors() {
        use crate::bridge::{ImageKey, Pixels};
        let mut inbox = Inbox::default();
        let image = |id| UiUpdate::Image {
            key: ImageKey::Emoji(id, 48),
            pixels: Pixels::Rgba(slint::SharedPixelBuffer::new(1, 1)),
        };
        for id in 0..1000 {
            inbox.push(image(id));
        }
        inbox.push(UiUpdate::Error("fallo".into()));
        let batch = inbox.drain();
        let images = batch
            .iter()
            .filter(|u| matches!(u, UiUpdate::Image { .. }))
            .count();
        assert_eq!(images, MAX_IMAGES);
        assert!(batch.contains(&UiUpdate::Error("fallo".into())));
        // Errors first; the newest images are the ones kept.
        assert_eq!(batch[0], UiUpdate::Error("fallo".into()));
        assert_eq!(batch.last(), Some(&image(999)));
    }

    #[test]
    fn voice_states_replaced_when_queue_full() {
        let states = |n: u64| UiUpdate::VoiceStates {
            channel: 7,
            users: vec![(n, false, false, false)],
        };
        let mut inbox = Inbox::default();
        inbox.push(states(1));
        for seq in 0..MAX_URGENT as u64 {
            inbox.push(UiUpdate::Sent { seq, message: None });
        }
        assert!(inbox.urgent.len() > MAX_URGENT);
        inbox.push(states(2));
        let batch = inbox.drain();
        let voice: Vec<&UiUpdate> = batch
            .iter()
            .filter(|u| matches!(u, UiUpdate::VoiceStates { .. }))
            .collect();
        // The newest list, in the old one's place.
        assert_eq!(voice, [&states(2)]);
        assert_eq!(batch[0], states(2));
    }

    fn avatar_row(id: &str, user: u64) -> RowData {
        let mut r = row(id, "hola");
        r.avatar = avatar_req(user, Some("ab12"), 1.0);
        r.emojis = vec![emoji_req(900 + user, 1.0)];
        r.spans.push(("emoji-img", ":e:".into()));
        r
    }

    #[test]
    fn visible_requests_cross_decimal_and_pending_boundaries() {
        let rows = ["9", "10", "999", "p2", "p10"]
            .map(|id| avatar_row(id, id.trim_start_matches('p').parse().unwrap()));
        let calls = Cell::new(0);
        let requests = visible_requests(
            &rows,
            &["p10", "9", "p2", "p2", "99"],
            &|_| {
                calls.set(calls.get() + 1);
                false
            },
            &mut ImageTracker::default(),
            Instant::now(),
        );
        assert_eq!(calls.get(), 6);
        assert_eq!(requests.len(), 6);
    }

    #[test]
    fn visible_rows_only_request_images() {
        let rows = [avatar_row("1", 1), avatar_row("2", 2), avatar_row("3", 3)];
        let mut t = ImageTracker::default();
        let now = Instant::now();
        let got = visible_requests(&rows, &["2"], &|_| false, &mut t, now);
        let keys: Vec<&ImageKey> = got.iter().map(|r| &r.key).collect();
        assert_eq!(
            keys,
            [
                &ImageKey::Avatar(2, "ab12".into(), 40),
                &ImageKey::Emoji(902, 22)
            ]
        );
        assert_eq!(
            got[0].url,
            "https://cdn.discordapp.com/avatars/2/ab12.png?size=64"
        );
        // Asked once: on screen again, nothing new goes out.
        assert!(visible_requests(&rows, &["2"], &|_| false, &mut t, now).is_empty());
        // Cached images are never asked for.
        let cached = |k: &ImageKey| matches!(k, ImageKey::Avatar(3, ..));
        let got = visible_requests(&rows, &["3"], &cached, &mut t, now);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].key, ImageKey::Emoji(903, 22));
        // The same key in two rows is asked once.
        let twin = [avatar_row("4", 7), avatar_row("5", 7)];
        let mut t = ImageTracker::default();
        assert_eq!(
            visible_requests(&twin, &["4", "5"], &|_| false, &mut t, now).len(),
            2
        );
    }

    #[test]
    fn failed_image_not_rerequested() {
        let key = ImageKey::Attachment(1, 400, 300);
        let mut t = ImageTracker::default();
        let t0 = Instant::now();
        assert!(t.want(&key, t0));
        // In flight: not asked twice.
        assert!(!t.want(&key, t0 + Duration::from_secs(1)));
        t.failed(&key);
        // One retry...
        assert!(t.want(&key, t0 + Duration::from_secs(2)));
        t.failed(&key);
        // ...and no more in this channel opening.
        for s in 3..10 {
            assert!(!t.want(&key, t0 + Duration::from_secs(s)));
        }
        // Next opening: a single request, not two.
        t.new_channel();
        assert!(t.want(&key, t0 + Duration::from_secs(20)));
        t.failed(&key);
        assert!(!t.want(&key, t0 + Duration::from_secs(21)));
        // A request cut by the switch (no answer yet) starts afresh.
        let cut = ImageKey::Attachment(5, 400, 300);
        assert!(t.want(&cut, t0));
        t.new_channel();
        assert!(t.want(&cut, t0));
        assert!(t.in_flight(t0));
        // A request that never answers counts as failed once it expires.
        let lost = ImageKey::Attachment(2, 400, 300);
        assert!(t.want(&lost, t0));
        assert!(!t.want(&lost, t0 + IMAGE_TTL - Duration::from_secs(1)));
        assert!(t.want(&lost, t0 + IMAGE_TTL));
        assert!(!t.want(&lost, t0 + IMAGE_TTL * 3));
        // Dropped by the UI inbox (or not even queued): asked again
        // without spending a try.
        let busy = ImageKey::Emoji(3, 22);
        for _ in 0..5 {
            assert!(t.want(&busy, t0));
            t.dropped(&busy);
        }
        assert!(t.want(&busy, t0));
        t.unsent(&busy);
        assert!(t.want(&busy, t0));
        // Loaded: forgotten.
        t.loaded(&busy);
        assert!(t.want(&busy, t0));
    }

    /// M-1: a VoiceStates that repeats the last list redraws nothing; a
    /// change of rings, members or mute does.
    #[test]
    fn voice_states_redraw_only_on_change() {
        let mut sp = Speaking::default();
        let a = [(1, true, false, false), (2, false, false, false)];
        assert!(sp.set(5, &a));
        assert!(!sp.set(5, &a));
        assert!(sp.is(5, 1) && !sp.is(5, 2));
        assert!(sp.set(5, &[(1, true, true, false), (2, false, false, false)]));
        assert!(sp.set(5, &[(1, true, true, false)]));
        // Emptied: forgotten, and an empty list again changes nothing.
        assert!(sp.set(5, &[]));
        assert!(!sp.set(5, &[]));
        assert!(!sp.is(5, 1));
    }

    #[test]
    fn voice_member_name_from_guild_profile() {
        let mut s = store_from(base_ready());
        // Unknown user: no name (the row shows «Alguien»).
        assert_eq!(user_info(&s, 3, Some(9)), None);
        let state = serde_json::json!({
            "guild_id": "9", "channel_id": "6", "user_id": "3",
            "session_id": "x", "self_mute": false, "self_deaf": false,
            "mute": false, "deaf": false,
            "member": {"nick": "Bea\nB", "user": {"id": "3", "username": "bea", "avatar": "abc"}}
        });
        s.apply_dispatch(
            "VOICE_STATE_UPDATE",
            &serde_json::value::to_raw_value(&state).unwrap(),
        )
        .unwrap();
        assert_eq!(
            user_info(&s, 3, Some(9)),
            Some((display_line("Bea\nB"), Some("abc".into())))
        );
    }

    #[test]
    fn voice_name_cache_per_guild_and_refreshes() {
        let mut ready = base_ready();
        ready["guilds"].as_array_mut().unwrap().push(
            serde_json::json!({"id": 10, "name": "H", "channels": [
                {"id": 11, "type": 2, "name": "voz"}
            ]}),
        );
        let mut s = store_from(ready);
        let vsu = |s: &mut Store, guild: u64, channel: u64, nick: &str| {
            let state = serde_json::json!({
                "guild_id": guild.to_string(), "channel_id": channel.to_string(),
                "user_id": "3", "session_id": "x", "self_mute": false,
                "self_deaf": false, "mute": false, "deaf": false,
                "member": {"nick": nick, "user": {"id": "3", "username": "bea"}}
            });
            s.apply_dispatch(
                "VOICE_STATE_UPDATE",
                &serde_json::value::to_raw_value(&state).unwrap(),
            )
            .unwrap();
        };
        vsu(&mut s, 9, 6, "Bea en G");
        vsu(&mut s, 10, 11, "Bea en H");
        let mut names = VoiceNames::default();
        let name = |n: Option<UserInfo>| n.map(|(name, _)| name);
        // One user, a different name in each guild.
        assert_eq!(name(names.get(&s, 9, 3)), Some("Bea en G".into()));
        assert_eq!(name(names.get(&s, 10, 3)), Some("Bea en H".into()));
        // Same list, new nick: the entry is refreshed and the row redrawn.
        vsu(&mut s, 9, 6, "Bea nueva");
        assert!(names.refresh(&s, 9, [3].into_iter(), false));
        assert_eq!(name(names.get(&s, 9, 3)), Some("Bea nueva".into()));
        assert_eq!(name(names.get(&s, 10, 3)), Some("Bea en H".into()));
        // Nothing new: no redraw.
        assert!(!names.refresh(&s, 9, [3].into_iter(), false));
        assert!(!names.refresh(&s, 9, [3].into_iter(), true));
    }

    /// Item 2: a voice member without a profile shows as «Alguien», the
    /// Store asks for it (op 8) and the chunk's name replaces it.
    #[test]
    fn voice_name_arrives_with_members_chunk() {
        let mut s = store_from(base_ready());
        let state = serde_json::json!({
            "guild_id": "9", "channel_id": "6", "user_id": "3",
            "session_id": "x", "self_mute": false, "self_deaf": false,
            "mute": false, "deaf": false
        });
        s.apply_dispatch(
            "VOICE_STATE_UPDATE",
            &serde_json::value::to_raw_value(&state).unwrap(),
        )
        .unwrap();
        let mut names = VoiceNames::default();
        assert_eq!(names.get(&s, 9, 3), None);
        assert_eq!(s.take_member_requests(Instant::now()), vec![(9, vec![3])]);
        let chunk = serde_json::json!({
            "guild_id": "9", "chunk_index": 0, "chunk_count": 1, "not_found": [],
            "members": [{"nick": "Bea", "user": {"id": "3", "username": "bea"}}]
        });
        let change = s
            .apply_dispatch(
                "GUILD_MEMBERS_CHUNK",
                &serde_json::value::to_raw_value(&chunk).unwrap(),
            )
            .unwrap();
        assert_eq!(change, Some(dl_core::store::Change::Channels(9)));
        assert!(names.refresh_guild(&s, 9));
        assert_eq!(names.get(&s, 9, 3).map(|(n, _)| n), Some("Bea".into()));
        assert!(!names.refresh_guild(&s, 9));
    }

    #[test]
    fn dnd_silences_ring_but_still_shows_it() {
        let online = store_from(base_ready());
        assert!(!dnd(&online));
        let mut ready = base_ready();
        ready["sessions"] = serde_json::json!([{"status": "dnd"}]);
        let busy = store_from(ready);
        assert!(dnd(&busy));
        // The ring still starts (balloon and window), without sound.
        let start = Ringer::default()
            .incoming(7, Some(2), None, dnd(&busy), Instant::now())
            .unwrap();
        assert!(!start.ring.sound);
    }

    /// I-3: moved by the server from A to B, A's rings go (our session no
    /// longer reports A).
    #[test]
    fn move_clears_old_rings() {
        let (a, b) = (21, 22);
        let mut sp = Speaking::default();
        let mut panel = VoicePanel::default();
        panel.join(Some(9), a);
        sp.set(a, &[(1, true, false, false)]);
        let moved = UiUpdate::VoiceConnected {
            channel: b,
            ping_ms: 0,
            privacy_code: None,
        };
        // The same channel (a new ping) keeps them.
        let ping = UiUpdate::VoiceConnected {
            channel: a,
            ping_ms: 40,
            privacy_code: None,
        };
        voice_connected(&mut panel, &mut sp, &ping);
        assert!(sp.is(a, 1));
        voice_connected(&mut panel, &mut sp, &moved);
        assert!(!sp.is(a, 1));
        assert_eq!(panel.channel, Some(b));
    }

    /// A request whose row went off screen is never asked again: once it
    /// expires it must not keep the reask timer waking up every 31 s.
    #[test]
    fn reask_timer_idle_when_nothing_pending() {
        let mut t = ImageTracker::default();
        let t0 = Instant::now();
        assert!(!t.in_flight(t0));
        let key = ImageKey::Attachment(9, 400, 300);
        assert!(t.want(&key, t0));
        assert!(t.in_flight(t0 + IMAGE_TTL - Duration::from_secs(1)));
        assert!(!t.in_flight(t0 + IMAGE_TTL));
        assert!(!t.in_flight(t0 + IMAGE_TTL * 10));
        // A fresh one keeps it awake again.
        let other = ImageKey::Attachment(10, 400, 300);
        assert!(t.want(&other, t0 + IMAGE_TTL));
        assert!(t.in_flight(t0 + IMAGE_TTL));
    }

    #[test]
    fn embed_url_scheme_filtered() {
        for ok in [
            "https://slint.dev/",
            "http://example.org/a?b=c#d",
            "HTTPS://Example.org",
            "https://cdn.discordapp.com/attachments/1/2/a.png",
        ] {
            assert!(web_url_ok(ok), "{ok}");
        }
        for bad in [
            "file:///C:/Windows/system32/calc.exe",
            "javascript:alert(1)",
            "ms-settings:privacy",
            "mailto:a@b.c",
            "//example.org",
            "https://",
            "https:///path",
            "https://exa mple.org",
            "https://example.org/\"x\"",
            "https://example.org/\u{0}",
            "https://example.org/a\nb",
            "http:\\\\evil",
            "",
        ] {
            assert!(!web_url_ok(bad), "{bad:?}");
        }
        assert!(!web_url_ok(&format!(
            "https://a.org/{}",
            "x".repeat(MAX_URL_CHARS)
        )));
        // An embed keeps only a link that passes.
        let none = |_: u64| None;
        let embed = |url: &str| Embed {
            kind: None,
            video: None,
            title: Some("t".into()),
            description: None,
            url: Some(url.into()),
            color: Some(0xFF00_5B8C),
            thumbnail: None,
            image: None,
            provider: None,
            author: None,
            footer: None,
            fields: Default::default(),
        };
        let e = embed_data(1, 0, &embed("javascript:alert(1)"), &none, &none, 1.0);
        assert_eq!(e.url, "");
        let e = embed_data(1, 0, &embed("https://slint.dev"), &none, &none, 1.0);
        assert_eq!(e.url, "https://slint.dev");
        assert_eq!(e.color, Some(0x5B8C));
    }

    #[test]
    fn attachment_box_keeps_ratio() {
        assert_eq!(attachment_box(Some(800), Some(400), IMAGE_BOX), (400, 200));
        assert_eq!(attachment_box(Some(300), Some(900), IMAGE_BOX), (100, 300));
        // Never enlarged.
        assert_eq!(attachment_box(Some(16), Some(9), IMAGE_BOX), (16, 9));
        // Unknown size: the whole box is reserved.
        assert_eq!(attachment_box(None, Some(9), IMAGE_BOX), IMAGE_BOX);
        assert_eq!(attachment_box(Some(0), Some(0), IMAGE_BOX), IMAGE_BOX);
        assert_eq!(attachment_box(Some(5000), Some(1), THUMB_BOX), (80, 1));
        // The request asks the proxy for exactly that box.
        let a: Attachment = serde_json::from_str(
            r#"{"id": "9", "filename": "foto.PNG", "size": 2400000,
            "url": "https://cdn.discordapp.com/attachments/1/9/foto.PNG",
            "proxy_url": "https://media.discordapp.net/attachments/1/9/foto.PNG",
            "width": 1600, "height": 1200, "content_type": "image/png"}"#,
        )
        .unwrap();
        let d = attachment_data(&a);
        let img = d.image.unwrap();
        assert_eq!((img.w, img.h), (400, 300));
        assert_eq!(img.key, ImageKey::Attachment(9, 400, 300));
        assert!(img.url.ends_with("?width=400&height=300"), "{}", img.url);
        assert_eq!(d.size, "2,3 MB");
        assert_eq!(d.url, a.url.as_str());
        // Not a picture: a file card, no request.
        let f: Attachment = serde_json::from_str(
            r#"{"id": "10", "filename": "notas.txt", "size": 512,
            "url": "https://cdn.discordapp.com/attachments/1/10/notas.txt",
            "proxy_url": "https://media.discordapp.net/attachments/1/10/notas.txt"}"#,
        )
        .unwrap();
        let d = attachment_data(&f);
        assert!(d.image.is_none());
        assert_eq!(d.size, "512 B");
        assert_eq!(format_size(1536), "1,5 KB");
        assert_eq!(format_size(1_048_575), "1,0 MB");
        assert_eq!(format_size(1_048_524), "1023,9 KB");
        assert_eq!(format_size(1023), "1023 B");
    }

    #[test]
    fn global_images_survive_channel_switch() {
        let icon = ImageKey::GuildIcon(5, 48);
        let dm = ImageKey::ListAvatar(6, "ab".into(), 24);
        let att = ImageKey::Attachment(7, 400, 300);
        // The loader keeps global requests across a switch.
        let mut sched = crate::images::Scheduler::default();
        sched.open(1);
        for key in [&icon, &dm, &att] {
            assert!(sched.push(crate::images::Request {
                key: key.clone(),
                url: String::new(),
                w: 1,
                h: 1,
                channel: Some(1),
            }));
        }
        sched.open(2);
        assert_eq!(sched.queued(), 2);
        // The UI does not ask them twice after the switch either.
        let mut t = ImageTracker::default();
        let now = Instant::now();
        for key in [&icon, &dm, &att] {
            assert!(t.want(key, now));
        }
        t.new_channel();
        assert!(!t.want(&icon, now));
        assert!(!t.want(&dm, now));
        assert!(t.want(&att, now));
        // M6: emptying channel 1 frees its images, never the global ones.
        let mut owners = ImageOwners::default();
        owners.add(&icon, 1);
        owners.add(&dm, 1);
        owners.add(&att, 1);
        let shared = ImageKey::Avatar(8, "cd".into(), 40);
        owners.add(&shared, 1);
        owners.add(&shared, 2);
        let freed = owners.release(&|ch| ch == 1);
        assert_eq!(freed, std::slice::from_ref(&att));
        // Still shown in channel 2.
        assert!(owners.release(&|ch| ch == 1).is_empty());
        assert_eq!(owners.release(&|ch| ch == 2), [shared]);
    }

    #[test]
    fn row_rebuilt_when_its_image_arrives() {
        let model = VecModel::<MessageItem>::default();
        let mut keys = Vec::new();
        let mut r = avatar_row("1", 1);
        r.mark_loaded(&mut |_| false);
        reconcile(&model, &mut keys, std::slice::from_ref(&r), &mut no_images);
        assert_eq!(model.row_data(0).unwrap().avatar.size().width, 0);
        let px = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(40, 40);
        r.mark_loaded(&mut |k| matches!(k, ImageKey::Avatar(..)));
        assert_eq!(r.loaded, 1);
        reconcile(&model, &mut keys, &[r], &mut |k| {
            matches!(k, ImageKey::Avatar(..)).then(|| slint::Image::from_rgba8(px.clone()))
        });
        let item = model.row_data(0).unwrap();
        assert_eq!(item.avatar.size().width, 40);
        assert_eq!(item.spans.row_data(1).unwrap().kind.as_str(), "emoji-img");
    }

    #[test]
    fn dropped_images_are_reported() {
        let mut inbox = Inbox::default();
        let image = |id| UiUpdate::Image {
            key: ImageKey::Emoji(id, 22),
            pixels: crate::bridge::Pixels::Rgba(slint::SharedPixelBuffer::new(1, 1)),
        };
        for id in 0..(MAX_IMAGES as u64 + 3) {
            inbox.push(image(id));
        }
        let batch = inbox.drain();
        let dropped: Vec<&UiUpdate> = batch
            .iter()
            .filter(|u| matches!(u, UiUpdate::ImageDropped(_)))
            .collect();
        assert_eq!(dropped.len(), 3);
        assert_eq!(dropped[0], &UiUpdate::ImageDropped(ImageKey::Emoji(0, 22)));
    }

    /// The real `AppWindow` on Slint's headless backend with mock time,
    /// `n` one-line messages and the list stuck to the bottom.
    struct ListHarness {
        window: AppWindow,
        older: Rc<Cell<u32>>,
        shown: Rc<RefCell<Vec<String>>>,
        model: Rc<VecModel<MessageItem>>,
    }

    #[test]
    fn guild_updates_redraw_dependent_views() {
        assert_eq!(
            views_after_guilds(Some(Selection::Guild(1)), false),
            (true, false)
        );
        assert_eq!(
            views_after_guilds(Some(Selection::Dms), true),
            (false, true)
        );
        assert_eq!(views_after_guilds(None, false), (false, false));
    }

    fn message_item(i: usize) -> MessageItem {
        MessageItem {
            id: i.to_string().into(),
            author: "Ana".into(),
            time: "10:00".into(),
            group_start: true,
            spans: ModelRc::new(VecModel::from(vec![SpanItem {
                kind: "text".into(),
                text: format!("Mensaje {i}").into(),
                ..Default::default()
            }])),
            ..Default::default()
        }
    }

    fn tick(n: u32) {
        for _ in 0..n {
            i_slint_backend_testing::testing_backend::mock_elapsed_time(16);
        }
    }

    fn list_harness(n: usize) -> ListHarness {
        i_slint_backend_testing::init_no_event_loop();
        let window = AppWindow::new().unwrap();
        window
            .window()
            .set_size(slint::LogicalSize::new(1100.0, 700.0));
        let model = Rc::new(VecModel::from((0..n).map(message_item).collect::<Vec<_>>()));
        window.set_messages(ModelRc::from(Rc::clone(&model)));
        let older = Rc::new(Cell::new(0));
        let o = Rc::clone(&older);
        window.on_load_older(move || o.set(o.get() + 1));
        let shown = Rc::new(RefCell::new(Vec::new()));
        let sh = Rc::clone(&shown);
        window.on_message_shown(move |id| sh.borrow_mut().push(id.to_string()));
        window.show().unwrap();
        tick(30);
        ListHarness {
            window,
            older,
            shown,
            model,
        }
    }

    /// One wheel notch as Windows sends it (no gesture phase: `Moved`),
    /// over the middle of the list.
    fn wheel(w: &AppWindow, dy: f32) {
        wheel_at(w, 700.0, dy);
    }

    fn wheel_at(w: &AppWindow, x: f32, dy: f32) {
        use i_slint_core::input::{BackendMouseEvent, TouchPhase};
        use i_slint_core::lengths::LogicalPoint;
        use i_slint_core::platform::InternalEvent;
        w.window()
            .dispatch_event(slint::platform::WindowEvent::internal(
                InternalEvent::Mouse(BackendMouseEvent::Wheel {
                    position: LogicalPoint::new(x, 300.0),
                    delta_x: 0.0,
                    delta_y: dy,
                    phase: TouchPhase::Moved,
                }),
            ));
    }

    #[test]
    fn two_hundred_rows_do_not_mount_hidden_updates() {
        let h = list_harness(200);
        tick(40);
        h.shown.borrow_mut().clear();
        for i in 0..100 {
            let mut row = message_item(i);
            row.attachments = ModelRc::new(VecModel::from(vec![picture(120)]));
            h.model.set_row_data(i, row);
        }
        tick(40);
        assert!(
            h.shown
                .borrow()
                .iter()
                .all(|id| id.parse::<usize>().unwrap() >= 100)
        );
        h.shown.borrow_mut().clear();
        tick(60);
        assert!(h.shown.borrow().is_empty());
    }

    #[test]
    fn wheel_leaves_bottom_and_reaches_older() {
        let h = list_harness(80);
        assert!(
            h.shown.borrow().iter().any(|id| id == "79"),
            "starts at the bottom"
        );
        h.shown.borrow_mut().clear();
        for _ in 0..80 {
            wheel(&h.window, 120.0);
            tick(20);
            if h.older.get() > 0 {
                break;
            }
        }
        assert!(
            h.shown.borrow().iter().any(|id| id == "0"),
            "reached the top"
        );
        assert_eq!(h.older.get(), 1, "asked for older messages once");
        // A new message while reading history does not pull the list down.
        h.shown.borrow_mut().clear();
        h.model.push(message_item(80));
        tick(30);
        assert!(!h.shown.borrow().iter().any(|id| id == "80"));
    }

    #[test]
    fn small_wheel_steps_leave_bottom() {
        // Precision touchpad: many steps of a few pixels.
        let h = list_harness(80);
        h.shown.borrow_mut().clear();
        for _ in 0..200 {
            wheel(&h.window, 6.0);
            tick(2);
        }
        tick(30);
        h.shown.borrow_mut().clear();
        h.model.push(message_item(80));
        tick(30);
        assert!(!h.shown.borrow().iter().any(|id| id == "80"), "stayed up");
    }

    #[test]
    fn new_message_at_bottom_stays_in_view() {
        let h = list_harness(80);
        h.shown.borrow_mut().clear();
        h.model.push(message_item(80));
        tick(30);
        assert!(h.shown.borrow().iter().any(|id| id == "80"));
    }

    #[test]
    fn wheel_over_scrollbar_leaves_bottom() {
        let h = list_harness(80);
        // The list's own bar, at the window's right edge.
        for _ in 0..10 {
            wheel_at(&h.window, 1094.0, 120.0);
            tick(5);
        }
        h.shown.borrow_mut().clear();
        h.model.push(message_item(80));
        tick(30);
        assert!(!h.shown.borrow().iter().any(|id| id == "80"), "stayed up");
    }

    #[test]
    fn back_to_bottom_sticks_again() {
        let h = list_harness(80);
        for _ in 0..10 {
            wheel(&h.window, 120.0);
            tick(20);
        }
        for _ in 0..40 {
            wheel(&h.window, -120.0);
            tick(20);
        }
        h.shown.borrow_mut().clear();
        h.model.push(message_item(80));
        tick(30);
        assert!(
            h.shown.borrow().iter().any(|id| id == "80"),
            "follows new messages again"
        );
    }

    /// Rows as real channels have them: grouped follow-ups, long lines that
    /// wrap and pictures, so each row measures differently and the
    /// ListView keeps re-estimating its content height while scrolling.
    fn varied_item(i: usize) -> MessageItem {
        let words = "palabra ".repeat(12 * (i % 4));
        let mut item = message_item(i);
        item.group_start = i.is_multiple_of(3);
        item.spans = ModelRc::new(VecModel::from(vec![SpanItem {
            kind: "text".into(),
            text: format!("Mensaje {i} {words}").into(),
            ..Default::default()
        }]));
        if i.is_multiple_of(7) {
            item.attachments = ModelRc::new(VecModel::from(vec![picture(160)]));
        }
        item
    }

    fn picture(h: i32) -> AttachmentItem {
        AttachmentItem {
            name: "foto.png".into(),
            is_image: true,
            w: 300,
            h,
            ..Default::default()
        }
    }

    fn varied_harness(n: usize) -> ListHarness {
        let h = list_harness(0);
        for i in 0..n {
            h.model.push(varied_item(i));
        }
        tick(30);
        h
    }

    fn tick_ms(n: u32, ms: u64) {
        for _ in 0..n {
            i_slint_backend_testing::testing_backend::mock_elapsed_time(ms);
        }
    }

    /// Wheels up until the list asks for older messages or `tries` runs out.
    fn wheel_up_until_older(h: &ListHarness, dy: f32, frames: u32, ms: u64, tries: u32) -> bool {
        let start = h.older.get();
        for _ in 0..tries {
            wheel(&h.window, dy);
            tick_ms(frames, ms);
            if h.older.get() > start {
                return true;
            }
        }
        false
    }

    #[test]
    fn wheel_up_with_varied_rows_reaches_top() {
        let h = varied_harness(80);
        assert!(
            wheel_up_until_older(&h, 120.0, 20, 16, 200),
            "a mouse wheel reaches the top of a real-looking channel"
        );
    }

    #[test]
    fn touchpad_up_with_varied_rows_at_high_refresh() {
        // Precision touchpad (a few pixels per event) on a 144 Hz screen.
        let h = varied_harness(80);
        assert!(
            wheel_up_until_older(&h, 4.0, 1, 7, 4000),
            "small steps reach the top"
        );
    }

    fn one_notch_stays_up(h: &ListHarness, dy: f32, ms: u64) -> bool {
        wheel(&h.window, dy);
        tick_ms(60, ms);
        h.shown.borrow_mut().clear();
        h.model.push(varied_item(80));
        tick(30);
        !h.shown.borrow().iter().any(|id| id == "80")
    }

    #[test]
    fn first_wheel_notch_leaves_bottom_with_varied_rows() {
        assert!(one_notch_stays_up(&varied_harness(80), 120.0, 7));
    }

    /// Windows with "Animation effects" off (the owner's PC): Slint moves
    /// the list at once, with no wheel animation.
    fn reduced_motion(h: ListHarness) -> ListHarness {
        i_slint_backend_testing::set_motion_preference(
            i_slint_backend_testing::MotionPreference::Reduced,
        );
        h.window.set_reduce_motion(true);
        tick(5);
        h
    }

    #[test]
    fn reduced_motion_wheel_notch_leaves_bottom() {
        let h = reduced_motion(varied_harness(80));
        assert!(one_notch_stays_up(&h, 120.0, 16));
    }

    #[test]
    fn reduced_motion_small_step_leaves_bottom() {
        // Past the 8 px that still count as "at the bottom".
        let h = reduced_motion(varied_harness(80));
        assert!(one_notch_stays_up(&h, 12.0, 16));
    }

    #[test]
    fn nudge_within_bottom_zone_sticks_again() {
        // A few pixels up and left alone: it follows new messages again.
        let h = reduced_motion(varied_harness(80));
        assert!(!one_notch_stays_up(&h, 4.0, 16));
    }

    #[test]
    fn reduced_motion_wheel_reaches_top() {
        let h = reduced_motion(varied_harness(80));
        assert!(wheel_up_until_older(&h, 120.0, 3, 16, 200));
    }

    #[test]
    fn reduced_motion_touchpad_reaches_top() {
        let h = reduced_motion(varied_harness(80));
        assert!(wheel_up_until_older(&h, 4.0, 1, 7, 4000));
    }

    #[test]
    fn reduced_motion_plain_rows_reach_top() {
        let h = reduced_motion(list_harness(80));
        assert!(wheel_up_until_older(&h, 120.0, 3, 16, 200));
    }

    #[test]
    fn rows_growing_while_scrolling_up_do_not_pull_down() {
        // Pictures arrive for the rows that come into view (like the real
        // app: `shown` → download → the row is rebuilt taller).
        let h = varied_harness(80);
        let mut grown = std::collections::HashSet::new();
        let start = h.older.get();
        for _ in 0..300 {
            wheel(&h.window, 120.0);
            for _ in 0..20 {
                tick(1);
                let ids: Vec<String> = h.shown.borrow_mut().drain(..).collect();
                for id in ids {
                    let Ok(i) = id.parse::<usize>() else { continue };
                    if i < h.model.row_count() && grown.insert(i) {
                        let mut item = h.model.row_data(i).unwrap();
                        item.attachments = ModelRc::new(VecModel::from(vec![picture(220)]));
                        h.model.set_row_data(i, item);
                    }
                }
            }
            if h.older.get() > start {
                break;
            }
        }
        assert!(h.older.get() > start, "reached the top while rows grew");
    }

    #[test]
    fn keeps_scrolling_up_after_older_page() {
        let h = varied_harness(60);
        assert!(wheel_up_until_older(&h, 120.0, 20, 16, 200));
        // The older page arrives on top, then the list may ask again.
        for i in 0..50 {
            let mut item = varied_item(i + 3);
            item.id = format!("old{i}").into();
            h.model.insert(i, item);
        }
        h.window.set_older_epoch(h.window.get_older_epoch() + 1);
        tick(30);
        assert!(
            wheel_up_until_older(&h, 120.0, 20, 16, 300),
            "the next page is reachable too"
        );
    }

    #[test]
    fn bubbles_keep_the_list_at_the_bottom() {
        let h = varied_harness(80);
        h.window.global::<crate::AppPrefs>().set_bubbles(true);
        tick(30);
        h.shown.borrow_mut().clear();
        h.model.push(varied_item(80));
        tick(30);
        assert!(h.shown.borrow().iter().any(|id| id == "80"));
        assert!(wheel_up_until_older(&h, 120.0, 20, 16, 200));
    }

    /// Neither a visible GIF nor the other 199 rows wake up without hover.
    #[test]
    fn gifs_are_idle_without_hover() {
        let h = list_harness(0);
        let g = h.window.global::<crate::ChatGif>();
        let seen = Rc::new(Cell::new(0));
        let s = Rc::clone(&seen);
        g.on_here(move |key, _| {
            assert_eq!(key, "0/0");
            s.set(s.get() + 1);
        });
        let mut item = message_item(0);
        let gif = AttachmentItem {
            gif: "0/0".into(),
            ..picture(200)
        };
        item.attachments = ModelRc::new(VecModel::from(vec![gif]));
        h.model.push(item);
        let reports = |n: u32| {
            seen.set(0);
            tick(n);
            seen.get()
        };
        assert_eq!(reports(60), 0);
        g.set_active(false);
        tick(20);
        assert_eq!(reports(60), 0);
        g.set_active(true);
        h.window.set_reduce_motion(true);
        tick(20);
        assert_eq!(reports(60), 0, "still until the pointer is over it");
        h.window.set_reduce_motion(false);
        assert_eq!(reports(60), 0);
        for i in 1..200 {
            h.model.push(message_item(i));
        }
        tick(60);
        assert_eq!(reports(60), 0, "scrolled away");
    }

    /// Draws the real window in memory (no system window), with its own clock:
    /// the testing backend has no pixels without extra features.
    struct Drawn {
        surface: Rc<slint::platform::software_renderer::MinimalSoftwareWindow>,
        now: Rc<Cell<u64>>,
    }

    impl slint::platform::Platform for Drawn {
        fn create_window_adapter(
            &self,
        ) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
            Ok(Rc::clone(&self.surface) as _)
        }

        fn duration_since_start(&self) -> std::time::Duration {
            std::time::Duration::from_millis(self.now.get())
        }
    }

    #[test]
    fn skeleton_until_the_messages_arrive() {
        use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
        const W: usize = 1100;
        const H: usize = 700;
        let surface = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let now = Rc::new(Cell::new(0));
        slint::platform::set_platform(Box::new(Drawn {
            surface: Rc::clone(&surface),
            now: Rc::clone(&now),
        }))
        .unwrap();
        let window = AppWindow::new().unwrap();
        // The startup logo covers the window for a moment.
        window.global::<crate::Theme>().set_logo_intro(false);
        surface.set_size(slint::PhysicalSize::new(W as u32, H as u32));
        // The silhouettes are the only thing painted with this colour in the
        // lower half of the list, so any trace of it there is the skeleton.
        window
            .global::<crate::Theme>()
            .set_surface_3(slint::Color::from_rgb_u8(255, 0, 255));
        let model = Rc::new(VecModel::<crate::MessageItem>::default());
        window.set_messages(ModelRc::from(Rc::clone(&model)));
        window.show().unwrap();
        let silhouettes = || {
            for _ in 0..40 {
                now.set(now.get() + 16);
                slint::platform::update_timers_and_animations();
            }
            let mut frame = vec![slint::Rgb8Pixel::default(); W * H];
            surface.request_redraw();
            assert!(surface.draw_if_needed(|r| {
                r.render(&mut frame, W);
            }));
            (300..520)
                .flat_map(|y| &frame[y * W + 450..y * W + 1000])
                .filter(|p| p.r > p.g.saturating_add(24) && p.b > p.g.saturating_add(24))
                .count()
        };
        assert!(silhouettes() > 2000, "visible while the channel loads");
        model.push(message_item(0));
        assert_eq!(silhouettes(), 0, "gone once the messages are in");
        model.remove(0);
        assert!(silhouettes() > 2000, "back while the next channel loads");
        window.set_history_start(true);
        assert_eq!(silhouettes(), 0, "an empty channel is not loading");
    }

    #[test]
    fn hover_bar_reacts_and_opens_the_menu() {
        use slint::platform::{PointerEventButton, WindowEvent as Event};
        let h = list_harness(80);
        let g = h.window.global::<crate::QuickReact>();
        g.set_emojis(ModelRc::new(VecModel::from(vec![crate::QuickEmoji {
            key: "👍".into(),
            label: "👍".into(),
            ..Default::default()
        }])));
        let picked = Rc::new(RefCell::new(None));
        let p = Rc::clone(&picked);
        g.on_pick(move |id, key| {
            assert_eq!(key, "👍");
            *p.borrow_mut() = Some(id);
        });
        let menu = Rc::new(RefCell::new(None));
        let m = Rc::clone(&menu);
        h.window
            .global::<crate::ThreadOps>()
            .on_load_message(move |id| *m.borrow_mut() = Some(id));
        let click = |x: f32, y: f32| {
            let position = slint::LogicalPosition::new(x, y);
            let button = PointerEventButton::Left;
            let w = h.window.window();
            // The bar only exists once the pointer is over the row.
            w.dispatch_event(Event::PointerMoved { position });
            tick(2);
            w.dispatch_event(Event::PointerMoved { position });
            w.dispatch_event(Event::PointerPressed { position, button });
            w.dispatch_event(Event::PointerReleased { position, button });
            tick(2);
        };
        // The row under the pointer is whichever is there: look for its bar.
        let spot = (380..450)
            .step_by(8)
            .flat_map(|y| (700..1100).step_by(10).map(move |x| (x as f32, y as f32)))
            .find(|&(x, y)| {
                click(x, y);
                picked.borrow().is_some()
            });
        let (x, y) = spot.expect("a reaction button over the hovered row");
        // Two buttons further: the right-click menu of the same message.
        *menu.borrow_mut() = None;
        click(x + 64.0, y);
        assert_eq!(*menu.borrow(), *picked.borrow());
    }

    #[test]
    fn edited_embed_picture_gets_a_new_key() {
        let none = |_: u64| None;
        let thumb = |url: &str| {
            let json = format!(
                r#"{{"thumbnail": {{"proxy_url": "{url}", "width": 256, "height": 128}}}}"#
            );
            let embed: Embed = serde_json::from_str(&json).unwrap();
            embed_data(4, 1, &embed, &none, &none, 1.0)
                .thumb
                .unwrap()
                .key
        };
        let a = thumb("https://images-ext-1.discordapp.net/external/a/https/x.org/a.png");
        let b = thumb("https://images-ext-1.discordapp.net/external/b/https/x.org/b.png");
        assert_ne!(a, b, "same message, index and size, new picture");
        assert_eq!(
            a,
            thumb("https://images-ext-1.discordapp.net/external/a/https/x.org/a.png")
        );
    }

    #[test]
    fn wide_link_pictures_go_big_under_the_text() {
        let none = |_: u64| None;
        let shown = |kind: &str, w: u32, h: u32| {
            let json = format!(
                r#"{{"type": "{kind}", "title": "t", "thumbnail": {{"proxy_url":
                "https://images-ext-1.discordapp.net/external/a/https/x.org/a.png",
                "width": {w}, "height": {h}}}}}"#
            );
            let e: Embed = serde_json::from_str(&json).unwrap();
            let d = embed_data(4, 0, &e, &none, &none, 1.0);
            (d.big.map(|r| (r.w, r.h)), d.thumb.map(|r| (r.w, r.h)))
        };
        assert_eq!(shown("article", 1200, 600), (Some((400, 200)), None));
        assert_eq!(shown("link", 1200, 630), (Some((400, 210)), None));
        // Pequeña o cuadrada: a la derecha. La de un bot, siempre.
        assert_eq!(shown("article", 512, 512), (None, Some((80, 80))));
        assert_eq!(shown("article", 200, 100), (None, Some((80, 40))));
        assert_eq!(shown("link", 400, 300), (None, Some((80, 60))));
        assert_eq!(shown("rich", 1200, 600), (None, Some((80, 40))));
    }

    #[test]
    fn a_dm_with_an_invisible_name_goes_by_the_username() {
        let mut s = Store::new();
        let ready = serde_json::json!({
            "user": {"id": "1", "username": "yo"}, "session_id": "s",
            "resume_gateway_url": "wss://x.invalid", "guilds": [],
            "private_channels": [{"id": "20", "type": 1, "name": "\u{3164}",
                "recipients": [{"id": "2", "username": "faro", "global_name": "\u{3164}"}]}]
        });
        let raw = serde_json::value::to_raw_value(&ready).unwrap();
        s.apply_ready(&raw).unwrap();
        assert_eq!(open_title(&s, 20), "faro");
    }

    #[test]
    fn embed_picture_from_external_proxy() {
        let none = |_: u64| None;
        let embed: Embed = serde_json::from_str(
            r#"{"title": "t", "thumbnail": {"proxy_url":
                "https://images-ext-1.discordapp.net/external/a/https/x.org/a.png",
                "width": 256, "height": 128}}"#,
        )
        .unwrap();
        let e = embed_data(4, 1, &embed, &none, &none, 1.0);
        let thumb = e.thumb.unwrap();
        assert!(matches!(thumb.key, ImageKey::EmbedThumb(4, 1, _, 80, 40)));
        assert!(
            thumb
                .url
                .starts_with("https://images-ext-1.discordapp.net/")
        );
        // Attachments never come from it.
        let a: Attachment = serde_json::from_str(
            r#"{"id": "9", "filename": "a.png", "size": 1,
            "url": "https://images-ext-1.discordapp.net/a.png",
            "proxy_url": "https://images-ext-1.discordapp.net/a.png",
            "width": 10, "height": 10}"#,
        )
        .unwrap();
        assert!(attachment_data(&a).image.is_none());
    }

    fn thread_ready() -> serde_json::Value {
        serde_json::json!({
            "user": {"id": 1, "username": "me"}, "session_id": "s",
            "resume_gateway_url": "wss://x.invalid",
            "guilds": [{"id": 9, "name": "G", "channels": [
                {"id": 10, "type": 4, "name": "charla", "position": 0},
                {"id": 11, "type": 0, "name": "general", "position": 0, "parent_id": "10"},
                {"id": 12, "type": 15, "name": "preguntas", "position": 1, "parent_id": "10"},
                {"id": 13, "type": 0, "name": "suelto", "position": 0}
            ], "threads": [
                {"id": 20, "type": 11, "parent_id": "11", "name": "dudas"},
                {"id": 21, "type": 11, "parent_id": "12", "name": "post del foro"},
                {"id": 22, "type": 11, "parent_id": "11", "name": "viejo",
                 "thread_metadata": {"archived": true}},
                {"id": 23, "type": 11, "parent_id": "11", "name": "cerrado",
                 "thread_metadata": {"locked": true}}
            ]}],
            "read_state": [{"id": 20, "last_message_id": "1", "mention_count": 2}]
        })
    }

    #[test]
    fn threads_listed_under_parent() {
        let s = store_from(thread_ready());
        let g = &s.guilds()[0];
        let items = guild_rows(&s, &g.channels, Some(20), &|c| read_of(&s, c));
        let rows: Vec<(&str, &str, i32, &str)> = items
            .iter()
            .map(|i| (i.id.as_str(), i.kind.as_str(), i.depth, i.parent.as_str()))
            .collect();
        assert_eq!(
            rows,
            [
                ("13", "text", 0, ""),
                ("10", "category", 0, ""),
                ("11", "text", 0, "10"),
                ("20", "thread", 1, "10"),
                ("23", "thread", 1, "10"),
                ("12", "forum", 0, "10"),
                ("21", "thread", 1, "10"),
            ]
        );
        let dudas = &items[3];
        assert!(dudas.selected);
        assert_eq!(dudas.name.as_str(), "dudas");
        assert_eq!(dudas.mentions, 2);
        // An archived thread shows only while it is the open one.
        let items = guild_rows(&s, &g.channels, Some(22), &|c| read_of(&s, c));
        let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["13", "10", "11", "20", "23", "22", "12", "21"]);
        assert!(items[5].selected);
    }

    #[test]
    fn archived_thread_disables_composer() {
        let s = store_from(thread_ready());
        assert_eq!(composer_lock(&s, 22), Some("Este hilo está archivado"));
        assert_eq!(composer_lock(&s, 23), Some("Este hilo está bloqueado"));
        assert_eq!(composer_lock(&s, 20), None);
        assert_eq!(composer_lock(&s, 11), None);
        assert_eq!(composer_lock(&s, 999), None);
    }

    fn picked(name: &str, size: u64) -> Picked {
        Picked {
            path: std::path::PathBuf::from(name),
            name: name.into(),
            size,
            thumb: None,
        }
    }

    /// Sending moves the chips into the upload, which shows only in its
    /// own conversation; texts stay free everywhere, a second upload waits.
    #[test]
    fn upload_leaves_composer_free_and_shows_status() {
        let mut a = Attach::default();
        a.add(vec![picked("a.png", 3 * 1024 * 1024), picked("b.txt", 10)])
            .unwrap();
        assert_eq!(a.start(1, 7, "hola"), Ok(()));
        assert!(a.chips().is_empty(), "the composer is free again");
        assert_eq!(a.status(Some(7)), "Enviando 2 archivos (3,0 MB)…");
        assert_eq!(a.status(Some(8)), "");
        a.add(vec![picked("c.png", 1)]).unwrap();
        assert_eq!(a.start(2, 7, ""), Err(UPLOAD_WAIT));
        assert_eq!(a.chips().len(), 1, "the new pick stays");
        // Another seq is not ours.
        assert_eq!(a.finish(99, true, Some(7)), None);
        assert_eq!(a.finish(1, true, Some(7)), Some(Finished::Sent));
        assert_eq!(a.status(Some(7)), "");
        assert_eq!(a.start(2, 7, ""), Ok(()));
        assert_eq!(a.status(Some(7)), "Enviando 1 archivo (1 B)…");
    }

    /// A failed upload gives its files and text back to its conversation,
    /// even after the user moved to another one.
    #[test]
    fn failed_upload_restores_files_in_its_conversation() {
        let mut a = Attach::default();
        a.add(vec![picked("a.png", 5)]).unwrap();
        a.start(1, 7, "mira").unwrap();
        // Failing while 7 is open: chips and text come back at once.
        assert_eq!(
            a.finish(1, false, Some(7)),
            Some(Finished::Failed {
                channel: 7,
                text: "mira".into(),
                notice: None
            })
        );
        assert_eq!(a.chips().len(), 1);
        a.start(2, 7, "otra").unwrap();
        // The user went to 8 and picked something there.
        a.switched(Some(8));
        a.add(vec![picked("x.png", 1)]).unwrap();
        assert_eq!(
            a.finish(2, false, Some(8)),
            Some(Finished::Failed {
                channel: 7,
                text: "otra".into(),
                notice: None
            })
        );
        assert_eq!(a.chips()[0].name.as_str(), "x.png", "8 keeps its own");
        a.switched(Some(7));
        let names: Vec<_> = a.chips().iter().map(|c| c.name.to_string()).collect();
        assert_eq!(names, ["a.png"], "7 gets its files back");
        a.switched(Some(8));
        assert!(a.chips().is_empty());
    }

    #[test]
    fn files_can_go_with_a_reply() {
        assert_eq!(files_send_check("hola", ""), Ok(()));
        assert_eq!(files_send_check("", ""), Ok(()));
        assert_eq!(files_send_check("hola", "55"), Ok(()));
        assert_eq!(files_send_check("hola", "p3"), Err(NOT_SENT_YET));
        assert_eq!(
            files_send_check(&"x".repeat(2001), ""),
            Err("El mensaje supera los 2000 caracteres.")
        );
    }

    fn fail(a: &mut Attach, seq: u64, ch: u64, files: Vec<Picked>, open: u64) -> Finished {
        a.switched(Some(ch));
        a.add(files).unwrap();
        a.start(seq, ch, "t").unwrap();
        a.switched(Some(open));
        a.finish(seq, false, Some(open)).unwrap()
    }

    fn names(a: &Attach) -> Vec<String> {
        a.chips().iter().map(|c| c.name.to_string()).collect()
    }

    /// Returned files never overwrite another conversation's, merge with
    /// what is waiting when they fit, show at once in the open one, and the
    /// newest set wins (with a notice) when both do not fit.
    #[test]
    fn failed_uploads_keep_files_per_conversation() {
        const MIB: u64 = 1024 * 1024;
        let mut a = Attach::default();
        // #7 fails while #8 is open; then #8's own upload fails in #9.
        fail(&mut a, 1, 7, vec![picked("siete.png", MIB)], 8);
        fail(&mut a, 2, 8, vec![picked("ocho.png", MIB)], 9);
        a.switched(Some(7));
        assert_eq!(names(&a), ["siete.png"], "#8 did not overwrite #7");
        a.switched(Some(8));
        assert_eq!(names(&a), ["ocho.png"]);
        // Failing in the open conversation that has new chips: merged, shown now.
        a.switched(Some(9));
        a.add(vec![picked("nuevo.png", MIB)]).unwrap();
        a.upload = Some(InFlight {
            seq: 3,
            channel: 9,
            text: String::new(),
            files: vec![picked("viejo.png", MIB)],
        });
        let done = a.finish(3, false, Some(9)).unwrap();
        assert!(matches!(done, Finished::Failed { notice: None, .. }));
        assert_eq!(names(&a), ["viejo.png", "nuevo.png"]);
        assert!(a.returned);
        // Too many together: the newest chips stay, with a notice.
        a.upload = Some(InFlight {
            seq: 4,
            channel: 9,
            text: String::new(),
            files: vec![picked("otro.mp4", MIB); files::MAX_FILES - 1],
        });
        let done = a.finish(4, false, Some(9)).unwrap();
        assert!(matches!(
            done,
            Finished::Failed {
                notice: Some(FILES_DROPPED),
                ..
            }
        ));
        assert_eq!(names(&a), ["viejo.png", "nuevo.png"]);
        assert!(!a.returned, "no offer to upload the wrong files elsewhere");
        // Waiting sets are bounded.
        for ch in 100..100 + MAX_PARKED as u64 + 1 {
            fail(&mut a, ch, ch, vec![picked("x", 1)], 9);
        }
        assert!(a.parked.len() <= MAX_PARKED);
    }

    /// I15: files chosen after switching conversation stay with the one
    /// the picker opened from.
    #[test]
    fn picked_files_follow_their_conversation() {
        let mut a = Attach::default();
        a.switched(Some(1));
        let kept = a.add_for(Some(1), Some(2), vec![picked("a.png", 10)]);
        assert_eq!(kept, Ok(true));
        assert!(names(&a).is_empty(), "nothing lands in conversation 2");
        a.switched(Some(1));
        assert_eq!(names(&a), ["a.png"]);
        // Same conversation: straight into the chips.
        assert_eq!(
            a.add_for(Some(1), Some(1), vec![picked("b.png", 10)]),
            Ok(false)
        );
        assert_eq!(names(&a), ["a.png", "b.png"]);
    }

    /// Review of final B: a refused batch for a parked conversation keeps
    /// the files already parked for it.
    #[test]
    fn refused_batch_keeps_parked_files() {
        let mut a = Attach::default();
        assert_eq!(
            a.add_for(Some(1), Some(2), vec![picked("a.png", 10)]),
            Ok(true)
        );
        let many = (0..files::MAX_FILES)
            .map(|i| picked(&format!("{i}.png"), 10))
            .collect();
        assert!(a.add_for(Some(1), Some(2), many).is_err());
        a.switched(Some(1));
        assert_eq!(names(&a), ["a.png"]);
    }

    /// Review of final B: a row the 60 s timer marked failed while its
    /// request is still out cannot be retried (no duplicate); a late
    /// success makes it sent, a real failure makes it retryable.
    #[test]
    fn retry_waits_for_the_original_request() {
        let now = Instant::now();
        let mut p = vec![pending(1, "a", T0, now), pending(2, "b", T0, now)];
        assert!(expire_pending(
            &mut p,
            now + PENDING_TTL + Duration::from_secs(1)
        ));
        assert!(p.iter().all(|x| x.failed));
        assert!(p.iter().all(|x| !can_retry(x)), "requests still out");
        assert!(settle_pending(&mut p, 1, Ok(Some(77))));
        assert!(!p[0].failed && p[0].message == Some(77));
        assert!(!can_retry(&p[0]));
        assert!(settle_pending(&mut p, 2, Err(())));
        assert!(p[1].failed && can_retry(&p[1]));
    }

    /// I14: a refused text keeps its row (failed) and its text; only the
    /// user discards it, and failed rows are bounded.
    #[test]
    fn failed_text_keeps_row_and_text() {
        let now = Instant::now();
        let mut p: Vec<Pending> = (1..=(MAX_FAILED as u64 + 3))
            .map(|i| pending(i, &format!("t{i}"), T0, now))
            .collect();
        assert!(fail_pending(&mut p, 1));
        assert!(!fail_pending(&mut p, 1), "already failed");
        assert!(p[0].failed && p[0].content == "t1");
        for i in 2..=(MAX_FAILED as u64 + 3) {
            fail_pending(&mut p, i);
        }
        assert_eq!(p.iter().filter(|x| x.failed).count(), MAX_FAILED);
        assert!(p.iter().all(|x| x.seq > 3), "oldest failed rows go first");
        // A row Discord already accepted (id known) is not turned failed.
        let mut q = vec![pending(9, "ok", T0, now)];
        q[0].message = Some(5);
        assert!(expire_pending(
            &mut q,
            now + PENDING_TTL + Duration::from_secs(1)
        ));
        assert!(q.is_empty());
    }

    /// The row of a failed text shows it as failed, not pending.
    #[test]
    fn failed_row_is_marked() {
        let s = store_from(base_ready());
        let mut p = pending(4, "hola", T0, Instant::now());
        p.failed = true;
        let rows = build_rows(&s, 5, &[p], &[], T0, 0, 1.0);
        let r = rows.last().unwrap();
        assert!(r.failed && !r.pending && r.mine);
    }

    /// I5: urgent updates stay bounded; terminal ones push out errors.
    #[test]
    fn inbox_keeps_terminal_updates_bounded() {
        let mut inbox = Inbox::default();
        for i in 0..MAX_URGENT {
            inbox.push(UiUpdate::Error(format!("e{i}")));
        }
        inbox.push(UiUpdate::SendFailed { seq: 1 });
        let out = inbox.drain();
        assert_eq!(out.len(), MAX_URGENT);
        assert!(out.contains(&UiUpdate::SendFailed { seq: 1 }));
        for i in 0..(MAX_URGENT_HARD + 50) {
            inbox.push(UiUpdate::Sent {
                seq: i as u64,
                message: None,
            });
        }
        inbox.push(UiUpdate::Ready);
        inbox.push(UiUpdate::Ready);
        assert_eq!(inbox.drain().len(), MAX_URGENT_HARD);
    }

    /// I5: failed image keys of old channels do not pile up.
    #[test]
    fn image_tracker_stays_bounded() {
        let mut t = ImageTracker::default();
        let now = Instant::now();
        for ch in 0..40u64 {
            for i in 0..50u64 {
                let k = ImageKey::Attachment(ch * 1000 + i, 10, 10);
                t.want(&k, now);
                t.failed(&k);
            }
            t.new_channel();
        }
        assert!(t.len() <= MAX_TRACKED);
    }
}
