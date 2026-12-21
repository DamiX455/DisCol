//! The real app (ui.rs + net.rs + Store) against a local fake Discord:
//! a zlib-stream gateway and a tiny HTTP server, with invented data.
//! Never touches Discord or the credential store.
//! `cargo run -p app --example app_mock --release`
//!
//! Timeline: READY at once (first channel opens, history arrives after
//! 1.5 s), «Rocky está escribiendo…» at 5 s, a new message at 7 s, then a
//! mention in #rust at 9 s and two DMs at 10 s (one balloon, then
//! «2 mensajes nuevos» two seconds later). #general, #rust and
//! #memes… have 50 messages each.
//!
//! For the RAM gate, `DL_MOCK_GUION=1` opens #rust, #memes… and #general
//! in turn (3–6 s) so all three are cached; `DL_MOCK_OCULTAR=<s>` hides
//! the window into the tray after that many seconds and
//! `DL_MOCK_MOSTRAR=<s>` shows it again. `DL_MOCK_GRANDE=15` adds 15
//! large servers to READY (thousands of channels, roles and emoji) and a
//! crowd to the histories: the volume of a real account. With it,
//! `DL_MOCK_LARGO=<s>:<n>` opens `n` channels in a row, each in another
//! server (40 people, pictures, scrolling, the member list), and ends in
//! #general: hours of use in a few seconds. `DL_MOCK_MD=<s>` opens the DM.
//! Threads: #general has two (one locked), «preguntas» (a forum) two
//! posts, and an archived thread of #general shows only while open.
//! `DL_MOCK_HILO=<s>` opens the first thread, `DL_MOCK_HILO_ARCHIVADO=<s>`
//! the archived one. Files (`--features mock`): `DL_MOCK_SELECTOR=<s>` (and
//! `DL_MOCK_SELECTOR2`) opens the real picker, `DL_MOCK_SUBIDA_LENTA=<s>`
//! answers uploads late and `DL_MOCK_TEXTO=<s>` sends a text then;
//! `DL_MOCK_ARCHIVOS=<s>`
//! attaches a 10 MiB file and a small one (written to the temp folder, as
//! if chosen in the picker) and `DL_MOCK_ENVIAR=<s>` sends them; the fake
//! API reads the whole upload and logs its size.
//! Avatars, server icons, custom emoji, attachments and embed pictures
//! come from a fake CDN on localhost (`NetConfig::cdn_base`). `DL_MOCK_INSTANCIA_UNICA=1` uses
//! the app's single-instance check.
//!
//! Voice (`--features mock`): the gateway answers op 4 with our
//! VOICE_STATE_UPDATE and a VOICE_SERVER_UPDATE, and the real voice session
//! connects to the local fake voice server (`support/voice_mock.rs`, DAVE
//! v1). «Sala común» has Ana and Rocky in it. Ana is the mock's echo: she
//! repeats our synthetic microphone (a voice-like tone, 1.6 s on, 1.2 s
//! off), so she and we «speak» in turn. `DL_MOCK_DAVE=0` uses DAVE v0, where
//! Rocky echoes too (two decoders, for the RAM gate). `DL_MOCK_LLAMADA=<s>`
//! makes Rocky call us (CALL_CREATE) after that many seconds;
//! `DL_MOCK_VOZ=<s>` joins «Sala común» by itself (also `DL_MOCK_SILENCIAR`,
//! `DL_MOCK_ENSORDECER`, `DL_MOCK_ACEPTAR`, `DL_MOCK_COLGAR` and
//! `DL_MOCK_CODIGO`, which hovers the privacy code inside our window). The speakers stay
//! silent unless `DL_MOCK_ALTAVOZ=1`.
//!
//! Video (`--features mock`): Ana has her camera on and Rocky is live
//! (Go Live). The guild mock sends Ana's camera as a recorded 720p30
//! clip; ops 18–20 get STREAM_CREATE and STREAM_SERVER_UPDATE (endpoint
//! null first) and a second fake server sends Rocky's stream. Scripted,
//! in seconds: `DL_MOCK_VER_CAMARA` (Ana's camera), `DL_MOCK_VER_DIRECTO`
//! (Rocky's Go Live), `DL_MOCK_VER_CAMARA2` (back to Ana: a stream
//! switch), `DL_MOCK_DEJAR_DE_VER`, `DL_MOCK_CAMARA` and
//! `DL_MOCK_PANTALLA` (send our camera / screen), `DL_MOCK_CALIDAD` (the
//! screen quality dialog, 2K60 picked), `DL_MOCK_COMPLETA` and
//! `DL_MOCK_SALIR_COMPLETA` (focused video at full screen). Sending uses
//! `fake_helper.exe` from `cargo build -p app --examples --features
//! mock`, which loops the same clip: never the real screen, no picker.
//!
//! Extras: `DL_MOCK_EXTRAS=streamer,monitor,game,spotify,consent,streamer-auto`
//! flips those switches at 1 s. `DL_MOCK_SECRETOS` adds messages with
//! invented private data and one in English; `DL_MOCK_TRADUCIR=<s>` presses
//! «Traducir» on the newest one and `DL_MOCK_TRADUCIR_SI=<s>` accepts the
//! notice (the translator is this local server; `DL_MOCK_TRADUCIR_FALLO`
//! answers «quota»). `DL_MOCK_JUEGO` lists this very program as a game and
//! `DL_MOCK_SIN_SPOTIFY` answers without a linked account.
//! Friends, DM groups and the inbox: `DL_MOCK_AMIGOS=<n>` (support/social.rs).
//! `DL_MOCK_MI_FICHA=<s>` opens our own card and `DL_MOCK_ESCRIBE` makes Rocky
//! type in the DM. `DL_MOCK_EMOJI_SERVIDOR` starts with a server emoji.
//! `DL_MOCK_FOCO=<s>` runs the monitor as if focused and
//! `DL_MOCK_CLIC=<s>` clicks at `DL_MOCK_CLIC_X`/`_Y` inside our window;
//! `DL_MOCK_CLICS=<s>:<x>,<y>;…` is a sequence of them.
//!
//! Columnas y dos chats: `DL_MOCK_PANELES=<s>:<acción>;…` con `lado-rust`,
//! `lado-memes`, `lado-md`, `lado-hilo` (abrir al lado), `activo=0|1`,
//! `cerrar=0|1`, `invertir`, `esconder` (barras que se esconden solas),
//! `raton=x,y`, `pulsar=x,y`, `anchos=canales,miembros`, `tam=ancho,alto` y
//! `0:recordar` (arranca con los dos chats de la última vez).

// The example compiles the app's modules directly; some items are only used
// by the real binary.
#![allow(dead_code)]
// Same subsystem as the release app: no console, `eprintln!` goes nowhere.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[macro_use]
extern crate dl_core;

#[path = "../src/activity.rs"]
mod activity;
#[path = "support/admin.rs"]
mod admin;
#[path = "../src/animated_bg.rs"]
mod animated_bg;
#[path = "../src/audio.rs"]
mod audio;
#[path = "../src/audio_prefs.rs"]
mod audio_prefs;
#[path = "../src/bridge.rs"]
mod bridge;
#[path = "../src/call.rs"]
mod call;
#[path = "../src/call_stats.rs"]
mod call_stats;
#[path = "../src/call_text.rs"]
mod call_text;
#[path = "../src/cameras.rs"]
mod cameras;
#[path = "../src/clipboard.rs"]
mod clipboard;
#[path = "../src/compose.rs"]
mod compose;
#[path = "../src/denoise.rs"]
mod denoise;
#[path = "../src/duck.rs"]
mod duck;
#[path = "../src/exif.rs"]
mod exif;
#[path = "../src/extras.rs"]
mod extras;
#[path = "../src/files.rs"]
mod files;
#[path = "../src/guard.rs"]
mod guard;
#[path = "support/hilos.rs"]
mod hilos;
#[path = "../src/hotkeys.rs"]
mod hotkeys;
#[path = "../src/images.rs"]
mod images;
#[path = "../src/links.rs"]
mod links;
#[path = "support/media.rs"]
mod media_mock;
#[path = "../src/modes.rs"]
mod modes;
#[path = "../src/music/mod.rs"]
mod music;
#[path = "../src/net.rs"]
mod net;
#[path = "../src/notify.rs"]
mod notify;
#[path = "../src/perfmon.rs"]
mod perfmon;
#[path = "../src/plugins/mod.rs"]
mod plugins;
#[path = "../src/prefs.rs"]
mod prefs;
#[path = "../src/profile_image.rs"]
mod profile_image;
#[path = "../src/qr_login.rs"]
mod qr_login;
#[path = "../src/season.rs"]
mod season;
#[path = "../src/share.rs"]
mod share;
#[cfg(feature = "mock")]
#[path = "support/social.rs"]
mod social_mock;
#[path = "../src/soundboard.rs"]
mod soundboard;
#[path = "../src/sounds.rs"]
mod sounds;
#[path = "../src/spell.rs"]
mod spell;
#[path = "../src/switcher.rs"]
mod switcher;
#[path = "../src/system.rs"]
mod system;
#[path = "../src/taskbar.rs"]
mod taskbar;
#[path = "../src/tls.rs"]
mod tls;
#[path = "../src/token.rs"]
mod token;
#[path = "../src/translate.rs"]
mod translate;
#[path = "../src/tray.rs"]
mod tray;
#[path = "../src/ui.rs"]
mod ui;
#[path = "../src/updater.rs"]
mod updater;
#[path = "../src/video.rs"]
mod video;
#[path = "../src/video_decode.rs"]
mod video_decode;
#[path = "../src/video_quality.rs"]
mod video_quality;
#[path = "../src/voice.rs"]
mod voice;
#[cfg(feature = "mock")]
#[path = "support/voice_mock.rs"]
mod voice_mock;
#[path = "../src/voice_note.rs"]
mod voice_note;
#[path = "../src/voice_session.rs"]
mod voice_session;
#[path = "../src/web_login.rs"]
mod web_login;
#[path = "../src/webid.rs"]
mod webid;

#[path = "support/big.rs"]
mod big;

use std::io::{Read, Write};
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use flate2::{Compress, Compression, FlushCompress};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message as WsMessage;

slint::include_modules!();

const EPOCH: u64 = 1_420_070_400_000;
const ME: u64 = 100_000_000_000_000_001;
const GUILD: u64 = 200_000_000_000_000_001;
const GENERAL: u64 = 300_000_000_000_000_011;
const RUST: u64 = 300_000_000_000_000_012;
const MEMES: u64 = 300_000_000_000_000_013;
const DM: u64 = 400_000_000_000_000_001;
const VOICE: u64 = 300_000_000_000_000_021;
const ROCKY: u64 = 100_000_000_000_000_002;
const ANA: u64 = 100_000_000_000_000_003;
/// In «Sala común» but in no list the app has: her name comes with op 8.
const CARLA: u64 = 100_000_000_000_000_004;
/// Only found by a name search: no DM with us yet.
const CAMILA: u64 = 100_000_000_000_000_005;
const CARMEN: u64 = 100_000_000_000_000_006;
/// What the fake gateway and the fake voice server agree on.
const VOICE_SESSION: &str = "mocksession";
const VOICE_TOKEN: &str = "mock-token";
/// Go Live stream servers: Rocky's stream we watch, and our own screen.
const WATCH_RTC: u64 = 900;
const OWN_RTC: u64 = 901;
const STREAM_TOKEN: &str = "mock-stream-token";
/// Threads of #general (the second locked, the third archived) and two
/// posts of the «preguntas» forum.
const THREAD: u64 = 300_000_000_000_000_051;
const LOCKED_THREAD: u64 = 300_000_000_000_000_052;
const ARCHIVED_THREAD: u64 = 300_000_000_000_000_053;
const FORUM_POST: u64 = 300_000_000_000_000_054;
const FORUM_POST2: u64 = 300_000_000_000_000_055;
/// Messages per channel in the first history page.
const PAGE: u64 = 50;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn snowflake(ms: u64, n: u64) -> u64 {
    ((ms - EPOCH) << 22) | n
}

/// Ana and Rocky have avatars (served by the fake CDN); the long name has
/// none, so its initials show.
fn user(id: u64, name: &str, global: &str) -> Value {
    let avatar = match id % 10 {
        1 => Some("a1b2c3"),
        2 => Some("0f0f0f"),
        3 => Some("abcdef"),
        _ => None,
    };
    json!({ "id": id.to_string(), "username": name, "global_name": global, "avatar": avatar })
}

/// An image attachment on the fake CDN.
fn picture(id: u64, name: &str, w: u32, h: u32) -> Value {
    json!({
        "id": id.to_string(), "filename": name, "size": w * h / 3,
        "url": format!("https://cdn.discordapp.com/attachments/1/{id}/{name}"),
        "proxy_url": format!("https://media.discordapp.net/attachments/1/{id}/{name}"),
        "width": w, "height": h, "content_type": "image/png"
    })
}

fn text_ch(id: u64, name: &str, kind: u8, pos: i32, parent: Option<u64>) -> Value {
    json!({
        "id": id.to_string(), "type": kind, "name": name, "position": pos,
        "parent_id": parent.map(|p| p.to_string()),
    })
}

fn thread(id: u64, parent: u64, name: &str, archived: bool, locked: bool) -> Value {
    json!({
        "id": id.to_string(), "type": 11, "name": name, "parent_id": parent.to_string(),
        "thread_metadata": { "archived": archived, "locked": locked }
    })
}

/// The settings proto of READY: online, «💻 Programando DisCol».
fn mock_settings_proto() -> String {
    use base64::Engine;
    use dl_core::presence::{CustomStatus, Status, with_status};
    let custom = CustomStatus {
        text: "Programando DisCol".into(),
        emoji: "💻".into(),
        ..Default::default()
    };
    let custom = if std::env::var_os("DL_MOCK_EMOJI_SERVIDOR").is_some() {
        CustomStatus {
            emoji: "cangrejo_feliz".into(),
            emoji_id: Some(800_000_000_000_000_001),
            ..custom
        }
    } else {
        custom
    };
    let mut blob = with_status(&[], Status::Online, Some(&custom)).unwrap_or_default();
    blob.extend(mock_folders());
    base64::engine::general_purpose::STANDARD.encode(blob)
}

/// Campo 14 de los ajustes: la carpeta «Ocio» (violeta) con dos servidores,
/// cerrada, y uno suelto.
fn mock_folders() -> Vec<u8> {
    // Todo mide menos de 128 bytes: la longitud cabe en uno.
    let field = |n: u8, body: &[u8]| [&[n << 3 | 2, body.len() as u8], body].concat();
    let ids = |list: &[u64]| -> Vec<u8> { list.iter().flat_map(|i| i.to_le_bytes()).collect() };
    let folder = [
        field(1, &ids(&[200_000_000_000_000_002, 200_000_000_000_000_003])),
        field(2, &[0x08, 0x07]),
        field(3, &field(1, b"Ocio")),
        // 0x9B59B6 en varint.
        field(4, &[0x08, 0xB6, 0xB3, 0xED, 0x04]),
    ]
    .concat();
    let single = field(1, &ids(&[GUILD]));
    field(14, &[field(1, &single), field(1, &folder)].concat())
}

fn mock_song() -> Value {
    json!({"type": 2, "name": "Spotify", "details": "Canción de prueba", "state": "Grupo Inventado; Otra Voz",
        "timestamps": {"start": now_ms() - 70_000, "end": now_ms() + 130_000},
        "assets": {"large_image": "spotify:ab67616d", "large_text": "Disco"}})
}

fn mock_game() -> Value {
    json!({"type": 0, "name": "Factorio", "details": "Fábrica del norte", "state": "En grupo (2 de 4)",
        "application_id": "500", "timestamps": {"start": now_ms() - 3_700_000},
        "assets": {"large_image": "600"}})
}

/// Our profile on the fake API: no Nitro, an accent colour and a banner
/// (Discord keeps a banner after Nitro ends).
fn mock_profile() -> String {
    json!({
        "user": { "id": ME.to_string(), "username": "nico", "global_name": "Nico",
                  "avatar": "a1b2c3", "banner": "beef01", "accent_color": 0x5865F2 },
        "user_profile": { "bio": "Hago un cliente ligero de Discord en Rust 🦀\nNegro OLED y poca RAM.",
                          "pronouns": "él", "accent_color": 0x5865F2, "banner": "beef01",
                          "theme_colors": null },
        "premium_type": 0
    })
    .to_string()
}

/// `DL_MOCK_MODERADOR`: el servidor no es nuestro y tenemos un rol con
/// algunos permisos, por debajo de otro.
fn moderator() -> bool {
    std::env::var_os("DL_MOCK_MODERADOR").is_some()
}

/// Los roles del servidor falso; el editor los cambia de verdad (aquí).
fn mock_roles() -> &'static std::sync::Mutex<Vec<Value>> {
    static ROLES: std::sync::OnceLock<std::sync::Mutex<Vec<Value>>> = std::sync::OnceLock::new();
    ROLES.get_or_init(|| {
        let role = |n: u64, name: &str, permissions: u64, position: i32, color: u32| {
            json!({ "id": (700_000_000_000_000_000 + n).to_string(), "name": name,
                    "permissions": permissions.to_string(), "position": position, "color": color,
                    "hoist": n <= 2, "managed": n == 2 })
        };
        let mut list = vec![
            json!({ "id": GUILD.to_string(), "name": "@everyone", "permissions": "1071698660929",
                    "position": 0, "color": 0 }),
            role(1, "Moderación", 0, 3, 0xE6_7E22),
            role(2, "Bots", 0, 2, 0x58_65F2),
            role(3, "Artistas", 0, 1, 0xEB_459E),
        ];
        if moderator() {
            use dl_core::permissions as p;
            let mine = p::KICK_MEMBERS
                | p::MODERATE_MEMBERS
                | p::MANAGE_ROLES
                | p::MANAGE_CHANNELS
                | p::VIEW_AUDIT_LOG;
            list.push(role(4, "Capitanía", mine, 4, 0x2E_CC71));
            list.push(role(5, "Dirección", p::ADMINISTRATOR, 5, 0xF1_C40F));
        }
        std::sync::Mutex::new(list)
    })
}

/// Quién está en la sala de voz. `DL_MOCK_GENTE=<n>`: solo las `n` primeras
/// personas, o gente inventada hasta llegar a `n`.
fn people_in_voice() -> Value {
    let mut all = vec![
        json!({ "user_id": ANA.to_string(), "channel_id": VOICE.to_string(), "session_id": "x", "self_video": true }),
        json!({ "user_id": ROCKY.to_string(), "channel_id": VOICE.to_string(), "session_id": "y", "self_mute": true, "self_stream": true }),
        json!({ "user_id": CARLA.to_string(), "channel_id": VOICE.to_string(), "session_id": "w", "self_deaf": true, "self_mute": true }),
    ];
    let wanted = std::env::var("DL_MOCK_GENTE")
        .ok()
        .and_then(|v| v.parse().ok());
    if let Some(n) = wanted {
        for i in all.len()..n {
            let id = 100_000_000_000_007_000 + i as u64;
            let name = format!("Persona {i}");
            all.push(
                json!({ "user_id": id.to_string(), "channel_id": VOICE.to_string(),
                "session_id": format!("g{i}"), "self_mute": i % 3 == 0,
                "member": { "user": user(id, "persona", &name), "roles": [] } }),
            );
        }
        all.truncate(n);
    }
    Value::Array(all)
}

/// Moderación, roles y permisos de canal contra el mock (nunca Discord).
fn mock_roles_answer(line: &str, sent: &[u8]) -> Option<String> {
    let mut words = line.split(' ');
    let (method, path) = (words.next()?, words.next()?);
    let sent: Value = serde_json::from_slice(sent).unwrap_or_default();
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    let member = |id: &str| {
        let id = id.parse().unwrap_or(0);
        let (name, global, roles): (&str, &str, &[&str]) = match id {
            ANA => ("ana", "Ana", &["700000000000000001"]),
            ROCKY => ("rocky_pal", "Rocky", &["700000000000000001"]),
            CARLA => ("carla", "Carla", &["700000000000000003"]),
            CAMILA => ("camila", "Camila", &[]),
            _ => ("persona", "Persona", &[]),
        };
        json!({ "user": user(id, name, global), "roles": roles })
    };
    let mut roles = mock_roles().lock().unwrap();
    let answer = match (method, &parts[..]) {
        ("GET", ["guilds", _, "members", id]) => {
            let mut m = member(id);
            // `DL_MOCK_AISLADO`: ya está aislado (quitar el aislamiento).
            if std::env::var_os("DL_MOCK_AISLADO").is_some() {
                m["communication_disabled_until"] = json!("2099-01-01T00:00:00+00:00");
            }
            return Some(m.to_string());
        }
        ("PATCH", ["guilds", _, "members", id]) => {
            let mut m = member(id);
            m["communication_disabled_until"] = sent["communication_disabled_until"].clone();
            m.to_string()
        }
        ("DELETE", ["guilds", _, "members", _])
        | ("PUT", ["guilds", _, "bans", _])
        | (
            "PUT" | "DELETE",
            ["guilds", _, "members", _, "roles", _] | ["channels", _, "permissions", _],
        ) => "{}".into(),
        ("POST", ["guilds", _, "roles"]) => {
            let id = 700_000_000_000_000_100 + roles.len() as u64;
            let role = json!({ "id": id.to_string(), "name": sent["name"], "permissions": "0",
                               "position": 1, "color": 0 });
            roles.push(role.clone());
            role.to_string()
        }
        ("PATCH", ["guilds", _, "roles"]) => {
            for moved in sent.as_array()? {
                if let Some(r) = roles.iter_mut().find(|r| r["id"] == moved["id"]) {
                    r["position"] = moved["position"].clone();
                }
            }
            Value::from(roles.clone()).to_string()
        }
        ("PATCH", ["guilds", _, "roles", id]) => {
            let role = roles.iter_mut().find(|r| r["id"] == *id)?;
            for (key, value) in sent.as_object()? {
                role[key] = value.clone();
            }
            role.to_string()
        }
        ("DELETE", ["guilds", _, "roles", id]) => {
            roles.retain(|r| r["id"] != *id);
            "{}".into()
        }
        _ => return None,
    };
    eprintln!("mock: {method} {path} {sent}");
    Some(answer)
}

fn ready() -> Value {
    let c = |n: u64| 300_000_000_000_000_000 + n;
    json!({
        "v": 9,
        "session_id": "mocksession",
        "resume_gateway_url": "ws://127.0.0.1:1",
        "user": user(ME, "nico", "Nico"),
        // Our saved status: online with a custom status (settings proto).
        "user_settings_proto": mock_settings_proto(),
        "guilds": [
            {
                "id": GUILD.to_string(),
                "name": "Cueva Rust",
                "icon": "c0ffee",
                "banner": "ba77e7",
                // Nuestro: el menú del servidor ofrece gestionarlo.
                // `DL_MOCK_MODERADOR`: de otra persona, y somos «Capitanía».
                "owner_id": if moderator() { "100000000000000998".to_owned() } else { ME.to_string() },
                "members": if moderator() {
                    json!([{ "user_id": ME.to_string(), "roles": ["700000000000000004"] }])
                } else {
                    json!([])
                },
                "default_message_notifications": 1,
                "roles": mock_roles().lock().unwrap().clone(),
                "voice_states": people_in_voice(),
                "channels": [
                    text_ch(c(1), "Información", 4, 1, None),
                    text_ch(c(2), "anuncios", 5, 0, Some(c(1))),
                    text_ch(c(3), "reglas", 0, 1, Some(c(1))),
                    text_ch(c(10), "Charla", 4, 0, None),
                    general_ch(),
                    text_ch(c(12), "rust", 0, 1, Some(c(10))),
                    text_ch(c(13), "memes-y-cosas-con-un-nombre-muy-largo", 0, 2, Some(c(10))),
                    text_ch(c(14), "preguntas", 15, 3, Some(c(10))),
                    text_ch(c(20), "Voz", 4, 2, None),
                    text_ch(c(21), "Sala común", 2, 0, Some(c(20))),
                    text_ch(c(22), "Juegos", 2, 1, Some(c(20))),
                ],
                "threads": [
                    thread(THREAD, GENERAL, "Ideas para la versión 2", false, false),
                    thread(LOCKED_THREAD, GENERAL, "Normas del servidor", false, true),
                    thread(ARCHIVED_THREAD, GENERAL, "Quedada de noviembre", true, false),
                    thread(FORUM_POST, c(14), "¿Cómo se mide la RAM?", false, false),
                    thread(FORUM_POST2, c(14), "Atajos de teclado", false, false),
                ]
            },
            { "id": "200000000000000002", "properties": { "name": "Juegos de Mesa", "icon": "beef01", "owner_id": ROCKY.to_string() }, "channels": [
                {
                    "id": c(30).to_string(), "type": 0, "name": "partidas", "position": 0,
                    "last_message_id": "900000000000000040"
                }
            ]},
            { "id": "200000000000000003", "properties": { "name": "Trabajo" }, "channels": [
                text_ch(c(40), "general", 0, 0, None)
            ]}
        ],
        "private_channels": [
            { "id": "400000000000000001", "type": 1, "recipient_ids": ["100000000000000002"], "last_message_id": "900000000000000005" }
        ],
        "users": [ user(100_000_000_000_000_002, "rocky_pal", "Rocky") ],
        // #memes… silenced (nothing), the rest follow the guild (mentions).
        "user_guild_settings": { "entries": [
            { "guild_id": GUILD.to_string(), "message_notifications": 3,
              "channel_overrides": [ { "channel_id": MEMES.to_string(), "message_notifications": 2 } ] },
            { "guild_id": null, "muted": false, "channel_overrides": [] }
        ] },
        // #partidas has unread messages; #rust and the DM start read, so
        // what arrives later marks them.
        "read_state": { "entries": [
            // #general: leído hasta antes de los ejemplos nuevos («Nuevos»).
            { "id": GENERAL.to_string(), "last_message_id": snowflake(now_ms() - 3 * 3_600_000 + 36 * 60_000 + 30_000, 0).to_string() },
            { "id": c(30).to_string(), "last_message_id": "900000000000000030", "mention_count": 1 },
            { "id": RUST.to_string(), "last_message_id": "0" },
            { "id": DM.to_string(), "last_message_id": "900000000000000005" }
        ], "partial": false, "version": 1 }
    })
}

/// #general with a recent last message, so it opens unread.
fn general_ch() -> Value {
    let mut g = text_ch(GENERAL, "general", 0, 0, Some(300_000_000_000_000_010));
    g["last_message_id"] = json!(snowflake(now_ms(), 999).to_string());
    // Reglas propias: «Artistas» no escribe y Ana sí gestiona mensajes.
    g["permission_overwrites"] = json!([
        { "id": "700000000000000003", "type": 0, "allow": "64", "deny": "2048" },
        { "id": ANA.to_string(), "type": 1, "allow": "8192", "deny": "0" }
    ]);
    g
}

/// Messages the client used to show as «contenido no compatible»: system
/// messages, bot embeds with fields and buttons, components v2, a poll, a
/// forward, stickers, a spoiler picture and a pin.
fn unusual_messages(t: &dyn Fn(u64) -> u64) -> Vec<Value> {
    let carla = user(CARLA, "carla", "Carla");
    let bot = user(100_000_000_000_000_009, "sorteos", "Sorteos Bot");
    let ana = user(ANA, "ana", "Ana");
    let media = |id: u64, name: &str, w: u32, h: u32| {
        json!({ "url": format!("https://cdn.discordapp.com/attachments/1/{id}/{name}"),
                "proxy_url": format!("https://media.discordapp.net/attachments/1/{id}/{name}"),
                "width": w, "height": h })
    };
    vec![
        message(
            snowflake(t(37), 13),
            carla.clone(),
            "",
            json!({ "type": 7 }),
        ),
        message(
            snowflake(t(38), 14),
            bot.clone(),
            "",
            json!({
                "embeds": [{ "type": "rich", "title": "5 llaves Premium", "color": 0x3FBF6F,
                    "url": "https://example.org/sorteo",
                    "author": { "name": "Sorteos Bot" },
                    "fields": [ { "name": "Ganadores", "value": "**5**", "inline": true },
                                { "name": "Termina", "value": "en 2 horas", "inline": true } ],
                    "footer": { "text": "Pulsa «Participar» para entrar" } }],
                "components": [{ "type": 1, "components": [
                    { "type": 2, "style": 1, "label": "Participar" },
                    { "type": 2, "style": 5, "label": "Ver sorteo", "url": "https://example.org/sorteo" } ] }]
            }),
        ),
        message(
            snowflake(t(39), 15),
            bot.clone(),
            "",
            json!({
                "flags": 32768,
                "components": [{ "type": 17, "accent_color": 0x5B8CFF, "components": [
                    { "type": 9, "components": [
                        { "type": 10, "content": "## Panel de control\nElige qué quieres hacer con tu cuenta." } ],
                      "accessory": { "type": 11, "media": media(710_001, "logo.png", 128, 128) } },
                    { "type": 14, "divider": true },
                    { "type": 12, "items": [ { "media": media(710_002, "captura.png", 1280, 720) },
                                             { "media": media(710_003, "otra.png", 800, 800) } ] },
                    { "type": 10, "content": "-# Componentes v2 · se actualiza solo" },
                    { "type": 1, "components": [
                        { "type": 2, "style": 1, "label": "Canjear" },
                        { "type": 2, "style": 2, "label": "Estadísticas" },
                        { "type": 2, "style": 5, "label": "Web", "url": "https://example.org/panel" } ] },
                    { "type": 1, "components": [ { "type": 3, "placeholder": "Elige un servidor" } ] }
                ] }]
            }),
        ),
        message(
            snowflake(t(40), 16),
            ana.clone(),
            "",
            json!({
                "poll": { "question": { "text": "¿Qué probamos el sábado?" },
                    "answers": [ { "answer_id": 1, "poll_media": { "text": "Llamada con vídeo" } },
                                 { "answer_id": 2, "poll_media": { "text": "Compartir pantalla" } },
                                 { "answer_id": 3, "poll_media": { "text": "Nada, a dormir" } } ],
                    "allow_multiselect": false,
                    "results": { "is_finalized": false, "answer_counts": [
                        { "id": 1, "count": 6, "me_voted": true }, { "id": 2, "count": 3, "me_voted": false },
                        { "id": 3, "count": 1, "me_voted": false } ] } }
            }),
        ),
        message(
            snowflake(t(41), 17),
            carla.clone(),
            "",
            json!({
                "message_reference": { "type": 1, "message_id": "1" },
                "message_snapshots": [{ "message": {
                    "content": "Mensaje reenviado desde otro canal con **formato**.",
                    "attachments": [ picture(700_010, "reenviada.png", 640, 360) ] } }]
            }),
        ),
        message(
            snowflake(t(42), 18),
            carla.clone(),
            "",
            json!({
                "sticker_items": [ { "id": "750001", "name": "Gato feliz", "format_type": 1 },
                                   { "id": "750002", "name": "Baile", "format_type": 3 } ]
            }),
        ),
        message(
            snowflake(t(43), 19),
            ana.clone(),
            "No mires si no has visto el final ||el mayordomo||",
            json!({
                "attachments": [ picture(700_011, "SPOILER_final.png", 800, 450) ]
            }),
        ),
        // `DL_MOCK_CLIP=<s>`: un MP4 adjunto y otro por enlace, que se
        // reproduce entonces (único caso en que la app falsa sale a internet).
        match std::env::var_os("DL_MOCK_CLIP") {
            None => message(snowflake(t(44), 20), ana, "", json!({ "type": 6 })),
            Some(_) => message(
                snowflake(t(44), 20),
                ana,
                "https://www.w3schools.com/html/mov_bbb.mp4",
                json!({ "attachments": [ {
                    "id": "700020", "filename": "partida.mp4", "size": 509_645,
                    "duration_secs": 61.4,
                    "url": "https://cdn.discordapp.com/attachments/1/700020/partida.mp4?ex=1",
                    "proxy_url": "https://media.discordapp.net/attachments/1/700020/partida.mp4?ex=1"
                } ] }),
            ),
        },
    ]
}

fn message(id: u64, author: Value, content: &str, extra: Value) -> Value {
    message_in(GENERAL, id, author, content, extra)
}

fn message_in(channel: u64, id: u64, author: Value, content: &str, extra: Value) -> Value {
    let mut m = json!({
        "id": id.to_string(),
        "channel_id": channel.to_string(),
        "guild_id": GUILD.to_string(),
        "author": author,
        "content": content,
        "timestamp": "2026-12-17T10:00:00.000000+00:00",
        "edited_timestamp": null,
        "mention_everyone": false,
        "mentions": [],
        "reactions": [],
    });
    if let (Value::Object(m), Value::Object(e)) = (&mut m, extra) {
        m.extend(e);
    }
    m
}

/// Newest first, as Discord sends history. `older` gives the batch before.
fn history(older: bool) -> String {
    let ana = user(100_000_000_000_000_003, "ana", "Ana");
    let rocky = user(100_000_000_000_000_002, "rocky_pal", "Rocky");
    let me = user(ME, "nico", "Nico");
    let long = user(
        100_000_000_000_000_004,
        "x",
        "Un nombre de usuario larguísimo que no cabe en la cabecera del mensaje",
    );
    let base = now_ms() - 3 * 3_600_000;
    let mut v = Vec::new();
    if older {
        for i in 0..20u64 {
            v.push(message(
                snowflake(base - 86_400_000 + i * 60_000, i),
                ana.clone(),
                &format!("Mensaje antiguo número {i}"),
                json!({}),
            ));
        }
    } else {
        let t = |min: u64| base + min * 60_000;
        // Filler before the curated messages, up to PAGE in total.
        let unusual = unusual_messages(&t);
        for i in 0..PAGE - 12 - unusual.len() as u64 {
            v.push(message(
                snowflake(base - (PAGE - i) * 120_000, 100 + i),
                rocky.clone(),
                &format!("Mensaje de relleno {i} para medir la memoria con un historial completo."),
                json!({}),
            ));
        }
        let first = snowflake(t(0), 1);
        v.push(message(
            first,
            ana.clone(),
            "Buenos días. ¿Alguien probó el cliente nuevo? **Gasta muy poca memoria**",
            json!({}),
        ));
        v.push(message(
            snowflake(t(1), 2),
            ana.clone(),
            "Tiene _cursiva_, ~~tachado~~ y `código`. Y emojis propios <:cave:123456> <a:party:123457>",
            json!({}),
        ));
        v.push(message(
            snowflake(t(3), 3),
            rocky.clone(),
            "```rust\nfn main() {\n    println!(\"hola\");\n}\n```",
            json!({}),
        ));
        v.push(message(snowflake(t(4), 4), rocky.clone(), "Mira <https://slint.dev> y avisa a <@100000000000000003> en <#300000000000000012>", json!({
            "reactions": [ { "emoji": { "id": null, "name": "🔥" }, "count": 3, "me": true },
                           { "emoji": { "id": "123", "name": "cave" }, "count": 1, "me": false } ]
        })));
        v.push(message(
            snowflake(t(20), 5),
            me.clone(),
            "Sí, lo estoy probando ahora mismo.",
            json!({ "edited_timestamp": "2026-12-17T10:00:00.000000+00:00" }),
        ));
        v.push(message(
            snowflake(t(21), 6),
            ana.clone(),
            "¿Cuánta RAM usa?",
            json!({
                // Un hilo salió de este mensaje.
                "thread": { "id": THREAD.to_string(), "type": 11, "name": "Ideas para la versión 2",
                            "parent_id": GENERAL.to_string(), "message_count": 12,
                            "thread_metadata": { "archived": false, "locked": false } },
                "message_reference": { "message_id": snowflake(t(20), 5).to_string() }
            }),
        ));
        v.push(message(
            snowflake(t(22), 7),
            me.clone(),
            "Menos de 30 MB con todo abierto. Spoiler: ||es un secreto||",
            json!({}),
        ));
        v.push(message(
            snowflake(t(30), 8),
            long.clone(),
            "Hola <@100000000000000001>, ¿me pasas el enlace?",
            json!({
                "mentions": [ { "id": ME.to_string() } ]
            }),
        ));
        v.push(message(snowflake(t(31), 9), rocky.clone(), "Un mensaje largo para comprobar el ajuste de línea: el texto tiene que partirse en varias líneas sin salirse de la columna y sin solaparse con las acciones de la derecha.", json!({})));
        v.push(message(
            snowflake(t(35), 10),
            ana.clone(),
            "Fotos de la quedada:",
            json!({ "attachments": [
                picture(700_001, "paisaje.png", 1600, 900),
                picture(700_002, "retrato.png", 600, 1200),
                { "id": "700003", "filename": "acta-de-la-reunion.pdf", "size": 284_000,
                  "url": "https://cdn.discordapp.com/attachments/1/700003/acta-de-la-reunion.pdf",
                  "proxy_url": "https://media.discordapp.net/attachments/1/700003/acta-de-la-reunion.pdf",
                  "content_type": "application/pdf" }
            ] }),
        ));
        v.push(message(
            snowflake(t(33), 11),
            rocky.clone(),
            "Mirad esto https://slint.dev/blog",
            json!({ "embeds": [
                { "type": "article", "title": "Slint 1.19: menos memoria con el renderer por software",
                  "url": "https://slint.dev/blog/slint-1.19",
                  "description": "Novedades del toolkit: **renderizado parcial**, fuentes del sistema y `ListView` más rápido. Ideal para apps pequeñas.",
                  "color": 0x5B8CFF,
                  "provider": { "name": "Slint" },
                  "thumbnail": { "url": "https://slint.dev/logo.png",
                                 "proxy_url": "https://media.discordapp.net/external/abc/logo.png",
                                 "width": 256, "height": 256 } },
                { "type": "image", "title": "Atardecer en la sierra", "url": "file:///C:/Windows/notepad.exe",
                  "color": 0xFFAA33, "provider": { "name": "Galería" },
                  "image": { "url": "https://x/1.png",
                             "proxy_url": "https://media.discordapp.net/external/def/atardecer.png",
                             "width": 1200, "height": 800 } },
                { "type": "link", "title": "Tercer enlace", "url": "https://example.org/3" },
                { "type": "link", "title": "Cuarto enlace", "url": "https://example.org/4" }
            ] }),
        ));
        v.push(message(
            snowflake(t(36), 12),
            me.clone(),
            "Vista previa con miniatura <:cave:123456>",
            json!({ "embeds": [
                { "title": "Miniatura por el proxy de Discord", "url": "https://example.org/ext",
                  "description": "La miniatura de 80×80 llega por images-ext, el proxy de medios de Discord.",
                  "thumbnail": { "proxy_url": "https://images-ext-1.discordapp.net/external/x/a.png",
                                 "width": 80, "height": 80 } }
            ] }),
        ));
        v.extend(unusual);
        // `DL_MOCK_TARJETAS=invita|caducada|evento|enlaces|varias`: al final
        // de #general, las tarjetas de invitación o los enlaces con imagen.
        let cards = std::env::var("DL_MOCK_TARJETAS").unwrap_or_default();
        let wide = json!({ "type": "article", "title": "GitHub - faro/farol: Un cliente pequeño para charlar con poca memoria",
            "url": "https://github.com/faro/farol",
            "description": "Un cliente pequeño para charlar con poca memoria, escrito en Rust - faro/farol",
            "provider": { "name": "GitHub" },
            "thumbnail": { "url": "https://opengraph.example.org/faro/farol",
                "proxy_url": "https://images-ext-1.discordapp.net/external/gh/https/opengraph.example.org/faro/farol",
                "width": 1200, "height": 600 } });
        let photo = json!({ "type": "image", "url": "https://example.org/fotos/puerto.png",
            "thumbnail": { "url": "https://example.org/fotos/puerto.png",
                "proxy_url": "https://images-ext-1.discordapp.net/external/ph/https/example.org/fotos/puerto.png",
                "width": 1600, "height": 900 } });
        let square = json!({ "type": "link", "title": "Una página con el logotipo cuadrado", "url": "https://example.org/wiki",
            "description": "La miniatura pequeña se queda a la derecha del texto.", "provider": { "name": "Enciclopedia" },
            "thumbnail": { "proxy_url": "https://images-ext-1.discordapp.net/external/sq/https/example.org/logo.png",
                "width": 512, "height": 512 } });
        let shown: Vec<(&str, Value)> = match cards.as_str() {
            "invita" => vec![("https://discord.gg/faro", json!({}))],
            "caducada" => vec![
                ("Entrad en https://discord.gg/caducada", json!({})),
                ("https://discord.gg/fallo", json!({})),
                ("https://discord.com/invite/grupo", json!({})),
            ],
            "evento" => vec![("https://discord.gg/faro?event=77", json!({}))],
            "enlaces" => vec![
                ("https://example.org/wiki", json!({ "embeds": [square] })),
                ("https://github.com/faro/farol", json!({ "embeds": [wide] })),
            ],
            "foto" => vec![(
                "https://example.org/fotos/puerto.png",
                json!({ "embeds": [photo] }),
            )],
            "varias" => vec![(
                "discord.gg/cueva discord.gg/rust-es discord.gg/captcha discord.gg/cuarta",
                json!({}),
            )],
            _ => Vec::new(),
        };
        for (i, (text, extra)) in shown.into_iter().enumerate() {
            let i = i as u64;
            v.push(message(
                snowflake(now_ms() - 30_000 + i * 1000, 950 + i),
                ana.clone(),
                text,
                extra,
            ));
        }
        if std::env::var_os("DL_MOCK_SECRETOS").is_some() {
            for (i, text) in [
                "Mi correo es ana@**example.com** y mi número +34 612 345 678",
                "Entra en https://discord.gg/AbC123xyz y trae a <@100000000000000002>",
                "Good morning <@100000000000000002>, the new client is *really* light. Write to ana@example.com or see https://example.org/notes",
            ]
            .into_iter()
            .enumerate()
            {
                let i = i as u64;
                let extra = json!({ "mentions": [rocky.clone()] });
                v.push(message(snowflake(now_ms() - 60_000 + i * 1000, 900 + i), ana.clone(), text, extra));
            }
        }
    }
    let filler = v.len().min(PAGE as usize / 2);
    big::crowd(&mut v[..filler], ROCKY);
    v.sort_by_key(|m| m["id"].as_str().and_then(|id| id.parse::<u64>().ok()));
    v.reverse();
    serde_json::to_string(&v).unwrap()
}

/// PAGE invented messages for another channel, newest first.
fn filler_history(channel: u64) -> String {
    let people = [
        user(100_000_000_000_000_002, "rocky_pal", "Rocky"),
        user(100_000_000_000_000_003, "ana", "Ana"),
        user(ME, "nico", "Nico"),
    ];
    let base = now_ms() - 2 * 3_600_000;
    let mut v: Vec<Value> = (0..PAGE)
        .map(|i| {
            message_in(
                channel,
                snowflake(base + i * 90_000, 200 + i),
                people[(i % 3) as usize].clone(),
                &format!("Mensaje {i} en este canal: texto con **negrita**, `código` y un enlace https://example.org/{i}"),
                // Every fifth message carries a picture: images in all three
                // channels for the RAM gate.
                if i % 5 == 4 {
                    json!({ "attachments": [ picture(channel % 1000 * 1000 + i, "captura.png", 1280, 720) ] })
                } else {
                    json!({})
                },
            )
        })
        .collect();
    big::crowd(&mut v, ROCKY);
    v.reverse();
    serde_json::to_string(&v).unwrap()
}

fn deflate(c: &mut Compress, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 1024);
    c.compress_vec(data, &mut out, FlushCompress::Sync).unwrap();
    out
}

/// What woke the fake gateway.
enum Ev {
    Ws(Option<Result<WsMessage, tokio_tungstenite::tungstenite::Error>>),
    Step,
    Call,
    /// A call in the DM that does not ring for us (Rocky is in it).
    Ongoing,
    Effect(Value),
}

/// Waits until `t`; forever with `None`.
async fn until(t: Option<tokio::time::Instant>) {
    match t {
        Some(t) => tokio::time::sleep_until(t).await,
        None => std::future::pending().await,
    }
}

/// Respuesta a un silencio: los ajustes del servidor con lo pedido (el
/// mapa `channel_overrides` pasa a lista, como responde Discord).
fn mock_guild_settings(line: &str, sent: &[u8]) -> String {
    let target = line
        .strip_prefix("PATCH /users/@me/guilds/")
        .and_then(|r| r.split('/').next())
        .unwrap_or("@me");
    let sent: Value = serde_json::from_slice(sent).unwrap_or_default();
    let guild = if target == "@me" {
        Value::Null
    } else {
        json!(target)
    };
    let mut out = json!({ "guild_id": guild, "muted": sent["muted"].as_bool().unwrap_or(false) });
    if let Some(c) = sent.get("mute_config") {
        out["mute_config"] = c.clone();
    }
    if let Some(map) = sent["channel_overrides"].as_object() {
        out["channel_overrides"] = map
            .iter()
            .map(|(id, o)| {
                json!({ "channel_id": id, "muted": o["muted"].clone(),
                        "mute_config": o.get("mute_config").cloned().unwrap_or(Value::Null),
                        "message_notifications": 3 })
            })
            .collect();
        out.as_object_mut().map(|o| o.remove("muted"));
    }
    eprintln!("mock: silencio {target} {out}");
    out.to_string()
}

/// Dos mensajes fijados (el primero está en el historial de #general).
/// Servidores nuevos del mock (crear, unirse): ids que no chocan.
static NEXT_GUILD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// `/invites/caducada` no existe y `/invites/captcha` pide captcha al
/// unirse (como Discord con las cuentas de usuario).
fn mock_server_refusal(line: &str) -> Option<(&'static str, String)> {
    if line.starts_with("GET /invites/caducada") {
        return Some((
            "404 Not Found",
            r#"{"message":"Invitación desconocida","code":10006}"#.into(),
        ));
    }
    if line.starts_with("GET /invites/fallo") {
        return Some(("500 Internal Server Error", "{}".into()));
    }
    if line.starts_with("POST /invites/captcha ") {
        eprintln!("mock: unirse pide captcha");
        return Some((
            "400 Bad Request",
            r#"{"captcha_key":["captcha-required"],"captcha_sitekey":"mock","captcha_service":"hcaptcha"}"#.into(),
        ));
    }
    None
}

/// Crear y gestionar servidores contra el mock (nunca Discord).
fn mock_server_answer(line: &str, sent: &[u8]) -> Option<String> {
    let sent: Value = serde_json::from_slice(sent).unwrap_or_default();
    let next =
        || 200_000_000_000_000_100 + NEXT_GUILD.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if line.starts_with("POST /guilds ") {
        let id = next();
        eprintln!("mock: servidor creado ({id})");
        let c = |n: u64| (id + 100_000_000_000_000_000 + n).to_string();
        return Some(
            json!({
                "id": id.to_string(), "name": sent["name"], "owner_id": ME.to_string(),
                "icon": if sent["icon"].is_string() { json!("1c0") } else { Value::Null },
                "roles": [{ "id": id.to_string(), "name": "@everyone", "permissions": "1071698660929", "position": 0 }],
                "channels": [
                    { "id": c(1), "type": 4, "name": "Canales de texto", "position": 0 },
                    { "id": c(2), "type": 0, "name": "general", "position": 0, "parent_id": c(1) },
                    { "id": c(3), "type": 4, "name": "Canales de voz", "position": 1 },
                    { "id": c(4), "type": 2, "name": "General", "position": 0, "parent_id": c(3) }
                ]
            })
            .to_string(),
        );
    }
    if let Some(code) = line
        .strip_prefix("GET /invites/")
        .and_then(|r| r.split(['?', ' ']).next())
    {
        eprintln!("mock: vista previa de la invitación {code}");
        match code {
            // Tarjeta completa: banner, etiqueta, temas y un evento.
            "faro" => {
                return Some(
                    json!({
                        "code": code, "type": 0,
                        "approximate_member_count": 5_747, "approximate_presence_count": 515,
                        "guild": { "id": "1420070400000000000", "name": "El Faro de Rust", "icon": "fa40",
                            "banner": if line.contains("event_id") { Value::Null } else { json!("ba40") },
                            "description": "Programas pequeños que gastan poco: dudas, proyectos y charlas los jueves.",
                            "features": ["COMMUNITY", "VERIFIED"] },
                        "profile": { "tag": "FARO", "badge_hash": "bd40", "brand_color_primary": "#7a2430",
                            "traits": [{ "label": "Rust" }, { "label": "Interfaces" }, { "label": "Código abierto" }] },
                        "guild_scheduled_event": if line.contains("event_id") {
                            json!({ "name": "Charla: medir la memoria", "scheduled_start_time": "2027-01-14T18:00:00+00:00",
                                "entity_metadata": { "location": "Sala común" } })
                        } else { Value::Null }
                    })
                    .to_string(),
                );
            }
            // Ya se está dentro de este servidor.
            "cueva" => {
                return Some(
                    json!({
                        "code": code, "type": 0,
                        "approximate_member_count": 48, "approximate_presence_count": 6,
                        "guild": { "id": GUILD.to_string(), "name": "La Cueva", "icon": "1c1", "features": [] }
                    })
                    .to_string(),
                );
            }
            "grupo" => {
                return Some(
                    json!({
                        "code": code, "type": 1, "guild": null, "approximate_member_count": 4,
                        "channel": { "id": "300000000000000777", "name": "Viaje a la sierra", "type": 3, "icon": null }
                    })
                    .to_string(),
                );
            }
            _ => {}
        }
        return Some(
            json!({
                "code": code, "approximate_member_count": 12_345, "approximate_presence_count": 678,
                "guild": { "id": "200000000000000090", "name": "Rust en Español", "icon": "abc123" },
                "channel": { "id": "300000000000000090", "name": "bienvenida", "type": 0 }
            })
            .to_string(),
        );
    }
    if line.starts_with("POST /invites/") {
        eprintln!("mock: entrar con una invitación");
        return Some(r#"{"guild_id":"200000000000000090","new_member":true}"#.into());
    }
    if let Some(guild) = line
        .strip_prefix("POST /guilds/")
        .and_then(|r| r.split_once("/channels "))
        .map(|(g, _)| g.to_owned())
    {
        let id =
            300_000_000_000_000_500 + NEXT_GUILD.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        eprintln!("mock: canal creado ({id})");
        let mut ch = json!({
            "id": id.to_string(), "guild_id": guild, "type": sent["type"], "name": sent["name"], "position": 99
        });
        if sent["parent_id"].is_string() {
            ch["parent_id"] = sent["parent_id"].clone();
        }
        return Some(ch.to_string());
    }
    if line.starts_with("POST /channels/") && line.contains("/invites ") {
        return Some(r#"{"code":"DisCol7"}"#.into());
    }
    if line.starts_with("DELETE /users/@me/guilds/") {
        eprintln!("mock: salir del servidor");
        return Some("{}".into());
    }
    None
}

fn mock_pins() -> String {
    json!([
        { "id": snowflake(now_ms() - 3_600_000, 1).to_string(), "channel_id": GENERAL.to_string(),
          "content": "Normas: sed amables y usad #rust para dudas de código.",
          "author": user(ANA, "ana", "Ana") },
        { "id": snowflake(now_ms() - 86_400_000, 2).to_string(), "channel_id": GENERAL.to_string(),
          "content": "", "attachments": [{"id": "1", "filename": "mapa.png"}],
          "author": user(ROCKY, "rocky", "Rocky") },
    ])
    .to_string()
}

/// A number from the environment, or `default`.
fn env_f32(name: &str, default: f32) -> f32 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn env_secs(name: &str) -> Option<Duration> {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .map(Duration::from_secs)
}

/// Discord's answer to our op 4: our VOICE_STATE_UPDATE and, when joining,
/// a VOICE_SERVER_UPDATE pointing at the fake voice server.
fn voice_answer(d: &Value) -> Vec<Value> {
    let guild = d["guild_id"].clone();
    let channel = d["channel_id"].clone();
    let mut out = vec![json!({ "t": "VOICE_STATE_UPDATE", "d": {
        "guild_id": guild, "channel_id": channel, "user_id": ME.to_string(),
        "session_id": VOICE_SESSION, "self_mute": d["self_mute"], "self_deaf": d["self_deaf"],
        "self_video": d["self_video"], "mute": false, "deaf": false
    }})];
    // Like Discord: only joining or moving brings a new voice server, not
    // muting or turning the camera on.
    static LAST: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
    let now = channel.to_string();
    let moved = std::mem::replace(&mut *LAST.lock().unwrap(), now.clone()) != now;
    if !channel.is_null() && moved {
        let mut server =
            json!({ "token": VOICE_TOKEN, "guild_id": guild, "endpoint": "mock.discord.media" });
        if guild.is_null() {
            server["channel_id"] = channel;
        }
        out.push(json!({ "t": "VOICE_SERVER_UPDATE", "d": server }));
    }
    out
}

/// GUILD_MEMBERS_CHUNK for an op 8: the profiles we know, the rest as
/// not found.
fn chunk_member(user: Value) -> Value {
    let mut m = json!({ "user": user, "roles": [], "joined_at": "2024-01-01T00:00:00Z" });
    admin::dress(&mut m);
    m
}

fn members_chunk(d: &Value) -> Value {
    // A name search (the «Nuevo mensaje directo» dialog, `@` completion):
    // people of the server whose name starts with the query.
    if let Some(query) = d["query"].as_str() {
        let query = query.to_lowercase();
        let roster = [
            user(CARLA, "carla", "Carla"),
            user(ANA, "ana", "Ana"),
            user(ROCKY, "rocky_pal", "Rocky"),
            user(CAMILA, "camila", "Camila"),
            user(CARMEN, "carmen_g", "Carmen"),
        ];
        let members: Vec<Value> = roster
            .into_iter()
            .filter(|u| {
                ["username", "global_name"].iter().any(|k| {
                    u[*k]
                        .as_str()
                        .is_some_and(|n| n.to_lowercase().starts_with(&query))
                })
            })
            .map(chunk_member)
            .collect();
        return json!({ "t": "GUILD_MEMBERS_CHUNK", "d": {
            "guild_id": d["guild_id"], "members": members,
            "chunk_index": 0, "chunk_count": 1, "nonce": d["nonce"]
        }});
    }
    let ids: Vec<u64> = d["user_ids"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|id| id.as_str()?.parse().ok())
        .collect();
    let known = |id: u64| match id {
        ME => Some(user(ME, "nico", "Nico")),
        CARLA => Some(user(CARLA, "carla", "Carla")),
        ANA => Some(user(ANA, "ana", "Ana")),
        ROCKY => Some(user(ROCKY, "rocky_pal", "Rocky")),
        _ => None,
    };
    let members: Vec<Value> = ids
        .iter()
        .filter_map(|&id| known(id))
        .map(chunk_member)
        .collect();
    let not_found: Vec<String> = ids
        .iter()
        .filter(|&&id| known(id).is_none())
        .map(u64::to_string)
        .collect();
    json!({ "t": "GUILD_MEMBERS_CHUNK", "d": {
        "guild_id": d["guild_id"], "members": members, "not_found": not_found,
        "chunk_index": 0, "chunk_count": 1, "nonce": d["nonce"]
    }})
}

/// GUILD_MEMBER_LIST_UPDATE for an op 37 that follows a channel of the
/// mock guild: two hoisted roles, people online with activities and
/// custom statuses, a bot and a long offline group.
fn member_list(d: &Value) -> Option<Value> {
    let sub = &d["subscriptions"][GUILD.to_string()];
    let ranges = sub["channels"].as_object()?.values().next()?.clone();
    let m = |id: u64, name: &str, global: &str, roles: &[&str], status: &str, acts: Value| {
        let mut u = user(id, name, global);
        if name.ends_with("bot") {
            u["bot"] = true.into();
        }
        let mut member = json!({"user": u, "roles": roles, "nick": null,
        "presence": {"status": status, "activities": acts, "user": {"id": id.to_string()},
            "client_status": match id {
                ROCKY => json!({"desktop": status, "mobile": status}),
                CARLA => json!({"mobile": status}),
                CAMILA => json!({"web": status}),
                _ => json!({"desktop": status}),
            }}});
        admin::dress(&mut member);
        json!({ "member": member })
    };
    let game = |n: &str| json!([{"type": 0, "name": n}]);
    let custom = |e: &str, t: &str| json!([{"type": 4, "name": "Custom Status", "state": t, "emoji": {"name": e, "id": null}}]);
    let mut items = vec![
        json!({"group": {"id": "700000000000000001", "count": 2}}),
        m(
            ANA,
            "ana",
            "Ana",
            &["700000000000000001"],
            "online",
            custom("🦀", "Puliendo el borrow checker"),
        ),
        m(
            ROCKY,
            "rocky_pal",
            "Rocky",
            &["700000000000000001"],
            "dnd",
            json!([mock_game()]),
        ),
        json!({"group": {"id": "700000000000000002", "count": 1}}),
        m(
            100_000_000_000_000_050,
            "discol_bot",
            "DisCol Bot",
            &["700000000000000002"],
            "online",
            json!([{"type": 3, "name": "los registros"}]),
        ),
        json!({"group": {"id": "online", "count": 4}}),
        m(
            ME,
            "nico",
            "Nico",
            &[],
            "online",
            custom("🧪", "Probando DisCol"),
        ),
        m(
            CARLA,
            "carla",
            "Carla",
            &["700000000000000003"],
            "idle",
            json!([{"type": 4, "name": "Custom Status", "state": "Tarde de música"},
                   mock_song()]),
        ),
        m(CAMILA, "camila", "Camila", &[], "online", json!([])),
        m(
            CARMEN,
            "carmen_g",
            "Carmen",
            &[],
            "idle",
            game("Rocket Science 2"),
        ),
    ];
    let offline = 30u64;
    items.push(json!({"group": {"id": "offline", "count": offline}}));
    for i in 0..offline {
        let id = 100_000_000_000_000_100 + i;
        items.push(m(
            id,
            &format!("persona{i}"),
            &format!("Persona {i}"),
            &[],
            "offline",
            json!([]),
        ));
    }
    eprintln!("mock: gateway recibe op 37 con canales {ranges}");
    Some(json!({ "t": "GUILD_MEMBER_LIST_UPDATE", "d": {
        "guild_id": GUILD.to_string(), "id": "everyone",
        "member_count": 39, "online_count": 7,
        "groups": [
            {"id": "700000000000000001", "count": 2}, {"id": "700000000000000002", "count": 1},
            {"id": "online", "count": 4}, {"id": "offline", "count": offline}
        ],
        "ops": [{"op": "SYNC", "range": [0, 99], "items": items}]
    }}))
}

/// Perfil y nota de otra persona para su ficha, con su código HTTP.
/// `DL_MOCK_PERFIL_VACIO`: uno restringido, casi todo a `null`;
/// `DL_MOCK_PERFIL_ERROR=403|404|429`: Discord no lo da.
fn other_profile(line: &str) -> Option<(&'static str, String)> {
    if line.contains(" /users/@me/notes/") {
        eprintln!("mock: nota {line}");
        let note = json!({ "note": "La conocí en la jam de Rust." });
        return Some(("200 OK", note.to_string()));
    }
    let (id, _) = line.strip_prefix("GET /users/")?.split_once("/profile")?;
    if id == ME.to_string() {
        return None;
    }
    match std::env::var("DL_MOCK_PERFIL_ERROR").as_deref() {
        Ok("403") => return Some(("403 Forbidden", "{}".into())),
        Ok("429") => return Some(("429 Too Many Requests", r#"{"retry_after":9}"#.into())),
        Ok(_) => return Some(("404 Not Found", "{}".into())),
        Err(_) => {}
    }
    let (username, name) = match id.parse() {
        Ok(ROCKY) => ("rocky_pal", "Rocky"),
        Ok(CARLA) => ("carla", "Carla"),
        Ok(CAMILA) => ("camila", "Camila"),
        Ok(CARMEN) => ("carmen_g", "Carmen"),
        _ => ("ana", "Ana"),
    };
    if std::env::var_os("DL_MOCK_PERFIL_VACIO").is_some() {
        let body = json!({
            "user": { "id": id, "username": username, "global_name": null, "avatar": null },
            "user_profile": null, "badges": null, "connected_accounts": null,
            "mutual_guilds": null, "mutual_friends": null
        });
        return Some(("200 OK", body.to_string()));
    }
    let mail = if std::env::var_os("DL_MOCK_SECRETOS").is_some() {
        " Escríbeme a ana@example.com"
    } else {
        ""
    };
    let bio = format!(
        "**Rust**, café y teclados _mecánicos_ <:gato:500000000000000001>\n> Hablo de `borrow checker`\nhttps://example.com/blog{mail}"
    );
    let in_guild = line.contains("guild_id=");
    let mut body = json!({
        "user": { "id": id, "username": username, "global_name": name, "avatar": "a_b1c2d3",
                  "avatar_decoration_data": { "asset": "a_dec0", "sku_id": "1" } },
        "user_profile": { "bio": bio, "pronouns": "ella", "banner": "a_bb01",
                          "accent_color": 0x3BA55C, "theme_colors": [0x1F3A5F, 0x4A1F5F] },
        "badges": [
            { "id": "premium", "description": "Suscrita desde 12 ene 2023", "icon": "2ba85e8026a8614b640c2837bcdfe21b" },
            { "id": "active_developer", "description": "Desarrolladora activa", "icon": "6bdc42827a38498929a4920da12695d9" }
        ],
        "connected_accounts": [
            { "type": "github", "id": "1", "name": "ana-dev", "verified": true },
            { "type": "steam", "id": "76561198000000000", "name": "Ana", "verified": true },
            { "type": "xbox", "id": "2", "name": "AnaPlays", "verified": false }
        ],
        "mutual_guilds": [
            { "id": GUILD.to_string(), "nick": "Ana la de Rust" },
            { "id": "200000000000000002", "nick": null }
        ],
        "mutual_friends": [
            { "id": CARMEN.to_string(), "username": "carmen_g", "global_name": "Carmen", "avatar": null },
            { "id": ROCKY.to_string(), "username": "rocky_pal", "global_name": "Rocky", "avatar": "b1b2c3" }
        ],
        "premium_type": 2
    });
    if in_guild {
        body["guild_member"] = json!({
            "nick": "Ana la de Rust", "joined_at": "2022-05-04T10:00:00.000000+00:00",
            "roles": ["700000000000000001", "700000000000000003"]
        });
    }
    Some(("200 OK", body.to_string()))
}

/// Discord's answer to ops 18 (create), 19 (delete) and 20 (watch) in
/// «Sala común»: STREAM_CREATE, then STREAM_SERVER_UPDATE without an
/// endpoint (moving) and with one; STREAM_DELETE for op 19.
fn stream_answer(op: &Value, d: &Value) -> Vec<Value> {
    let key = match op.as_u64() {
        Some(18) => format!("guild:{GUILD}:{VOICE}:{ME}"),
        _ => d["stream_key"].as_str().unwrap_or_default().to_owned(),
    };
    let rtc = match key.rsplit(':').next().and_then(|u| u.parse::<u64>().ok()) {
        Some(ME) => OWN_RTC,
        Some(ROCKY) => WATCH_RTC,
        // Nobody else streams here.
        _ => return Vec::new(),
    };
    if op == 19 {
        return vec![json!({ "t": "STREAM_DELETE", "d": { "stream_key": key } })];
    }
    let server = |endpoint: Value| {
        json!({ "t": "STREAM_SERVER_UPDATE", "d": {
            "stream_key": key, "token": STREAM_TOKEN, "guild_id": GUILD.to_string(), "endpoint": endpoint
        }})
    };
    vec![
        json!({ "t": "STREAM_CREATE", "d": {
            "stream_key": key, "rtc_server_id": rtc.to_string(), "rtc_channel_id": (rtc - 1).to_string(),
            "region": "mock", "viewer_ids": [], "paused": false
        }}),
        server(Value::Null),
        server("mock.discord.media".into()),
    ]
}

/// Fake gateway: HELLO, waits for IDENTIFY, READY, then typing at 5 s and a
/// new message at 7 s. Answers heartbeats and op 4 (voice).
fn fake_gateway() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            loop {
                let Ok((tcp, _)) = listener.accept().await else {
                    continue;
                };
                let Ok(mut ws) = tokio_tungstenite::accept_async(tcp).await else {
                    continue;
                };
                let mut z = Compress::new(Compression::default(), true);
                let hello = br#"{"op":10,"d":{"heartbeat_interval":41250}}"#;
                let _ = ws.send(WsMessage::binary(deflate(&mut z, hello))).await;
                let start = tokio::time::Instant::now();
                let call_at = env_secs("DL_MOCK_LLAMADA").map(|d| start + d);
                let mut call_sent = false;
                let ongoing_at = env_secs("DL_MOCK_LLAMADA_EN_CURSO").map(|d| start + d);
                let mut ongoing_sent = false;
                let mut seq = 0u64;
                let mut step = 0;
                loop {
                    let wait = match step {
                        1 => Some(start + Duration::from_secs(5)),
                        2 => Some(start + Duration::from_secs(7)),
                        3 => Some(start + Duration::from_secs(9)),
                        4 => Some(start + Duration::from_secs(10)),
                        5 => Some(start + Duration::from_millis(10_300)),
                        _ => None,
                    };
                    let ring = call_at.filter(|_| step > 0 && !call_sent);
                    let ongoing = ongoing_at.filter(|_| step > 0 && !ongoing_sent);
                    let event = tokio::select! {
                        m = ws.next() => Ev::Ws(m),
                        () = until(wait) => Ev::Step,
                        () = until(ring) => Ev::Call,
                        () = until(ongoing) => Ev::Ongoing,
                        v = media_mock::effect() => Ev::Effect(v),
                    };
                    let mut out: Vec<Value> = Vec::new();
                    match event {
                        Ev::Step => {
                            // Timer fired.
                            out.push(if step == 1 {
                                json!({ "t": "TYPING_START", "d": {
                                    "channel_id": GENERAL.to_string(), "guild_id": GUILD.to_string(),
                                    "user_id": "100000000000000002", "timestamp": 0,
                                    "member": { "nick": "Rocky", "user": user(100_000_000_000_000_002, "rocky_pal", "Rocky") }
                                }})
                            } else if step == 2 {
                                let m = message(
                                    snowflake(now_ms(), 99),
                                    user(100_000_000_000_000_002, "rocky_pal", "Rocky"),
                                    "¡Acaba de llegar este mensaje en directo! 🎉",
                                    json!({}),
                                );
                                json!({ "t": "MESSAGE_CREATE", "d": m })
                            } else if step == 3 {
                                let m = message_in(
                                    RUST,
                                    snowflake(now_ms(), 98),
                                    user(100_000_000_000_000_003, "ana", "Ana"),
                                    "<@100000000000000001> ¿puedes mirar el borrow checker de este ejemplo cuando tengas un momento?",
                                    json!({ "mentions": [ { "id": ME.to_string() } ] }),
                                );
                                json!({ "t": "MESSAGE_CREATE", "d": m })
                            } else {
                                let mut m = message_in(
                                    DM,
                                    snowflake(now_ms(), 97 - step as u64),
                                    user(100_000_000_000_000_002, "rocky_pal", "Rocky"),
                                    if step == 4 { "¿Vienes a la partida de esta noche?" } else { "Avísame cuando lo veas" },
                                    json!({}),
                                );
                                if let Value::Object(o) = &mut m {
                                    o.remove("guild_id");
                                }
                                json!({ "t": "MESSAGE_CREATE", "d": m })
                            });
                            step += 1;
                        }
                        Ev::Call => {
                            // Rocky calls us from the DM.
                            call_sent = true;
                            out.push(json!({ "t": "CALL_CREATE", "d": {
                                "channel_id": DM.to_string(), "message_id": "1", "region": "mock",
                                "ringing": [ ME.to_string() ],
                                "voice_states": [ { "user_id": ROCKY.to_string(), "channel_id": DM.to_string(), "session_id": "z" } ]
                            }}));
                        }
                        Ev::Ongoing => {
                            ongoing_sent = true;
                            out.push(json!({ "t": "CALL_CREATE", "d": {
                                "channel_id": DM.to_string(), "message_id": "2", "region": "mock",
                                "ringing": [],
                                "voice_states": [ { "user_id": ROCKY.to_string(), "channel_id": DM.to_string(), "session_id": "z" } ]
                            }}));
                        }
                        Ev::Ws(Some(Ok(WsMessage::Text(t)))) => {
                            let v: Value = serde_json::from_str(&t).unwrap_or_default();
                            if v["op"] == 2 {
                                let r = media_mock::ready(admin::ready(ready()));
                                #[cfg(feature = "mock")]
                                let r = social_mock::ready(r);
                                out.push(json!({ "t": "READY", "d": r }));
                                #[cfg(feature = "mock")]
                                out.extend(social_mock::supplemental());
                                if std::env::var_os("DL_MOCK_ESCRIBE").is_some() {
                                    out.push(json!({ "t": "TYPING_START", "d": {
                                        "channel_id": DM.to_string(), "user_id": ROCKY.to_string(), "timestamp": 0 }}));
                                }
                                step = 1;
                            } else if v["op"] == 1 {
                                let data = deflate(&mut z, br#"{"op":11}"#);
                                if ws.send(WsMessage::binary(data)).await.is_err() {
                                    break;
                                }
                            } else if v["op"] == 4 {
                                out.extend(voice_answer(&v["d"]));
                            } else if v["op"] == 18 || v["op"] == 19 || v["op"] == 20 {
                                out.extend(stream_answer(&v["op"], &v["d"]));
                            } else if v["op"] == 37 {
                                out.extend(member_list(&v["d"]));
                            } else if v["op"] == 3 {
                                eprintln!("mock: gateway recibe op 3 {}", v["d"]);
                            } else if v["op"] == 8 {
                                eprintln!("mock: gateway recibe op 8");
                                out.push(members_chunk(&v["d"]));
                            }
                        }
                        Ev::Effect(v) => out.push(v),
                        Ev::Ws(Some(Ok(_))) => {}
                        Ev::Ws(_) => break,
                    }
                    for mut frame in out {
                        seq += 1;
                        frame["op"] = 0.into();
                        frame["s"] = seq.into();
                        if let Some(t) = frame["t"].as_str() {
                            eprintln!("mock: gateway envía {t}");
                        }
                        let data = if frame["t"] == "READY" && big::guilds() > 0 {
                            big::deflate_ready(&mut z, &frame.to_string(), ME)
                        } else {
                            deflate(&mut z, frame.to_string().as_bytes())
                        };
                        if ws.send(WsMessage::binary(data)).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });
    });
    format!("ws://127.0.0.1:{port}{}", net::GATEWAY_QUERY)
}

/// Fake REST API: history (after 1.5 s), one batch of older messages, and
/// an empty success for everything else.
fn fake_http() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let older_sent = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    // `DL_MOCK_SUBIDA_LENTA=<s>`: uploads are answered that late, to see
    // the status line and send texts meanwhile.
    let slow = env_secs("DL_MOCK_SUBIDA_LENTA").unwrap_or_default();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let older_sent = std::sync::Arc::clone(&older_sent);
            // One thread per request: a slow upload never holds the rest.
            std::thread::spawn(move || {
                let mut head = Vec::new();
                let mut buf = [0u8; 4096];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match s.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => head.extend_from_slice(&buf[..n]),
                    }
                }
                let text = String::from_utf8_lossy(&head).to_ascii_lowercase();
                let line = String::from_utf8_lossy(&head)
                    .lines()
                    .next()
                    .unwrap_or("")
                    .to_owned();
                // Read the whole body (an upload is up to 10 MiB), counting it.
                let end = head
                    .windows(4)
                    .position(|w| w == b"\r\n\r\n")
                    .map_or(0, |i| i + 4);
                let length: usize = text
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .and_then(|v| v.trim().parse().ok())
                    .unwrap_or(0);
                let mut got = head.len() - end;
                // Small JSON bodies are kept (the new DM's recipient); a
                // profile change whole (its images are data URIs).
                let keep = if line.starts_with("PATCH /users/@me ")
                    || line.starts_with("PATCH /guilds/")
                {
                    2 << 20
                } else {
                    4096
                };
                let mut small = head[end..].to_vec();
                while got < length {
                    match s.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            got += n;
                            if small.len() < keep {
                                small.extend_from_slice(&buf[..n]);
                            }
                        }
                    }
                }
                if text.contains("multipart/form-data") {
                    eprintln!("mock: subida de {got} bytes");
                    std::thread::sleep(slow);
                }
                // `DL_MOCK_FALLO`: Discord refuses every text message (400).
                if std::env::var_os("DL_MOCK_FALLO").is_some()
                    && line.starts_with("POST /channels/")
                    && line.ends_with("/messages HTTP/1.1")
                {
                    let body = r#"{"message":"Cannot send messages","code":50013}"#;
                    let resp = format!(
                        "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = s.write_all(resp.as_bytes());
                    return;
                }
                // Profile and status: a banner needs Nitro, as on Discord.
                if line.starts_with("PATCH /users/@me ") {
                    eprintln!("mock: PATCH /users/@me de {got} bytes");
                    let sent: Value = serde_json::from_slice(&small).unwrap_or_default();
                    let (code, body) = if sent["banner"].is_string() {
                        (
                            "400 Bad Request",
                            json!({"message": "Cuerpo de formulario no válido", "code": 50035,
                                   "errors": {"banner": {"_errors": [{"code": "BANNER_PREMIUM_REQUIRED",
                                   "message": "Necesitas Discord Nitro para subir un banner."}]}}})
                            .to_string(),
                        )
                    } else {
                        let mut me = user(ME, "nico", "Nico");
                        if sent.get("global_name").is_some() {
                            me["global_name"] = sent["global_name"].clone();
                        }
                        if sent["avatar"].is_string() {
                            me["avatar"] = json!("a1b2c4");
                        } else if sent.get("avatar").is_some() {
                            me["avatar"] = Value::Null;
                        }
                        ("200 OK", me.to_string())
                    };
                    let resp = format!(
                        "HTTP/1.1 {code}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = s.write_all(resp.as_bytes());
                    return;
                }
                // Servidores: invitaciones que no existen o piden captcha.
                #[cfg(feature = "mock")]
                let social = social_mock::answer(&line, &small);
                #[cfg(not(feature = "mock"))]
                let social = None;
                if let Some((status, body)) = social
                    .or_else(|| mock_server_refusal(&line))
                    .or_else(|| admin::answer(&line, &small))
                    .or_else(|| other_profile(&line))
                    .or_else(|| hilos::answer(&line, &small))
                    .or_else(|| media_mock::answer(&line, &small))
                {
                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = s.write_all(resp.as_bytes());
                    return;
                }
                if line.starts_with("PATCH /users/@me/") {
                    eprintln!(
                        "mock: {} {}",
                        line.split(' ').next().unwrap_or(""),
                        String::from_utf8_lossy(&small)
                            .chars()
                            .take(200)
                            .collect::<String>()
                    );
                }
                // El servidor local hace también de traductor y de Spotify.
                if line.starts_with("GET /get?q=") {
                    eprintln!("mock: traductor recibe {line}");
                    std::thread::sleep(Duration::from_millis(700));
                }
                let body = if let Some(body) =
                    mock_roles_answer(&line, &small).or_else(|| mock_server_answer(&line, &small))
                {
                    body
                } else if line.starts_with("GET /get?q=") {
                    if std::env::var_os("DL_MOCK_TRADUCIR_FALLO").is_some() {
                        json!({"responseData": {"translatedText": ""}, "responseStatus": 429})
                            .to_string()
                    } else {
                        json!({"responseData": {"translatedText":
                            "Buenos días @…, el nuevo cliente es realmente ligero. Escribe a […] o mira […]"},
                            "responseStatus": 200}).to_string()
                    }
                } else if line.starts_with("GET /users/@me/connections/spotify/") {
                    r#"{"access_token":"falso"}"#.to_owned()
                } else if line.starts_with("GET /users/@me/connections ") {
                    if std::env::var_os("DL_MOCK_SIN_SPOTIFY").is_some() {
                        "[]".to_owned()
                    } else {
                        r#"[{"type":"spotify","id":"cuenta_falsa","revoked":false}]"#.to_owned()
                    }
                } else if line.starts_with("GET /sonando ") {
                    json!({"is_playing": true, "progress_ms": 30_000, "item": {
                        "id": "pista", "name": "Canción de prueba", "duration_ms": 200_000,
                        "artists": [{"name": "Grupo Inventado"}],
                        "album": {"name": "Disco", "images": [{"url": "https://i.scdn.co/image/ab67616d"}]}}})
                    .to_string()
                } else if line.starts_with("PATCH /users/@me/guilds/") {
                    mock_guild_settings(&line, &small)
                } else if line.starts_with("GET /channels/") && line.contains("/pins ") {
                    mock_pins()
                } else if line.starts_with(&format!("GET /users/{ME}/profile")) {
                    admin::profile(&line, mock_profile())
                } else if line.starts_with("GET /users/@me/settings-proto/1 ")
                    || line.starts_with("PATCH /users/@me/settings-proto/1 ")
                {
                    format!(r#"{{"settings":"{}"}}"#, mock_settings_proto())
                } else if line.starts_with("POST /users/@me/channels ") {
                    // A new DM: the person asked for, with a fresh id.
                    let to: u64 = serde_json::from_slice::<Value>(&small)
                        .ok()
                        .and_then(|v| v["recipients"][0].as_str()?.parse().ok())
                        .unwrap_or(CAMILA);
                    let (name, global) = match to {
                        CARMEN => ("carmen_g", "Carmen"),
                        CARLA => ("carla", "Carla"),
                        ANA => ("ana", "Ana"),
                        _ => ("camila", "Camila"),
                    };
                    json!({
                        "id": (DM + 10 + to % 10).to_string(), "type": 1,
                        "recipients": [user(to, name, global)], "last_message_id": null
                    })
                    .to_string()
                } else if line.starts_with("POST /channels/")
                    && line.ends_with("/messages HTTP/1.1")
                {
                    format!(r#"{{"id":"{}"}}"#, snowflake(now_ms(), 77))
                } else if line.starts_with("GET /channels/") && line.contains("/messages") {
                    if line.contains("before=") {
                        if older_sent.swap(true, std::sync::atomic::Ordering::Relaxed) {
                            "[]".to_owned()
                        } else {
                            history(true)
                        }
                    } else if line.contains(&format!("/channels/{GENERAL}/")) {
                        std::thread::sleep(Duration::from_millis(1500));
                        media_mock::history(history(false))
                    } else if line.contains(&format!("/channels/{RUST}/")) {
                        filler_history(RUST)
                    } else if line.contains(&format!("/channels/{MEMES}/")) {
                        filler_history(MEMES)
                    } else if let Some(t) = [THREAD, LOCKED_THREAD, ARCHIVED_THREAD, FORUM_POST]
                        .into_iter()
                        .find(|t| line.contains(&format!("/channels/{t}/")))
                    {
                        filler_history(t)
                    } else if let Some(t) = hilos::has_history(&line) {
                        filler_history(t)
                    } else {
                        "[]".to_owned()
                    }
                } else {
                    "{}".to_owned()
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes());
            });
        }
    });
    format!("http://127.0.0.1:{port}")
}

/// Fake CDN: any allow-listed image URL (rewritten by the loader to this
/// local server) gets a generated PNG. Sizes come from `size=` or
/// `width=`/`height=`; attachments without them come at 1600×900.
fn fake_cdn() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            std::thread::spawn(move || {
                let mut head = Vec::new();
                let mut buf = [0u8; 4096];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match s.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => head.extend_from_slice(&buf[..n]),
                    }
                }
                let line = String::from_utf8_lossy(&head)
                    .lines()
                    .next()
                    .unwrap_or("")
                    .to_owned();
                let path = line.split(' ').nth(1).unwrap_or("/").to_owned();
                // El cuerpo de una subida se lee entero antes de contestar.
                if line.starts_with("PUT ") {
                    let text = String::from_utf8_lossy(&head).to_ascii_lowercase();
                    let length: usize = text
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse().ok())
                        .unwrap_or(0);
                    let end = head.windows(4).position(|w| w == b"\r\n\r\n");
                    let mut got = head.len() - end.map_or(0, |i| i + 4);
                    while got < length {
                        match s.read(&mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => got += n,
                        }
                    }
                    eprintln!(
                        "mock: la subida trae {got} bytes, con token: {}",
                        text.contains("authorization")
                    );
                }
                let (kind, png) =
                    media_mock::file(&line).unwrap_or_else(|| ("image/png", fake_png(&path)));
                let mut resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    png.len()
                )
                .into_bytes();
                resp.extend_from_slice(&png);
                let _ = s.write_all(&resp);
            });
        }
    });
    format!("http://127.0.0.1:{port}")
}

fn fake_png(path: &str) -> Vec<u8> {
    let query = |k: &str| {
        path.split(['?', '&'])
            .find_map(|p| p.strip_prefix(k)?.strip_prefix('=')?.parse::<u32>().ok())
    };
    let seed = path
        .split('?')
        .next()
        .unwrap_or("")
        .bytes()
        .fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(u32::from(b)));
    let round =
        path.contains("/avatars/") || path.starts_with("/icons/") || path.starts_with("/emojis/");
    let (w, h) = match (query("size"), query("width"), query("height")) {
        (Some(n), _, _) if path.starts_with("/banners/1420070400000000000/") => (n, n * 9 / 16),
        (Some(n), _, _) => (n, n),
        (_, Some(w), Some(h)) => (w, h),
        // A Spotify cover.
        _ if path.starts_with("/image/") => (640, 640),
        _ if path.starts_with("/badge-icons/") => (64, 64),
        _ if path.contains("opengraph") => (1200, 600),
        _ => (1600, 900),
    };
    let (w, h) = (w.clamp(1, 2048), h.clamp(1, 2048));
    let hue = |k: u32| ((seed >> k) & 0x7F) as u8 + 64;
    let (r, g, b) = (hue(0), hue(7), hue(14));
    let frame = path.starts_with("/avatar-decoration-presets/");
    let pixel = |x: u32, y: u32, h: u32, turn: f32| {
        let fx = x as f32 / w as f32;
        let fy = y as f32 / h as f32;
        if frame {
            // Un aro: lo de dentro se ve.
            let d = ((fx - 0.5).powi(2) + (fy - 0.5).powi(2)).sqrt();
            let on = (0.42..0.49).contains(&d);
            return image::Rgba([255, 190, 60, if on { 255 } else { 0 }]);
        }
        if round {
            // A light disc on a solid background, like a face or a logo.
            let d = ((fx - 0.5).powi(2) + (fy - 0.42).powi(2)).sqrt();
            if d < 0.2 {
                return image::Rgba([240, 240, 245, 255]);
            }
            return image::Rgba([r, g, b, 255]);
        }
        // Sky-to-ground gradient with a sun, so pictures look like photos.
        let sun = ((fx - 0.7 + turn).powi(2) + (fy - 0.3).powi(2)).sqrt() < 0.08;
        if sun {
            return image::Rgba([255, 220, 120, 255]);
        }
        let t = fy;
        let ground = fy > 0.65 + 0.05 * (fx * 9.0).sin();
        if ground {
            image::Rgba([(r / 3), (g / 2), (b / 4), 255])
        } else {
            image::Rgba([
                (f32::from(r) * (1.0 - t) + 250.0 * t * 0.6) as u8,
                (f32::from(g) * (1.0 - t) + 180.0 * t * 0.6) as u8,
                (f32::from(b) * (1.0 - t) + 120.0 * t * 0.6) as u8,
                255,
            ])
        }
    };
    if path.split('?').next().is_some_and(|p| p.ends_with(".gif")) {
        // El sol cruza el cielo.
        let mut out = std::io::Cursor::new(Vec::new());
        let mut gif = image::codecs::gif::GifEncoder::new(&mut out);
        let h = if round { h } else { h / 2 };
        for i in 0..6u8 {
            let px = image::RgbaImage::from_fn(w, h, |x, y| pixel(x, y, h, f32::from(i) * 0.1));
            let wait = image::Delay::from_numer_denom_ms(150, 1);
            gif.encode_frame(image::Frame::from_parts(px, 0, 0, wait))
                .unwrap();
        }
        drop(gif);
        return out.into_inner();
    }
    // Row by row: a whole picture here would count as memory of the app.
    let mut rows = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut row = Vec::with_capacity(1 + 4 * w as usize);
    for y in 0..h {
        row.clear();
        row.push(0); // no filter
        for x in 0..w {
            row.extend_from_slice(&pixel(x, y, h, 0.0).0);
        }
        rows.write_all(&row).unwrap();
    }
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let header = [&w.to_be_bytes()[..], &h.to_be_bytes(), &[8, 6, 0, 0, 0]].concat();
    for (kind, data) in [
        (b"IHDR", &header),
        (b"IDAT", &rows.finish().unwrap()),
        (b"IEND", &Vec::new()),
    ] {
        out.extend((data.len() as u32).to_be_bytes());
        let mut crc = flate2::Crc::new();
        crc.update(kind);
        crc.update(data);
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        out.extend(crc.sum().to_be_bytes());
    }
    out
}

/// The fake voice servers (guild voice and the DM call) and fake devices.
#[cfg(feature = "mock")]
mod fake_voice {
    use std::time::{Duration, Instant};

    use rtrb::RingBuffer;

    use super::voice_mock::{Options, VoiceMock};
    use super::{
        ANA, DM, GUILD, ME, OWN_RTC, ROCKY, STREAM_TOKEN, VOICE, VOICE_SESSION, VOICE_TOKEN,
        WATCH_RTC,
    };
    use crate::audio::{Capture, Playback};
    use crate::voice_session::seam;

    const RATE: u32 = 48_000;
    /// The synthetic microphone: speaks 1.6 s, then 1.2 s of silence.
    const TALK: f32 = 1.6;
    const PAUSE: f32 = 1.2;

    pub fn start() {
        let dave = std::env::var("DL_MOCK_DAVE")
            .ok()
            .and_then(|v| v.parse::<u16>().ok())
            .unwrap_or(1);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let options = |server_id, channel, echo_user| Options {
                    server_id,
                    channel,
                    user_id: ME,
                    session_id: VOICE_SESSION.into(),
                    token: VOICE_TOKEN.into(),
                    heartbeat_ms: 13_750,
                    close_after_description: None,
                    dave_version: dave,
                    echo_user,
                    // DAVE v0: Rocky echoes too.
                    second_echo: (server_id == GUILD).then_some(ROCKY),
                    // Ana's camera in «Sala común».
                    cameras: server_id == GUILD,
                    pli_every: None,
                    repeat_description: false,
                };
                // A Go Live: DAVE group rtc_server_id − 1, its own token.
                let stream = |server_id, echo_user, cameras| Options {
                    token: STREAM_TOKEN.into(),
                    cameras,
                    second_echo: None,
                    ..options(server_id, server_id - 1, echo_user)
                };
                let guild = VoiceMock::bind(options(GUILD, VOICE, ANA)).await.unwrap();
                let call = VoiceMock::bind(options(DM, DM, ROCKY)).await.unwrap();
                // Rocky's screen (sent like a camera), and Ana watching ours.
                let watch = VoiceMock::bind(stream(WATCH_RTC, ROCKY, true))
                    .await
                    .unwrap();
                let own = VoiceMock::bind(stream(OWN_RTC, ANA, false)).await.unwrap();
                let _ = tx.send([guild.url(), call.url(), watch.url(), own.url()]);
                tokio::join!(guild.run(), call.run(), watch.run(), own.run());
            });
        });
        let [guild_url, call_url, watch_url, own_url] = rx.recv().unwrap();
        let speakers = std::env::var_os("DL_MOCK_ALTAVOZ").is_some();
        // `DL_MOCK_AUXILIAR_REAL`: the real `dl-video-helper.exe` (copied
        // next to this example) captures the screen; its video only goes
        // to the fake voice server in this process (127.0.0.1).
        if std::env::var_os("DL_MOCK_AUXILIAR_REAL").is_none() {
            let _ = crate::share::seam::MOCK.set(fake_helper);
        }
        // `DL_MOCK_VIDEO=1440x120`: the quality, as if picked in the dialog.
        if let Some((res, fps)) = std::env::var("DL_MOCK_VIDEO")
            .ok()
            .as_deref()
            .and_then(|v| v.split_once('x'))
        {
            use crate::video_quality::{Quality, choose};
            choose(Quality::parse(&format!("resolucion={res}\nfps={fps}")));
        }
        let _ = seam::MOCK.set(seam::Mock {
            url: Box::new(move |server| match server {
                GUILD => Some(guild_url.clone()),
                DM => Some(call_url.clone()),
                WATCH_RTC => Some(watch_url.clone()),
                OWN_RTC => Some(own_url.clone()),
                _ => None,
            }),
            capture: Some(microphone),
            playback: (!speakers).then_some(silent_speakers as fn() -> Playback),
        });
    }

    /// The screen or camera: `fake_helper.exe` (built next to this
    /// example by `cargo build --examples`) loops a recorded 720p30 clip.
    /// It never captures the real screen and opens no picker.
    fn fake_helper(
        kind: crate::share::ShareKind,
    ) -> std::io::Result<(
        crate::share::ShareManager,
        tokio::sync::mpsc::Receiver<crate::share::ShareFrame>,
    )> {
        let exe = std::env::current_exe()?.with_file_name("fake_helper.exe");
        let mut cmd = std::process::Command::new(exe);
        cmd.env("DL_FAKE_HELPER", "fixture");
        crate::share::seam::launch(cmd, kind, 2500, 30)
    }

    /// A voice-like tone (two harmonics, syllables at 4 Hz) in real time,
    /// until the session drops its end.
    fn microphone() -> Capture {
        let (mut tx, ring) = RingBuffer::new(RATE as usize / 5);
        std::thread::Builder::new()
            .name("micro-falso".into())
            .spawn(move || {
                let start = Instant::now();
                let mut i = 0u64;
                while !tx.is_abandoned() {
                    let due = (start.elapsed().as_secs_f64() * f64::from(RATE)) as u64;
                    while i < due && tx.slots() > 0 {
                        let t = i as f32 / RATE as f32;
                        let talking = t % (TALK + PAUSE) < TALK;
                        let s = if talking {
                            let syllable = 0.5 + 0.5 * (std::f32::consts::TAU * 4.0 * t).sin();
                            let f = std::f32::consts::TAU * t;
                            0.25 * syllable * ((f * 190.0).sin() + 0.5 * (f * 380.0).sin())
                        } else {
                            0.0
                        };
                        let _ = tx.push(s);
                        i += 1;
                    }
                    i = i.max(due.saturating_sub(RATE as u64));
                    std::thread::sleep(Duration::from_millis(10));
                }
            })
            .unwrap();
        Capture {
            ring,
            rate: RATE,
            channels: 1,
        }
    }

    /// Speakers that play nothing: drained in real time.
    fn silent_speakers() -> Playback {
        let (ring, mut rx) = RingBuffer::new(RATE as usize * 2 / 5);
        std::thread::Builder::new()
            .name("altavoz-falso".into())
            .spawn(move || {
                let start = Instant::now();
                let mut taken = 0u64;
                while !rx.is_abandoned() {
                    let due = (start.elapsed().as_secs_f64() * f64::from(RATE) * 2.0) as u64;
                    while taken < due && rx.pop().is_ok() {
                        taken += 1;
                    }
                    taken = taken.max(due);
                    std::thread::sleep(Duration::from_millis(10));
                }
            })
            .unwrap();
        Playback {
            ring,
            rate: RATE,
            channels: 2,
        }
    }
}

/// Two files in the temp folder, as if chosen in the picker: together
/// just under the 10 MiB limit, for the RAM gate.
#[cfg(feature = "mock")]
fn mock_files() -> Vec<std::path::PathBuf> {
    let dir = std::env::temp_dir().join("dl-mock-archivos");
    let _ = std::fs::create_dir_all(&dir);
    let big = dir.join("grabacion-de-la-quedada.mp4");
    let small = dir.join("notas.txt");
    // notas.txt is 1890 bytes.
    let big_len = 10 * 1024 * 1024 - 2048;
    let data: Vec<u8> = (0..big_len).map(|i| (i % 251) as u8).collect();
    let _ = std::fs::write(&big, data);
    let _ = std::fs::write(&small, "Notas de la quedada.\n".repeat(90));
    vec![big, small]
}

/// What `DL_MOCK_SOLTAR` drops: a generated photo and a note.
fn mock_drop() -> Vec<std::path::PathBuf> {
    let dir = std::env::temp_dir().join("dl-mock-soltar");
    let _ = std::fs::create_dir_all(&dir);
    let photo = dir.join("foto-quedada.png");
    let _ = std::fs::write(&photo, fake_png("/foto/quedada?width=640&height=420"));
    let note = dir.join("lista.txt");
    let _ = std::fs::write(&note, "Pan, queso y uvas.\n");
    vec![photo, note]
}

/// A generated picture in the temp folder, as if chosen in the picker.
fn mock_picture(banner: bool) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join("dl-mock-perfil");
    let _ = std::fs::create_dir_all(&dir);
    let (path, png) = if banner {
        (
            dir.join("banner.png"),
            fake_png("/foto/banner?width=1500&height=600"),
        )
    } else {
        (dir.join("avatar.png"), fake_png("/avatars/nuevo?size=900"))
    };
    let _ = std::fs::write(&path, png);
    path
}

/// `DL_MOCK_LARGO`, see the top of the file.
fn long_use(from: u64, steps: u64) {
    let open = move |i: u64| {
        ui::show_channel(if i == steps { GENERAL } else { big::channel(i) });
    };
    for i in 0..=steps {
        let at = Duration::from_millis(from * 1000 + i * LONG_STEP);
        slint::Timer::single_shot(at, move || open(i));
        #[cfg(feature = "mock")]
        if i % 3 == 1 {
            slint::Timer::single_shot(at + Duration::from_millis(LONG_STEP * 2 / 3), || {
                ui::text_script(ui::TextScript::ScrollUp(12));
            });
        }
    }
    // The member list stays open for half of them.
    for i in [steps / 4, steps * 3 / 4] {
        let at = Duration::from_millis(from * 1000 + i * LONG_STEP + LONG_STEP / 2);
        slint::Timer::single_shot(at, || ui::members_script(ui::MembersScript::Toggle));
    }
}

/// From one channel of `DL_MOCK_LARGO` to the next, in ms.
const LONG_STEP: u64 = 450;

fn main() -> Result<(), slint::PlatformError> {
    system::prepare_process();
    tray::install_base_panic_hook();
    // `DL_MOCK_INSTANCIA_UNICA=1` takes the app's single-instance mutex,
    // to check that a second launch shows the first one and exits.
    if std::env::var_os("DL_MOCK_INSTANCIA_UNICA").is_some() && tray::signal_running_instance() {
        eprintln!("mock: ya hay una instancia; se le pidió mostrarse");
        return Ok(());
    }
    #[cfg(feature = "mock")]
    fake_voice::start();
    let gateway_url = fake_gateway();
    let api_base = fake_http();
    let cdn_base = fake_cdn();
    translate::use_server(format!("{api_base}/get"));
    activity::use_server(format!("{api_base}/sonando"));
    let spawner: ui::Spawner = Rc::new(move |token, on_update, commands| {
        let config = net::NetConfig {
            gateway_url: gateway_url.clone(),
            api_base: api_base.clone(),
            delete_token_on_logout: false,
            save_token_on_ready: false,
            cdn_base: Some(cdn_base.clone()),
            web_identity: false,
        };
        net::spawn_with(config, token, on_update, commands)
    });
    // Ajustes de la app solo en memoria (ni ajustes.ini ni el registro).
    prefs::volatile();
    // `DL_MOCK_IDIOMA=en` o `pt`; si no, español.
    prefs::set(prefs::AppPrefs {
        language: Some(match std::env::var("DL_MOCK_IDIOMA").as_deref() {
            Ok("en") => dl_core::idioma::Idioma::En,
            Ok("pt") => dl_core::idioma::Idioma::Pt,
            _ => dl_core::idioma::Idioma::Es,
        }),
        ..prefs::get()
    });
    ui::idioma::start();
    // `DL_MOCK_ANIMAR=1`: animar aunque este Windows no se anime.
    if std::env::var_os("DL_MOCK_ANIMAR").is_some() {
        prefs::set(prefs::AppPrefs {
            always_animate: true,
            ..prefs::get()
        });
    }
    ui::install_tray();
    ui::open_app(spawner, token::Token::new("fake-token-mock"))?;
    system::start_memory_care();
    if let Ok(page) = std::env::var("DL_MOCK_AJUSTES")
        && let Ok(page) = page.parse::<i32>()
    {
        slint::Timer::single_shot(Duration::from_secs(3), move || plugins::open_page(page));
    }
    // `DL_MOCK_FONDO=agujero|nebulosa|lluvia|aurora`: fondo animado de
    // Temas; con `DL_MOCK_FONDO_SIN_FOCO=1` también anima sin el foco.
    if let Ok(key) = std::env::var("DL_MOCK_FONDO") {
        let no_focus = std::env::var_os("DL_MOCK_FONDO_SIN_FOCO").is_some();
        // Con la ventana ya en pantalla: antes no hay nada que animar.
        slint::Timer::single_shot(Duration::from_secs(1), move || {
            animated_bg::mock(&key, no_focus);
        });
    }
    if std::env::var_os("DL_MOCK_GUION").is_some() {
        for (at, ch) in [(3_000, RUST), (4_500, MEMES), (6_000, GENERAL)] {
            slint::Timer::single_shot(Duration::from_millis(at), move || ui::show_channel(ch));
        }
    }
    if let Some((from, steps)) = std::env::var("DL_MOCK_LARGO")
        .ok()
        .and_then(|v| {
            v.split_once(':')
                .map(|(a, b)| (a.parse().ok(), b.parse().ok()))
        })
        .and_then(|(a, b)| Some((a?, b?)))
    {
        long_use(from, steps);
    }
    // Scripted voice, for the checks without clicks.
    #[cfg(feature = "mock")]
    for (name, action) in [
        ("DL_MOCK_VOZ", ui::VoiceScript::Join(VOICE)),
        ("DL_MOCK_SILENCIAR", ui::VoiceScript::Mute),
        ("DL_MOCK_ENSORDECER", ui::VoiceScript::Deaf),
        ("DL_MOCK_ACEPTAR", ui::VoiceScript::Accept),
        ("DL_MOCK_COLGAR", ui::VoiceScript::HangUp),
        ("DL_MOCK_CODIGO", ui::VoiceScript::ShowPrivacy),
        ("DL_MOCK_VER_CAMARA", ui::VoiceScript::FocusCamera(ANA)),
        ("DL_MOCK_VER_DIRECTO", ui::VoiceScript::WatchStream(ROCKY)),
        ("DL_MOCK_VER_CAMARA2", ui::VoiceScript::FocusCamera(ANA)),
        ("DL_MOCK_DEJAR_DE_VER", ui::VoiceScript::StopWatching),
        ("DL_MOCK_PANTALLA", ui::VoiceScript::ToggleScreen),
        ("DL_MOCK_CAMARA", ui::VoiceScript::ToggleCamera),
        // The quality dialog with 2K60 picked, and the focused video at
        // full screen (and back).
        ("DL_MOCK_CALIDAD", ui::VoiceScript::ShareQuality(2)),
        ("DL_MOCK_COMPLETA", ui::VoiceScript::Fullscreen(true)),
        ("DL_MOCK_SALIR_COMPLETA", ui::VoiceScript::Fullscreen(false)),
        // El vídeo a su propia ventana, y de vuelta.
        ("DL_MOCK_APARTE", ui::VoiceScript::Popout(true)),
        ("DL_MOCK_APARTE_VOLVER", ui::VoiceScript::Popout(false)),
    ] {
        if let Some(at) = env_secs(name) {
            slint::Timer::single_shot(at, move || ui::voice_script(action));
        }
    }
    for (name, ch) in [
        ("DL_MOCK_HILO", THREAD),
        ("DL_MOCK_HILO_ARCHIVADO", ARCHIVED_THREAD),
    ] {
        if let Some(at) = env_secs(name) {
            slint::Timer::single_shot(at, move || ui::show_channel(ch));
        }
    }
    #[cfg(feature = "mock")]
    if let Some(at) = env_secs("DL_MOCK_ARCHIVOS") {
        slint::Timer::single_shot(at, || ui::attach_files(mock_files()));
    }
    // The real native picker, without a click (closed from outside).
    #[cfg(feature = "mock")]
    for name in ["DL_MOCK_SELECTOR", "DL_MOCK_SELECTOR2"] {
        if let Some(at) = env_secs(name) {
            slint::Timer::single_shot(at, ui::open_picker);
        }
    }
    #[cfg(feature = "mock")]
    media_mock::script();
    // Text features, scripted: `DL_MOCK_FALLO` (a text Discord refuses),
    // `DL_MOCK_EMOJIS` (the editor's picker), `DL_MOCK_REACCIONAR` (the
    // picker on the newest message), `DL_MOCK_SUGERIR` / `_CANAL` / `_EMOJI`
    // (autocompletion) and `DL_MOCK_ELEGIR` (takes the first suggestion).
    #[cfg(feature = "mock")]
    for (name, action) in [
        ("DL_MOCK_EMOJIS", ui::TextScript::EmojiPicker),
        ("DL_MOCK_REACCIONAR", ui::TextScript::ReactPicker),
        ("DL_MOCK_SUGERIR", ui::TextScript::Type("Hola @ro")),
        ("DL_MOCK_SUGERIR_CANAL", ui::TextScript::Type("Pasad por #")),
        (
            "DL_MOCK_SUGERIR_EMOJI",
            ui::TextScript::Type("Qué bien :fue"),
        ),
        ("DL_MOCK_ELEGIR", ui::TextScript::AcceptSuggestion),
        ("DL_MOCK_PERSONAS", ui::TextScript::People("ca")),
        ("DL_MOCK_ELEGIR_PERSONA", ui::TextScript::PickPerson),
        ("DL_MOCK_ARRIBA", ui::TextScript::ScrollUp(60)),
        ("DL_MOCK_ARRIBA2", ui::TextScript::ScrollUp(60)),
    ] {
        if let Some(at) = env_secs(name) {
            slint::Timer::single_shot(at, move || ui::text_script(action));
        }
    }
    #[cfg(feature = "mock")]
    if let Some(at) = env_secs("DL_MOCK_FALLO") {
        slint::Timer::single_shot(at, || ui::send_text("Este mensaje no llegó a salir"));
    }
    #[cfg(feature = "mock")]
    if let Some(at) = env_secs("DL_MOCK_TEXTO") {
        slint::Timer::single_shot(at, || ui::send_text("Escrito mientras sube"));
    }
    #[cfg(feature = "mock")]
    if let Some(at) = env_secs("DL_MOCK_ENVIAR") {
        slint::Timer::single_shot(at, ui::send_draft);
    }
    // «Mi perfil» and the status menu, scripted: `DL_MOCK_PERFIL` opens
    // the editor, `DL_MOCK_ESTADO` the status menu, `DL_MOCK_PERFIL_AVATAR`
    // / `DL_MOCK_PERFIL_BANNER` choose a generated picture (as if picked),
    // `DL_MOCK_PERFIL_COLOR` sets a profile theme and `DL_MOCK_PERFIL_GUARDAR`
    // saves (the fake API refuses the banner without Nitro).
    for (name, action) in [
        ("DL_MOCK_PERFIL", ui::ProfileScript::Open),
        ("DL_MOCK_ESTADO", ui::ProfileScript::StatusMenu),
        ("DL_MOCK_PERFIL_AVATAR", ui::ProfileScript::Picture(false)),
        ("DL_MOCK_PERFIL_BANNER", ui::ProfileScript::Picture(true)),
        ("DL_MOCK_PERFIL_COLOR", ui::ProfileScript::Theme),
        ("DL_MOCK_PERFIL_GUARDAR", ui::ProfileScript::Save),
        ("DL_MOCK_NO_MOLESTAR", ui::ProfileScript::Status("dnd")),
    ] {
        if let Some(at) = env_secs(name) {
            slint::Timer::single_shot(at, move || ui::profile_script(action, mock_picture));
        }
    }
    // Buscador rápido (Ctrl+K): `DL_MOCK_BUSCAR` lo abre sin texto
    // (recientes) y `DL_MOCK_BUSCAR_TEXTO` con «ge» escrito.
    for (name, text) in [("DL_MOCK_BUSCAR", ""), ("DL_MOCK_BUSCAR_TEXTO", "ge")] {
        if let Some(at) = env_secs(name) {
            slint::Timer::single_shot(at, move || ui::quick_script(text));
        }
    }
    // Member list: `DL_MOCK_MIEMBROS` opens the panel, `DL_MOCK_TARJETA`
    // the card of its first member.
    for (name, action) in [
        ("DL_MOCK_MIEMBROS", ui::MembersScript::Toggle),
        ("DL_MOCK_TARJETA", ui::MembersScript::Card(1)),
    ] {
        if let Some(at) = env_secs(name) {
            slint::Timer::single_shot(at, move || ui::members_script(action));
        }
    }
    // Menú del clic derecho, ajustes de la app y fijados, sin clics:
    // `DL_MOCK_MENU_SERVIDOR`, `DL_MOCK_MENU_CANAL`, `DL_MOCK_SILENCIO`
    // (silencia #rust 1 h), `DL_MOCK_AJUSTES`, `DL_MOCK_FIJADOS` y
    // `DL_MOCK_ZOOM` (Ctrl + dos veces).
    for (name, action) in [
        (
            "DL_MOCK_MENU_SERVIDOR",
            ui::AppScript::ServerMenu(GUILD, 60.0, 90.0),
        ),
        (
            "DL_MOCK_MENU_CANAL",
            ui::AppScript::ChannelMenu(RUST, 200.0, 120.0),
        ),
        ("DL_MOCK_SILENCIO", ui::AppScript::MuteChannel(RUST, 1)),
        ("DL_MOCK_AJUSTES", ui::AppScript::Settings),
        ("DL_MOCK_FIJADOS", ui::AppScript::Pins),
        ("DL_MOCK_ZOOM", ui::AppScript::Zoom(1)),
        ("DL_MOCK_ZOOM2", ui::AppScript::Zoom(1)),
        // «Mensajes compactos» encendido (y apagado con `_2`).
        ("DL_MOCK_COMPACTO", ui::AppScript::Toggle("compact")),
        ("DL_MOCK_COMPACTO2", ui::AppScript::Toggle("compact")),
    ] {
        if let Some(at) = env_secs(name) {
            slint::Timer::single_shot(at, move || ui::app_script(action));
        }
    }
    // Servidores («+» del carril y menú), sin clics: `DL_MOCK_ANADIR`
    // («Añade un servidor»), `DL_MOCK_CREAR_SERVIDOR` (crear),
    // `DL_MOCK_CREAR_ENVIAR` (lo crea), `DL_MOCK_UNIRSE` (vista previa de
    // discord.gg/rust-es), `DL_MOCK_UNIRSE_CAPTCHA` (una que pide captcha),
    // `DL_MOCK_UNIRSE_ENTRAR` (pulsa «Unirse»), `DL_MOCK_CREAR_CANAL`,
    // `DL_MOCK_CREAR_CATEGORIA`, `DL_MOCK_CANAL_CATEGORIA` (en «Charla»),
    // `DL_MOCK_EDITAR_SERVIDOR`, `DL_MOCK_INVITAR`, `DL_MOCK_SALIR_SERVIDOR`
    // (de «Juegos de Mesa») y `DL_MOCK_ENVIAR_SERVIDOR` (envía la página);
    // `DL_MOCK_SERVIDOR_CERRAR` cierra el diálogo.
    for (name, action) in [
        ("DL_MOCK_ANADIR", ui::ServersScript::Open(1)),
        ("DL_MOCK_CREAR_SERVIDOR", ui::ServersScript::Open(2)),
        ("DL_MOCK_CREAR_ENVIAR", ui::ServersScript::Create),
        (
            "DL_MOCK_UNIRSE",
            ui::ServersScript::Invite("https://discord.gg/rust-es"),
        ),
        (
            "DL_MOCK_UNIRSE_CAPTCHA",
            ui::ServersScript::Invite("discord.gg/captcha"),
        ),
        ("DL_MOCK_UNIRSE_ENTRAR", ui::ServersScript::Join),
        ("DL_MOCK_SERVIDOR_CERRAR", ui::ServersScript::Close),
        ("DL_MOCK_CREAR_CANAL", ui::ServersScript::Menu(GUILD, 20)),
        (
            "DL_MOCK_CREAR_CATEGORIA",
            ui::ServersScript::Menu(GUILD, 22),
        ),
        (
            "DL_MOCK_CANAL_CATEGORIA",
            ui::ServersScript::CategoryMenu(GUILD, 300_000_000_000_000_010, 20),
        ),
        (
            "DL_MOCK_EDITAR_SERVIDOR",
            ui::ServersScript::Menu(GUILD, 23),
        ),
        ("DL_MOCK_INVITAR", ui::ServersScript::Menu(GUILD, 24)),
        (
            "DL_MOCK_SALIR_SERVIDOR",
            ui::ServersScript::Menu(200_000_000_000_000_002, 25),
        ),
        (
            "DL_MOCK_ENVIAR_SERVIDOR",
            ui::ServersScript::Submit("Sala de pruebas"),
        ),
    ] {
        if let Some(at) = env_secs(name) {
            slint::Timer::single_shot(at, move || ui::servers_script(action.clone()));
        }
    }
    // Moderación: `DL_MOCK_MENU_PERSONA` (menú de Carla), `DL_MOCK_EXPULSAR`,
    // `DL_MOCK_BANEAR`, `DL_MOCK_AISLAR`, `DL_MOCK_ROLES_DE` (sus roles),
    // `DL_MOCK_MOTIVO` (rellena motivo y opción) y `DL_MOCK_MODERAR_OK`.
    for (name, script) in [
        (
            "DL_MOCK_MENU_PERSONA",
            ui::ModScript::Menu(CARLA, "Carla", 860.0, 330.0),
        ),
        (
            "DL_MOCK_MENU_ANA",
            ui::ModScript::Menu(ANA, "Ana", 860.0, 150.0),
        ),
        ("DL_MOCK_EXPULSAR", ui::ModScript::Action("kick", "")),
        ("DL_MOCK_BANEAR", ui::ModScript::Action("ban", "")),
        ("DL_MOCK_AISLAR", ui::ModScript::Action("timeout", "")),
        ("DL_MOCK_ROLES_DE", ui::ModScript::Action("roles", "")),
        (
            "DL_MOCK_DAR_ROL",
            ui::ModScript::Action("role", "700000000000000001"),
        ),
        (
            "DL_MOCK_MOTIVO",
            ui::ModScript::Fill("Spam en varios canales", 2),
        ),
        ("DL_MOCK_MODERAR_OK", ui::ModScript::Action("confirm", "")),
        ("DL_MOCK_MODERAR_CERRAR", ui::ModScript::Action("close", "")),
    ] {
        if let Some(at) = env_secs(name) {
            slint::Timer::single_shot(at, move || ui::mod_script(script));
        }
    }
    // Roles: `DL_MOCK_ROLES` abre el editor, `DL_MOCK_PERMISOS_CANAL` el de
    // #general; `DL_MOCK_ROL_*` elige, edita, guarda, crea, mueve y borra.
    for (name, script) in [
        ("DL_MOCK_ROLES", ui::RolesScript::Server(GUILD)),
        (
            "DL_MOCK_PERMISOS_CANAL",
            ui::RolesScript::Channel(GUILD, GENERAL),
        ),
        ("DL_MOCK_ROL_PERMISOS", ui::RolesScript::Tab(1)),
        (
            "DL_MOCK_ROL_ARTISTAS",
            ui::RolesScript::Action("select", "700000000000000003"),
        ),
        (
            "DL_MOCK_ROL_ARRIBA",
            ui::RolesScript::Action("select", "700000000000000005"),
        ),
        (
            "DL_MOCK_ROL_TODOS",
            ui::RolesScript::Action("select", "200000000000000001"),
        ),
        (
            "DL_MOCK_ROL_ANA",
            ui::RolesScript::Action("select", "100000000000000003"),
        ),
        (
            "DL_MOCK_ROL_EDITAR",
            ui::RolesScript::Fill("Ilustradores", "#1abc9c"),
        ),
        ("DL_MOCK_ROL_BIT", ui::RolesScript::Action("perm", "1:1")),
        (
            "DL_MOCK_ROL_DENEGAR",
            ui::RolesScript::Action("perm", "10:2"),
        ),
        ("DL_MOCK_ROL_GUARDAR", ui::RolesScript::Action("save", "")),
        ("DL_MOCK_ROL_CREAR", ui::RolesScript::Action("create", "")),
        ("DL_MOCK_ROL_SUBIR", ui::RolesScript::Action("up", "")),
        ("DL_MOCK_ROL_ANADIR", ui::RolesScript::Action("pick", "")),
        (
            "DL_MOCK_ROL_PREGUNTAR",
            ui::RolesScript::Action("ask-delete", ""),
        ),
        ("DL_MOCK_ROL_BORRAR", ui::RolesScript::Action("delete", "")),
        ("DL_MOCK_ROL_CERRAR", ui::RolesScript::Action("close", "")),
    ] {
        if let Some(at) = env_secs(name) {
            slint::Timer::single_shot(at, move || ui::roles_script(script));
        }
    }
    admin::script();
    #[cfg(feature = "mock")]
    social_mock::script();
    hilos::script();
    // `DL_MOCK_MEDIDA=1920x1000`: tamaño lógico de la ventana.
    if let Some((w, h)) = std::env::var("DL_MOCK_MEDIDA")
        .ok()
        .and_then(|v| v.split_once('x').map(|(w, h)| (w.parse(), h.parse())))
        && let (Ok(w), Ok(h)) = (w, h)
    {
        slint::Timer::single_shot(Duration::from_secs(1), move || ui::size_script(w, h));
    }
    // Call screen: `DL_MOCK_PLEGAR` folds it, `DL_MOCK_DESPLEGAR` unfolds it.
    for (name, folded) in [("DL_MOCK_PLEGAR", true), ("DL_MOCK_DESPLEGAR", false)] {
        if let Some(at) = env_secs(name) {
            slint::Timer::single_shot(at, move || ui::call_script(folded));
        }
    }
    // Editor: `DL_MOCK_PEGAR` (Ctrl+V con lo que haya en el portapapeles),
    // `DL_MOCK_SOLTAR` (arrastra una foto y una nota y las suelta),
    // `DL_MOCK_EDITAR_ULTIMO` (↑ con el editor vacío), `DL_MOCK_BUSCAR_CANAL`
    // (Ctrl+F con «memoria») y `DL_MOCK_BUSCAR_SUBIR` (Intro en la barra).
    #[cfg(feature = "mock")]
    for (name, action) in [
        ("DL_MOCK_PEGAR", ui::EditorScript::Paste),
        ("DL_MOCK_SOLTAR", ui::EditorScript::Drop),
        ("DL_MOCK_EDITAR_ULTIMO", ui::EditorScript::EditLast),
        ("DL_MOCK_BUSCAR_CANAL", ui::EditorScript::Find("memoria")),
        ("DL_MOCK_BUSCAR_SUBIR", ui::EditorScript::FindStep(1)),
        // ↓ desde la más reciente: vuelve a la más antigua (salto largo).
        ("DL_MOCK_BUSCAR_BAJAR", ui::EditorScript::FindStep(-1)),
    ] {
        if let Some(at) = env_secs(name) {
            slint::Timer::single_shot(at, move || ui::editor_script(action, mock_drop));
        }
    }
    // `DL_MOCK_A="3|privacy|blur|1|;5|page||2|"`: segundo, módulo, qué,
    // número y con qué.
    #[cfg(feature = "mock")]
    for step in std::env::var("DL_MOCK_A").unwrap_or_default().split(';') {
        let p: Vec<String> = step.splitn(5, '|').map(str::to_owned).collect();
        let [at, module, what, n, arg] = p.as_slice() else {
            continue;
        };
        let Ok(at) = at.parse::<f32>() else { continue };
        let n = n.parse::<i32>().unwrap_or(0);
        let (module, what, arg) = (module.clone(), what.clone(), arg.clone());
        slint::Timer::single_shot(Duration::from_secs_f32(at), move || match module.as_str() {
            "privacy" => ui::privacy_script(&what, &arg, n),
            "sounds" => ui::sounds_script(&what, &arg, n),
            "modes" => ui::modes_script(&what, n, arg.parse().unwrap_or(0)),
            "spell" => ui::spell_script(
                (what == "text").then_some(arg.as_str()),
                n.unsigned_abs() as usize,
            ),
            "page" => ui::settings_script(n),
            "scroll" => ui::text_script(ui::TextScript::ScrollUp(n as _)),
            "channel" => ui::show_channel(arg.parse().unwrap_or(GENERAL)),
            _ => {}
        });
    }
    #[cfg(feature = "mock")]
    if let Some(at) = env_secs("DL_MOCK_CLIP") {
        slint::Timer::single_shot(at, ui::clip_script);
    }
    // Visor de imágenes: `DL_MOCK_IMAGEN` abre ampliada la última imagen.
    if let Some(at) = env_secs("DL_MOCK_IMAGEN") {
        slint::Timer::single_shot(at, ui::lightbox_script);
    }
    // Mensajes, con gestos dentro de la propia ventana: `DL_MOCK_SALTAR`
    // pulsa «Saltar a no leídos», `DL_MOCK_MENU` abre el menú contextual
    // de un mensaje, `DL_MOCK_HORA` pasa el ratón por una hora y
    // `DL_MOCK_ESC` pulsa Esc (cierra el visor). Posiciones en la ventana
    // de 1100×700 de la app falsa.
    #[cfg(feature = "mock")]
    for (name, action) in [
        ("DL_MOCK_SALTAR", ui::MsgsScript::Click(714.0, 70.0)),
        (
            "DL_MOCK_MENU",
            ui::MsgsScript::Menu(
                env_f32("DL_MOCK_MENU_X", 620.0),
                env_f32("DL_MOCK_MENU_Y", 300.0),
            ),
        ),
        // Clic derecho en Carla, bajo el canal de voz.
        ("DL_MOCK_MENU_VOZ", ui::MsgsScript::Menu(142.0, 603.0)),
        (
            "DL_MOCK_HORA",
            ui::MsgsScript::Hover(
                env_f32("DL_MOCK_HORA_X", 440.0),
                env_f32("DL_MOCK_HORA_Y", 277.0),
            ),
        ),
        ("DL_MOCK_ESC", ui::MsgsScript::Escape),
    ] {
        if let Some(at) = env_secs(name) {
            slint::Timer::single_shot(at, move || ui::msgs_script(action));
        }
    }
    // Pulsaciones sueltas dentro de la propia ventana:
    // `DL_MOCK_PULSAR=<s>:<x>:<y>:<i|d>;…` (botón izquierdo o derecho).
    #[cfg(feature = "mock")]
    for click in std::env::var("DL_MOCK_PULSAR")
        .unwrap_or_default()
        .split(';')
    {
        let parts: Vec<&str> = click.split(':').collect();
        let [at, x, y, button] = parts[..] else {
            continue;
        };
        if let (Ok(at), Ok(x), Ok(y)) = (at.parse(), x.parse(), y.parse()) {
            let action = if button == "d" {
                ui::MsgsScript::Menu(x, y)
            } else {
                ui::MsgsScript::Click(x, y)
            };
            slint::Timer::single_shot(Duration::from_secs(at), move || ui::msgs_script(action));
        }
    }
    // Traductor, actividad, monitor y modo streamer (ver arriba).
    if std::env::var_os("DL_MOCK_JUEGO").is_some()
        && let Some(exe) = std::env::current_exe()
            .ok()
            .and_then(|p| Some(p.file_name()?.to_str()?.to_owned()))
    {
        let _ = extras::update(|e| e.add_game(&format!("{exe}=Juego de prueba")));
    }
    #[cfg(feature = "mock")]
    if let Ok(list) = std::env::var("DL_MOCK_EXTRAS") {
        slint::Timer::single_shot(Duration::from_secs(1), move || {
            for key in [
                "streamer",
                "streamer-auto",
                "monitor",
                "game",
                "spotify",
                "consent",
            ] {
                if list.split(',').any(|k| k == key) {
                    ui::extras_script(ui::ExtrasScript::Toggle(key));
                }
            }
        });
    }
    #[cfg(feature = "mock")]
    for (name, action) in [
        ("DL_MOCK_TRADUCIR", ui::ExtrasScript::Translate(0)),
        ("DL_MOCK_TRADUCIR_SI", ui::ExtrasScript::Answer(true)),
        ("DL_MOCK_FOCO", ui::ExtrasScript::Focus),
    ] {
        if let Some(at) = env_secs(name) {
            slint::Timer::single_shot(at, move || ui::extras_script(action));
        }
    }
    // Ficha de Ana: `DL_MOCK_FICHA` (la completa con `_ENTERA`),
    // `DL_MOCK_FICHA_DI` (mensaje rápido), `_NOTA` y `_CERRAR`.
    #[cfg(feature = "mock")]
    for (name, action) in [
        ("DL_MOCK_FICHA", ui::CardScript::Show(ANA, 420.0, 120.0)),
        ("DL_MOCK_FICHA_ENTERA", ui::CardScript::Full),
        (
            "DL_MOCK_FICHA_DI",
            ui::CardScript::Say("¡Hola desde la ficha!"),
        ),
        ("DL_MOCK_FICHA_NOTA", ui::CardScript::Note("Nota nueva")),
        ("DL_MOCK_FICHA_CERRAR", ui::CardScript::Close),
    ] {
        if let Some(at) = env_secs(name) {
            slint::Timer::single_shot(at, move || ui::card_script(action));
        }
    }
    // `DL_MOCK_INVITA_PULSAR=<s>:<código>`: el botón de esa tarjeta.
    #[cfg(feature = "mock")]
    if let Some((at, code)) = std::env::var("DL_MOCK_INVITA_PULSAR")
        .ok()
        .and_then(|v| v.split_once(':').map(|(a, c)| (a.to_owned(), c.to_owned())))
        && let Ok(at) = at.parse()
    {
        slint::Timer::single_shot(Duration::from_secs(at), move || ui::invite_script(&code));
    }
    #[cfg(feature = "mock")]
    if let Some(at) = env_secs("DL_MOCK_MI_FICHA") {
        slint::Timer::single_shot(at, || ui::rich_script(ui::RichScript::Me));
    }
    #[cfg(feature = "mock")]
    if let Some(at) = env_secs("DL_MOCK_CLIC") {
        let (x, y) = (
            env_f32("DL_MOCK_CLIC_X", 0.0),
            env_f32("DL_MOCK_CLIC_Y", 0.0),
        );
        slint::Timer::single_shot(at, move || ui::msgs_script(ui::MsgsScript::Click(x, y)));
    }
    #[cfg(feature = "mock")]
    for click in std::env::var("DL_MOCK_CLICS")
        .unwrap_or_default()
        .split(';')
    {
        let parsed = click.split_once(':').and_then(|(at, p)| {
            let (x, y) = p.split_once(',')?;
            let at = Duration::try_from_secs_f32(at.parse().ok()?).ok()?;
            Some((at, x.parse().ok()?, y.parse().ok()?))
        });
        if let Some((at, x, y)) = parsed {
            slint::Timer::single_shot(at, move || ui::msgs_script(ui::MsgsScript::Click(x, y)));
        }
    }
    #[cfg(feature = "mock")]
    for step in std::env::var("DL_MOCK_PANELES")
        .unwrap_or_default()
        .split(';')
    {
        use ui::PaneScript as P;
        let Some((at, what)) = step.split_once(':') else {
            continue;
        };
        let (what, arg) = what.split_once('=').unwrap_or((what, ""));
        let pair = arg.split_once(',').and_then(|(a, b)| {
            let (a, b): (f32, f32) = (a.parse().ok()?, b.parse().ok()?);
            Some((a, b))
        });
        let side = arg.parse().unwrap_or(0);
        let action = match (what, pair) {
            ("lado-rust", _) => P::Aside(RUST),
            ("lado-memes", _) => P::Aside(MEMES),
            ("lado-md", _) => P::Aside(DM),
            ("lado-hilo", _) => P::Aside(THREAD),
            ("activo", _) => P::Activate(side),
            ("cerrar", _) => P::Close(side),
            ("invertir", _) => P::Flip,
            ("esconder", _) => P::AutoHide,
            ("raton", Some((x, y))) => P::Pointer(x, y),
            ("pulsar", Some((x, y))) => P::Press(x, y),
            ("anchos", Some((a, b))) => P::Widths(a, b),
            ("tam", Some((w, h))) => P::Size(w, h),
            ("recordar", _) => P::Remembered(RUST, MEMES),
            _ => continue,
        };
        if let Some(at) = at
            .parse()
            .ok()
            .and_then(|s| Duration::try_from_secs_f32(s).ok())
        {
            slint::Timer::single_shot(at, move || ui::pane_script(action));
        }
    }
    if let Some(at) = env_secs("DL_MOCK_MD") {
        slint::Timer::single_shot(at, || ui::show_channel(DM));
    }
    if let Some(at) = env_secs("DL_MOCK_OCULTAR") {
        slint::Timer::single_shot(at, ui::hide_main);
    }
    if let Some(at) = env_secs("DL_MOCK_MOSTRAR") {
        slint::Timer::single_shot(at, ui::show_main);
    }
    slint::run_event_loop_until_quit()
}
