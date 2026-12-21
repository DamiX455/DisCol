//! Adaptaciones locales. Nunca solicitan usuarios ni miembros al servidor.
use super::{CONFIG, Config, find};
use crate::{AppWindow, PluginShop, ui::RowData};
use dl_core::{
    member_list::Row,
    model::Message,
    rich::{DESKTOP, MOBILE, WEB},
    store::Store,
};
use slint::ComponentHandle;

fn flag(c: &Config, name: &str, key: &str) -> bool {
    c.enabled(name) && c.flag(find(name).unwrap(), key)
}

thread_local! {
    static TOTALS: std::cell::Cell<Option<(usize,usize)>> = const { std::cell::Cell::new(None) };
}

fn change(old: (usize, usize), new: (usize, usize), requests: bool) -> Option<String> {
    if old.0 != new.0 {
        Some(tf!("Tu lista de amigos cambió de {} a {}.", old.0, new.0))
    } else if requests && new.1 > old.1 {
        Some(tf!(
            "Tienes nuevas solicitudes de amistad. Pendientes: {}",
            new.1
        ))
    } else {
        None
    }
}

// Dos contadores de sesión. READY y los cambios de ajustes reinician la referencia.
pub(crate) fn relationships(s: &Store, reset: bool) -> Option<String> {
    CONFIG.with_borrow(|c| {
        if !c.enabled("RelationshipNotifier") {
            TOTALS.set(None);
            return None;
        }
        let r = s.relations();
        let now = (
            r.all()
                .iter()
                .filter(|x| x.kind == dl_core::relationships::RelKind::Friend)
                .count(),
            r.incoming(),
        );
        let old = TOTALS.replace(Some(now))?;
        if reset {
            return None;
        }
        change(old, now, flag(c, "RelationshipNotifier", "requests"))
    })
}

fn profile_url(id: &str, app: bool) -> String {
    let Ok(id) = id.parse::<std::num::NonZeroU64>() else {
        return String::new();
    };
    if app {
        format!("discord://-/users/{id}")
    } else {
        format!("https://discord.com/users/{id}")
    }
}

fn typing(c: &Config, private: bool) -> bool {
    c.enabled("NoTypingAnimation") && (!private || flag(c, "NoTypingAnimation", "private"))
}

fn click_action(c: &Config, mine: bool, pending: bool, failed: bool) -> &'static str {
    if pending || failed {
        return "";
    }
    if mine && flag(c, "MessageClickActions", "edit") {
        "edit"
    } else if !mine && flag(c, "MessageClickActions", "reply") {
        "reply"
    } else {
        ""
    }
}
fn number(c: &Config, name: &str, key: &str) -> i32 {
    if !c.enabled(name) {
        return 0;
    }
    c.option(find(name).unwrap(), key)
        .as_i64()
        .unwrap_or_default() as i32
}

fn friendship(c: &Config, ms: Option<u64>, private: bool, offset: i32) -> Option<(u64, i32)> {
    if private || !c.enabled("FriendsSince") {
        return None;
    }
    Some((
        ms?,
        if flag(c, "FriendsSince", "utc") {
            0
        } else {
            offset
        },
    ))
}

pub(crate) fn friend_date(
    ms: Option<u64>,
    private: bool,
    offset: i32,
    day: fn(u64, i32) -> String,
) -> String {
    CONFIG.with_borrow(|c| {
        friendship(c, ms, private, offset)
            .map(|(ms, zone)| day(ms, zone))
            .unwrap_or_default()
    })
}

pub(crate) fn reaction_limit() -> u8 {
    CONFIG.with_borrow(|c| number(c, "WhoReacted", "limit") as u8)
}

pub(crate) fn reaction_names(body: &[u8], limit: u8) -> String {
    let bad = t!("No se pudo leer la lista de reacciones.");
    if body.len() > 256 * 1024 || !(1..=10).contains(&limit) {
        return bad.into();
    }
    let Ok(users) = serde_json::from_slice::<Vec<dl_core::model::User>>(body) else {
        return bad.into();
    };
    let names: Vec<_> = users
        .iter()
        .take(usize::from(limit))
        .map(|u| dl_core::text::cut(&dl_core::text::display_line(u.display_name()), 32))
        .collect();
    if names.is_empty() {
        return t!("Ya no hay reacciones.").into();
    }
    tf!("Reaccionaron · {}", names.join(", "))
}

// Solo enlaces de imagen explícitos. No compartir parámetros de acceso,
// archivos de Discord, credenciales, URL locales ni el resto del mensaje.
fn image_url(text: &str, engine: &str) -> Option<String> {
    let text = text.trim();
    if text.len() > 1024 || text.chars().any(char::is_whitespace) {
        return None;
    }
    let source = reqwest::Url::parse(text).ok()?;
    let host = source.domain()?;
    if source.scheme() != "https"
        || source.port().is_some()
        || !source.username().is_empty()
        || source.password().is_some()
        || source.query().is_some()
        || source.fragment().is_some()
        || !host.contains('.')
        || host.ends_with('.')
        || [
            ".local",
            ".internal",
            ".localhost",
            ".discordapp.com",
            ".discordapp.net",
            ".discord.com",
        ]
        .iter()
        .any(|suffix| host.ends_with(*suffix))
        || !matches!(
            source
                .path()
                .rsplit_once('.')?
                .1
                .to_ascii_lowercase()
                .as_str(),
            "png" | "jpg" | "jpeg" | "webp" | "gif" | "avif"
        )
    {
        return None;
    }
    let (base, key) = match engine {
        "lens" => ("https://lens.google.com/uploadbyurl", "url"),
        "tineye" => ("https://tineye.com/search", "url"),
        _ => return None,
    };
    let mut url = reqwest::Url::parse(base).ok()?;
    url.query_pairs_mut().append_pair(key, source.as_str());
    Some(url.to_string())
}
pub(crate) fn search_url(text: &str) -> Option<String> {
    CONFIG.with_borrow(|c| {
        if !c.enabled("ReverseImageSearch") {
            return None;
        }
        image_url(text, c.text(find("ReverseImageSearch").unwrap(), "engine"))
    })
}

pub(super) fn sync(w: &AppWindow, c: &Config) {
    let shop = w.global::<PluginShop>();
    shop.on_click_action(|mine, pending, failed| {
        CONFIG.with_borrow(|c| click_action(c, mine, pending, failed).into())
    });
    shop.set_dot_size(number(c, "BetterRoleDot", "size"));
    shop.set_role_chips(flag(c, "BetterRoleDot", "chips"));
    shop.set_who_reacted(c.enabled("WhoReacted"));
    shop.set_image_engine(
        if !c.enabled("ReverseImageSearch") {
            ""
        } else if c.text(find("ReverseImageSearch").unwrap(), "engine") == "tineye" {
            "TinEye"
        } else {
            t!("Google Lens")
        }
        .into(),
    );
    shop.on_image_search(|text| search_url(&text).unwrap_or_default().into());
    shop.set_copy_link(c.enabled("CopyUserURLs"));
    shop.set_app_link(flag(c, "CopyUserURLs", "app"));
    shop.on_profile_url(|id, app| profile_url(&id, app).into());
    w.set_hide_typing(typing(c, false));
    w.set_hide_private_typing(typing(c, true));
}

pub(crate) fn unknown_user(id: u64) -> Option<String> {
    CONFIG.with_borrow(|c| {
        c.enabled("ValidUser")
            .then(|| fallback(id, flag(c, "ValidUser", "prefix")))
    })
}

fn fallback(id: u64, prefix: bool) -> String {
    if prefix {
        tf!("Usuario {}", id)
    } else {
        id.to_string()
    }
}

fn hidden(blocked: bool, mentioned: bool, keep_mentions: bool) -> bool {
    blocked && !(mentioned && keep_mentions)
}

pub(crate) fn hide_message(s: &Store, m: &Message) -> bool {
    CONFIG.with_borrow(|c| {
        c.enabled("NoBlockedMessages")
            && hidden(
                s.is_blocked(m.author.id),
                m.mentions_me(),
                flag(c, "NoBlockedMessages", "mentions"),
            )
    })
}

fn devices(name: &mut String, bits: u8, mobile: bool) {
    for (bit, label) in [(MOBILE, t!("Móvil")), (DESKTOP, "PC"), (WEB, t!("Web"))] {
        if bits & bit != 0 && (!mobile || bit == MOBILE) {
            name.push_str(" · ");
            name.push_str(t!(label));
        }
    }
}

fn linked_id(text: &str, guild: Option<u64>, channel: u64) -> Option<u64> {
    let path = text.trim().strip_prefix("https://discord.com/channels/")?;
    let mut parts = path.split('/');
    let g = parts.next()?;
    if !match guild {
        Some(id) => g.parse::<u64>() == Ok(id),
        None => g == "@me",
    } || parts.next()?.parse::<u64>().ok()? != channel
    {
        return None;
    }
    let id = parts.next()?.parse().ok()?;
    parts.next().is_none().then_some(id)
}

fn linked_preview(c: &Config, s: &Store, m: &Message, row: &mut RowData) {
    let ch = m.channel_id;
    let guild = s.channel_ref(ch).and_then(|x| x.guild);
    let Some(id) = linked_id(&m.content, guild, ch) else {
        return;
    };
    let msgs = s.messages(ch);
    let Ok(index) = msgs.binary_search_by_key(&id, |x| x.id) else {
        return;
    };
    let other = &msgs[index];
    if id == m.id || other.content.is_empty() || s.is_blocked(other.author.id) {
        return;
    }
    let preview = dl_core::text::preview(&other.content);
    let text = if flag(c, "MessageLinkEmbeds", "author") {
        format!(
            "↳ {} · {preview}",
            dl_core::text::preview(other.author.display_name())
        )
    } else {
        format!("↳ {preview}")
    };
    row.spans.push(("break", String::new()));
    row.spans.push(("text", text));
}

pub(crate) fn decorate(s: &Store, m: &Message, row: &mut RowData) {
    let ch = m.channel_id;
    CONFIG.with_borrow(|c| {
        if c.enabled("MessageLinkEmbeds") {
            linked_preview(c, s, m, row);
        }
        if !row.group_start || !c.enabled("PlatformIndicators") {
            return;
        }
        let bits = s
            .member_list()
            .filter(|l| l.channel == ch)
            .and_then(|l| {
                l.rows.iter().find_map(|r| match r {
                    Row::Member(m) if m.id == row.author_id => Some(m.platform),
                    _ => None,
                })
            })
            .or_else(|| s.peer(row.author_id).map(|p| p.platform))
            .unwrap_or_default();
        devices(
            &mut row.author,
            bits,
            flag(c, "PlatformIndicators", "mobile"),
        );
    });
}

fn permissions(bits: u64, manage: bool) -> String {
    use dl_core::permissions::{MANAGE_CHANNELS, MANAGE_ROLES, SEND_MESSAGES, VIEW_CHANNEL};
    if bits & VIEW_CHANNEL == 0 {
        return String::new();
    }
    let mut text = if bits & SEND_MESSAGES != 0 {
        t!("Puedes enviar mensajes")
    } else {
        t!("Solo lectura")
    }
    .to_owned();
    if manage && bits & MANAGE_CHANNELS != 0 {
        text.push_str(t!(" · Gestionar canales"));
    }
    if manage && bits & MANAGE_ROLES != 0 {
        text.push_str(t!(" · Gestionar roles"));
    }
    text
}

fn created(g: u64, id: bool) -> String {
    let date = crate::ui::format_time(crate::ui::snowflake_ms(g), 0, 0, false);
    if id {
        tf!(" · Creado el {} UTC · {}", date, g)
    } else {
        tf!(" · Creado el {} UTC", date)
    }
}
fn counts(total: u32, online: Option<u32>) -> String {
    match online {
        Some(n) => tf!(" · {} miembros · {} en línea", total, n),
        None => tf!(" · {} miembros", total),
    }
}

pub(crate) fn server_title(s: &Store, g: u64, ch: Option<u64>) -> String {
    CONFIG.with_borrow(|c| {
        let mut out = String::new();
        if c.enabled("MemberCount")
            && let Some(l) = s
                .member_list()
                .filter(|l| l.guild == g && Some(l.channel) == ch && l.member_count > 0)
        {
            out = counts(
                l.member_count,
                flag(c, "MemberCount", "online").then_some(l.online_count),
            );
        }
        if c.enabled("ServerInfo") {
            out.push_str(&created(g, flag(c, "ServerInfo", "id")));
        }
        if c.enabled("PermissionsViewer")
            && let Some(channel) = ch
            && let Some(guild) = s.guilds().iter().find(|x| x.id == g)
            && guild.channels.iter().any(|x| x.id == channel)
            && let Some(bits) = dl_core::permissions::channel_permissions(guild, channel, s.me().id)
        {
            let line = permissions(bits, flag(c, "PermissionsViewer", "manage"));
            if !line.is_empty() {
                out.push_str(" · ");
                out.push_str(&line);
            }
        }
        if out.starts_with(" · ") {
            out.drain(.." · ".len());
        }
        out
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn double_click_never_sends() {
        let mut c = Config::default();
        assert_eq!(click_action(&c, true, false, false), "");
        c.plugins
            .entry("MessageClickActions".into())
            .or_default()
            .enabled = true;
        assert_eq!(click_action(&c, true, false, false), "edit");
        assert_eq!(click_action(&c, false, false, false), "reply");
        assert_eq!(click_action(&c, true, true, false), "");
        assert_eq!(click_action(&c, false, false, true), "");
        c.plugins
            .get_mut("MessageClickActions")
            .unwrap()
            .options
            .insert("edit".into(), false.into());
        assert_eq!(click_action(&c, true, false, false), "");
    }
    #[test]
    fn role_dot_size() {
        let mut c = Config::default();
        assert_eq!(number(&c, "BetterRoleDot", "size"), 0);
        c.plugins.entry("BetterRoleDot".into()).or_default().enabled = true;
        assert_eq!(number(&c, "BetterRoleDot", "size"), 11);
        assert!(flag(&c, "BetterRoleDot", "chips"));
        assert!(!find("BetterRoleDot").unwrap().options[0].validate(&15.into()));
    }
    #[test]
    fn friendship_is_optional_and_private() {
        let mut c = Config::default();
        assert!(friendship(&c, Some(10), false, -300).is_none());
        c.plugins.entry("FriendsSince".into()).or_default().enabled = true;
        assert!(friendship(&c, None, false, -300).is_none());
        assert!(friendship(&c, Some(10), true, -300).is_none());
        assert_eq!(friendship(&c, Some(10), false, -300), Some((10, -300)));
        c.plugins
            .get_mut("FriendsSince")
            .unwrap()
            .options
            .insert("utc".into(), true.into());
        assert_eq!(friendship(&c, Some(10), false, -300), Some((10, 0)));
    }
    #[test]
    fn names_are_limited() {
        let body = br#"[{"id":"1","username":"uno"},{"id":"2","username":"dos"}]"#;
        let first = reaction_names(body, 1);
        assert!(first.contains("uno") && !first.contains("dos"));
        assert!(reaction_names(body, 2).contains("dos"));
        assert!(!reaction_names(body, 11).contains("uno"));
        assert!(!reaction_names(b"bad", 3).is_empty());
    }
    #[test]
    fn reverse_only_for_public_image_links() {
        for invalid in [
            "http://site.test/a.png",
            "https://site.test/a.jpg?token=x",
            "https://127.0.0.1/a.jpg",
            "https://cdn.discordapp.com/a.png",
            "https://a:b@site.test/x.gif",
            "https://site.test/x.jpg comentario",
            "https://site.test/a.exe",
        ] {
            assert!(image_url(invalid, "lens").is_none());
        }
        let image = "https://site.test/a&b.PNG";
        assert_eq!(
            image_url(image, "lens").unwrap(),
            "https://lens.google.com/uploadbyurl?url=https%3A%2F%2Fsite.test%2Fa%26b.PNG"
        );
        assert!(
            image_url(image, "tineye")
                .unwrap()
                .starts_with("https://tineye.com/search?url=")
        );
        assert!(image_url(image, "arbitrary").is_none());
    }
    #[test]
    fn relationship_changes() {
        assert!(change((3, 0), (3, 0), true).is_none());
        assert!(change((3, 1), (4, 0), false).is_some());
        assert!(change((3, 0), (2, 0), false).is_some());
        assert!(change((3, 0), (3, 1), false).is_none());
        assert!(change((3, 0), (3, 1), true).is_some());
    }
    #[test]
    fn channel_permissions() {
        use dl_core::permissions::{MANAGE_CHANNELS, SEND_MESSAGES, VIEW_CHANNEL};
        assert!(permissions(SEND_MESSAGES, true).is_empty());
        let bits = VIEW_CHANNEL | MANAGE_CHANNELS;
        assert_ne!(permissions(bits, true), permissions(bits, false));
        assert_ne!(
            permissions(bits, false),
            permissions(bits | SEND_MESSAGES, false)
        );
    }
    #[test]
    fn local_links_only() {
        let link = "https://discord.com/channels/1/2/3";
        assert_eq!(linked_id(link, Some(1), 2), Some(3));
        assert_eq!(linked_id(link, None, 2), None);
        assert_eq!(linked_id(link, Some(1), 4), None);
        assert_eq!(
            linked_id("https://discord.com/channels/@me/2/3", None, 2),
            Some(3)
        );
        assert_eq!(
            linked_id("https://discord.com/channels/1/2/3/4", Some(1), 2),
            None
        );
    }
    #[test]
    fn profile_links() {
        assert_eq!(profile_url("42", false), "https://discord.com/users/42");
        assert_eq!(profile_url("42", true), "discord://-/users/42");
        assert!(profile_url("../", false).is_empty());
    }
    #[test]
    fn blocked_mentions() {
        assert!(hidden(true, true, false));
        assert!(!hidden(true, true, true));
        assert!(!hidden(false, false, false));
    }
    #[test]
    fn user_fallback() {
        assert_eq!(fallback(34, false), "34");
        assert!(fallback(34, true).ends_with("34"));
    }
    #[test]
    fn server_creation() {
        assert!(created(42, true).ends_with(" · 42"));
        assert!(created(42, false).ends_with("UTC"));
    }
    #[test]
    fn member_count() {
        assert!(counts(105, Some(23)).contains("23"));
        assert!(!counts(105, None).contains("23"));
    }
    #[test]
    fn platforms() {
        let mut s = String::new();
        devices(&mut s, WEB | DESKTOP, true);
        assert!(s.is_empty());
        devices(&mut s, MOBILE | WEB, true);
        assert_eq!(s.matches('·').count(), 1);
    }
    #[test]
    fn typing_visibility() {
        let mut c = Config::default();
        assert!(!typing(&c, false));
        let e = c.plugins.entry("NoTypingAnimation".into()).or_default();
        e.enabled = true;
        e.options.insert("private".into(), false.into());
        assert!(typing(&c, false));
        assert!(!typing(&c, true));
    }
}
