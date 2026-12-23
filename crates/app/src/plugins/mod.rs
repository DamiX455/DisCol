//! Extensiones locales. La UI conserva la configuración; el hilo de red
//! solo necesita la política de respuesta y el prefijo de los adjuntos.
mod appearance;
pub(crate) use appearance::login_theme;
mod config;
mod panel;
pub(crate) mod ports;
mod registry;
mod store;
pub(crate) use store::phishing_domains;
mod themes;
pub(crate) use ports::{decorate, hide_message, relationships, server_title, unknown_user};
pub(crate) use themes::inherit;

use config::{Config, Hook};
use dl_core::{model::Message, rest, store::Store};
use registry::{Paint, Plugin, find};
use std::cell::RefCell;
use std::sync::Mutex;

pub use panel::connect;

thread_local! {
    static CONFIG: RefCell<Config> = RefCell::default();
}
static EMAIL: Mutex<String> = Mutex::new(String::new());
static NETWORK: Mutex<Policy> = Mutex::new(Policy {
    quiet: false,
    quiet_files: false,
    prefix: None,
});

#[derive(Default)]
struct Policy {
    quiet: bool,
    quiet_files: bool,
    prefix: Option<String>,
}

fn activate(config: Config) {
    let quiet = config.enabled("NoReplyMention");
    let policy = Policy {
        quiet,
        quiet_files: quiet && config.flag(find("NoReplyMention").unwrap(), "files"),
        prefix: config.enabled("AnonymiseFileNames").then(|| {
            config
                .text(find("AnonymiseFileNames").unwrap(), "prefix")
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                .take(32)
                .collect()
        }),
    };
    *NETWORK.lock().unwrap() = policy;
    CONFIG.replace(config);
}

/// Los colores puestos (el tema guardado).
pub fn css() -> String {
    CONFIG.with_borrow(|c| c.css.clone())
}
/// Unos colores tal como quedarían guardados.
pub fn normal_css(css: &str) -> String {
    themes::normalize(css).unwrap_or_default()
}
pub fn no_trim() -> bool {
    CONFIG.with_borrow(|c| c.no_trim)
}
pub fn enabled(name: &str) -> bool {
    CONFIG.with_borrow(|c| c.enabled(name))
}

pub fn silent(channel: u64) -> bool {
    CONFIG.with_borrow(|c| {
        c.enabled("SilentTyping") && find("SilentTyping").unwrap().suppress_typing(c, channel)
    })
}

pub fn before_send(
    input: &str,
    store: &Store,
    channel: u64,
    now: u64,
) -> config::Result<Option<String>> {
    CONFIG.with_borrow(|c| {
        let mut output = None;
        for m in &c.installed {
            if c.enabled(&m.name)
                && let Hook::Command { command, response } = &m.hooks[0]
                && command == input
            {
                output = Some(response.clone());
                break;
            }
        }
        let local = |id| {
            store
                .channel_ref(channel)
                .and_then(|ch| ch.guild)
                .is_some_and(|g| store.guild_emojis(g).iter().any(|e| e.id == id))
        };
        for name in [
            "CustomCommands",
            "SendTimestamps",
            "TextReplace",
            "ClearURLs",
            "FakeNitro",
        ] {
            if c.enabled(name) {
                let text = output.get_or_insert_with(|| input.to_owned());
                find(name)
                    .unwrap()
                    .before_send(c, text, &local, now / 1000)?;
            }
        }
        Ok(output)
    })
}

/// `reply`: el mensaje respondido y el nombre con que se ve su autor.
pub fn paint(
    row: &mut crate::ui::RowData,
    m: &Message,
    reply: Option<(&Message, &str)>,
    now: u64,
    offset: i32,
) {
    CONFIG.with_borrow(|c| {
        if c.plugins.is_empty() {
            return;
        }
        let ctx = Paint {
            message: m,
            reply,
            now,
            offset,
        };
        for name in [
            "ShowMeYourName",
            "ReplyTimestamp",
            "ImageFilename",
            "Unindent",
        ] {
            if c.enabled(name) {
                find(name).unwrap().paint(c, &ctx, row);
            }
        }
        for ext in &c.installed {
            if c.enabled(&ext.name)
                && let Hook::Row { contains, label } = &ext.hooks[0]
                && m.content.contains(contains.as_str())
            {
                row.author.push_str(" · ");
                row.author.push_str(label);
            }
        }
    })
}

pub fn author_color(row: &crate::ui::RowData) -> slint::Color {
    CONFIG.with_borrow(|c| {
        if !c.enabled("IrcColors")
            || (row.mine && !c.flag(find("IrcColors").unwrap(), "includeSelf"))
        {
            return slint::Color::default();
        }
        let hue = (row.author_id.wrapping_mul(0x9e3779b97f4a7c15) >> 32) % 360;
        slint::Color::from_hsva(hue as f32, 0.48, 0.97, 1.)
    })
}

pub fn mask_email(email: Option<&str>) {
    *EMAIL.lock().unwrap() = email
        .and_then(|s| s.split_once('@'))
        .and_then(|(user, domain)| {
            let first = user.chars().next().filter(|c| c.is_alphanumeric())?;
            let domain = domain.chars().next().filter(|c| c.is_alphanumeric())?;
            Some(format!("{first}•••@{domain}•••"))
        })
        .unwrap_or_else(|| t!("No disponible").into());
}

pub fn account(w: &crate::AppWindow, username: &str) {
    use slint::ComponentHandle;
    let panel = w.global::<crate::Settings>();
    let email = EMAIL.lock().unwrap();
    panel.set_email(dl_core::idioma::otra_vez(&email).unwrap_or(&email).into());
    panel.set_username(username.into());
}

// Se modifica solo el JSON construido localmente, antes de las cabeceras HTTP.
const QUIET: &str =
    r#""allowed_mentions":{"parse":["users","roles","everyone"],"replied_user":false},"#;
pub fn reply(mut req: rest::Request, id: Option<u64>) -> rest::Request {
    if id.is_some()
        && NETWORK.lock().unwrap().quiet
        && let Some(s) = req.body.as_mut()
        && s.starts_with('{')
    {
        s.insert_str(1, QUIET);
    }
    req
}

pub fn file_reply(mut req: rest::MultipartRequest, id: Option<u64>) -> rest::MultipartRequest {
    if id.is_some()
        && NETWORK.lock().unwrap().quiet_files
        && let Some(pos) = req.body.windows(5).position(|s| s == b"\r\n\r\n{")
    {
        req.body.splice(pos + 5..pos + 5, QUIET.bytes());
    }
    req
}

/// [`file_reply`] de un mensaje cuyos archivos ya se subieron.
pub fn uploaded_reply(mut req: rest::Request, id: Option<u64>) -> rest::Request {
    if id.is_some()
        && NETWORK.lock().unwrap().quiet_files
        && let Some(s) = req.body.as_mut()
        && s.starts_with('{')
    {
        s.insert_str(1, QUIET);
    }
    req
}

pub fn filenames<T>(files: &mut [(String, T)]) {
    let policy = NETWORK.lock().unwrap();
    if let Some(prefix) = &policy.prefix {
        for (i, (name, _)) in files.iter_mut().enumerate() {
            let ext = name
                .rsplit_once('.')
                .map(|(_, s)| s)
                .filter(|s| {
                    !s.is_empty() && s.len() <= 10 && s.bytes().all(|b| b.is_ascii_alphanumeric())
                })
                .unwrap_or("bin");
            *name = format!("{prefix}_{}.{ext}", i + 1);
        }
    }
}

#[allow(dead_code)] // Solo el guion local de app_mock.
pub fn open_page(page: i32) {
    crate::ui::settings_script(page);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paints_without_changing_cached_messages() {
        let mut store = Store::new();
        store.open_channel(5);
        let messages=dl_core::store::parse_messages(br#"[
            {"id":"10","channel_id":"5","author":{"id":"2","username":"ana","global_name":"Ana"},"content":"Rust"},
            {"id":"11","channel_id":"5","author":{"id":"2","username":"ana"},"content":"OK","message_reference":{"message_id":"10"}}
        ]"#,1).unwrap();
        store.insert_history(5, messages);
        let mut cfg = Config::default();
        cfg.install(
            serde_json::from_str(include_str!("../../../../plugins-ejemplo/rust.json")).unwrap(),
        )
        .unwrap();
        for name in [
            "ShowMeYourName",
            "ReplyTimestamp",
            "IrcColors",
            "MarcarRust",
        ] {
            cfg.plugins.entry(name.into()).or_default().enabled = true;
        }
        CONFIG.replace(cfg);
        let rows = crate::ui::build_rows(&store, 5, &[], &[], crate::ui::snowflake_ms(10), 0, 1.);
        assert_eq!(rows[0].author, "@ana (Ana) · Rust");
        assert_ne!(author_color(&rows[0]).alpha(), 0);
        assert!(rows[1].reply_to.starts_with("00:00 · @Ana"));
        assert_eq!(store.messages(5)[0].author.display_name(), "Ana");
        CONFIG.replace(Config::default());
    }

    #[test]
    fn hooks_and_policy() {
        let mut c = Config::default();
        c.import(r#"{"settings":{"plugins":{"SilentTyping":{"enabled":true,"showTypingIn":"1, 23"},"CustomCommands":{"enabled":true},"TextReplace":{"enabled":true,"find":"Hola","replace":"Buenas"},"NoReplyMention":{"enabled":true},"AnonymiseFileNames":{"enabled":true}}}}"#).unwrap();
        activate(c);
        assert!(!silent(23) && silent(24));
        assert_eq!(
            before_send("/hola", &Store::new(), 1, 0).unwrap().unwrap(),
            "¡Buenas!"
        );
        let mut files = vec![("privado.png".into(), vec![42])];
        filenames(&mut files);
        assert_eq!(files[0].0, "archivo_1.png");
        let req = reply(rest::send_message(1, "hola", Some(2), 3).unwrap(), Some(2));
        let body: serde_json::Value = serde_json::from_str(&req.body.unwrap()).unwrap();
        assert_eq!(body["allowed_mentions"]["replied_user"], false);
        let parts = rest::send_message_with_files_reply(1, "", &[("x", &[1])], Some(2)).unwrap();
        let parts = file_reply(parts, Some(2));
        assert!(
            parts
                .body
                .windows(QUIET.len())
                .any(|x| x == QUIET.as_bytes())
        );
        activate(Config::default());
        assert!(!silent(24));
    }
}
