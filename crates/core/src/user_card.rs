//! La ficha de otra persona: todo lo que da `GET /users/{id}/profile` y la
//! nota privada. Sin red: solo la forma del JSON y los enlaces.
//!
//! Se lee campo a campo: un dato raro o a `null` (cuentas borradas, perfiles
//! restringidos) se queda vacío y no tumba el resto de la ficha. Lo propio
//! del servidor (apodo, avatar, banner, biografía) va por delante de lo
//! global.

use crate::cdn::member_image_ref;
use crate::model::parse_iso_ms;
use crate::profile::{MAX_COLOR, valid_hash};
use crate::rest::{Method, Request, route_of};
use serde_json::{Value, json};

/// Discord no guarda notas más largas.
pub const MAX_NOTE: usize = 256;
/// Topes de lo que se guarda de un perfil; del resto se dice cuántos son.
const MAX_LIST: usize = 100;
const MAX_FRIENDS: usize = 60;
const MAX_TEXT: usize = 1000;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserCard {
    pub username: String,
    /// Nombre visible global ("" si no tiene).
    pub global_name: String,
    /// Apodo en el servidor ("" si no tiene o no se pidió).
    pub nick: String,
    pub bot: bool,
    /// Hash o referencia de servidor (`cdn::member_image_ref`).
    pub avatar: Option<String>,
    pub banner: Option<String>,
    /// Recurso del marco del avatar.
    pub decoration: Option<String>,
    pub bio: String,
    pub pronouns: String,
    pub accent: Option<u32>,
    pub theme: Option<[u32; 2]>,
    pub badges: Vec<Badge>,
    /// Entrada en el servidor, en ms.
    pub joined_ms: Option<u64>,
    pub roles: Vec<u64>,
    pub connections: Vec<Connection>,
    /// (servidor, apodo en él).
    pub mutual_guilds: Vec<(u64, String)>,
    pub friends: Vec<MutualFriend>,
    /// Los que hay, aunque no se guarden todos.
    pub friends_total: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Badge {
    pub name: String,
    /// Hash del dibujo ("" si no lo manda).
    pub icon: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connection {
    /// «GitHub», «Steam»…
    pub service: &'static str,
    pub name: String,
    pub verified: bool,
    /// "" si ese servicio no tiene página pública.
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MutualFriend {
    pub id: u64,
    pub name: String,
    pub avatar: Option<String>,
}

/// `GET /users/{id}/profile` como el cliente oficial; `guild`: el servidor
/// desde el que se abre la ficha.
pub fn get(user: u64, guild: Option<u64>) -> Request {
    let mut path = format!(
        "/users/{user}/profile?type=popout&with_mutual_guilds=true&with_mutual_friends=true&with_mutual_friends_count=false"
    );
    if let Some(guild) = guild {
        path.push_str(&format!("&guild_id={guild}"));
    }
    Request {
        method: Method::Get,
        path,
        body: None,
        route: route_of(Method::Get, "/users/{id}/profile"),
    }
}

pub fn get_note(user: u64) -> Request {
    Request {
        method: Method::Get,
        path: format!("/users/@me/notes/{user}"),
        body: None,
        route: route_of(Method::Get, "/users/@me/notes/{id}"),
    }
}

/// Guarda la nota (vacía: la borra), recortada a [`MAX_NOTE`].
pub fn put_note(user: u64, note: &str) -> Request {
    let note: String = note.trim().chars().take(MAX_NOTE).collect();
    Request {
        method: Method::Put,
        path: format!("/users/@me/notes/{user}"),
        body: Some(json!({ "note": note }).to_string()),
        route: route_of(Method::Put, "/users/@me/notes/{id}"),
    }
}

pub fn parse_note(body: &[u8]) -> Option<String> {
    let v: Value = serde_json::from_slice(body).ok()?;
    v.is_object().then(|| text(&v["note"], MAX_NOTE))
}

fn text(v: &Value, max: usize) -> String {
    v.as_str().unwrap_or("").trim().chars().take(max).collect()
}

fn id(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str()?.parse().ok())
}

fn hash(v: &Value) -> Option<String> {
    v.as_str().filter(|h| valid_hash(h)).map(str::to_owned)
}

fn list(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

fn color(v: &Value) -> Option<u32> {
    let n = u32::try_from(v.as_u64()?).ok()?;
    (n <= MAX_COLOR).then_some(n)
}

fn theme(v: &Value) -> Option<[u32; 2]> {
    Some([color(&v[0])?, color(&v[1])?])
}

/// El recurso de un marco de avatar: `a_<hex>` o `<hex>`.
fn decoration(v: &Value) -> Option<String> {
    hash(&v["avatar_decoration_data"]["asset"])
}

fn or_else(a: String, b: impl FnOnce() -> String) -> String {
    if a.is_empty() { b() } else { a }
}

/// Un nombre que no dibuja nada cuenta como que no hay nombre.
fn seen(name: String) -> String {
    if crate::text::visible(&name) {
        name
    } else {
        String::new()
    }
}

/// Lee la respuesta. `None` solo si no es un objeto con un usuario.
pub fn parse(body: &[u8], guild: Option<u64>) -> Option<UserCard> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let user = &v["user"];
    let username = text(&user["username"], 64);
    if username.is_empty() {
        return None;
    }
    let profile = &v["user_profile"];
    let (member, in_guild) = (&v["guild_member"], &v["guild_member_profile"]);
    let local =
        |h: Option<String>| h.and_then(|h| guild.map(|g| member_image_ref(g, &h).into_string()));
    let friends = list(&v["mutual_friends"]);
    Some(UserCard {
        username,
        global_name: seen(text(&user["global_name"], 64)),
        nick: seen(text(&member["nick"], 64)),
        bot: user["bot"].as_bool().unwrap_or(false),
        avatar: local(hash(&member["avatar"])).or_else(|| hash(&user["avatar"])),
        banner: local(hash(&in_guild["banner"]).or_else(|| hash(&member["banner"])))
            .or_else(|| hash(&profile["banner"]))
            .or_else(|| hash(&user["banner"])),
        decoration: decoration(member).or_else(|| decoration(user)),
        // La del servidor, la del perfil y, al final, la antigua del usuario.
        bio: [
            &in_guild["bio"],
            &member["bio"],
            &profile["bio"],
            &user["bio"],
        ]
        .into_iter()
        .map(|b| text(b, MAX_TEXT))
        .find(|b| !b.is_empty())
        .unwrap_or_default(),
        pronouns: or_else(text(&in_guild["pronouns"], 64), || {
            text(&profile["pronouns"], 64)
        }),
        accent: color(&in_guild["accent_color"])
            .or_else(|| color(&profile["accent_color"]))
            .or_else(|| color(&user["accent_color"])),
        theme: theme(&in_guild["theme_colors"]).or_else(|| theme(&profile["theme_colors"])),
        badges: badges(&v),
        joined_ms: member["joined_at"].as_str().and_then(parse_iso_ms),
        roles: list(&member["roles"])
            .iter()
            .filter_map(id)
            .take(MAX_LIST)
            .collect(),
        connections: list(&v["connected_accounts"])
            .iter()
            .filter_map(connection)
            .take(MAX_LIST)
            .collect(),
        mutual_guilds: list(&v["mutual_guilds"])
            .iter()
            .filter_map(|g| Some((id(&g["id"])?, text(&g["nick"], 64))))
            .take(MAX_LIST)
            .collect(),
        friends_total: friends.len(),
        friends: friends
            .iter()
            .filter_map(|f| {
                Some(MutualFriend {
                    id: id(&f["id"])?,
                    name: or_else(text(&f["global_name"], 64), || text(&f["username"], 64)),
                    avatar: hash(&f["avatar"]),
                })
            })
            .take(MAX_FRIENDS)
            .collect(),
    })
}

/// Insignias antiguas (`public_flags`), por si Discord no manda la lista.
const FLAGS: [(u32, &str, &str); 12] = [
    (0, "Personal de Discord", "5e74e9b61934fc1f67c65515d1f7e60d"),
    (
        1,
        "Propietario de servidor asociado",
        "3f9748e53446a137a052f3454e2de41e",
    ),
    (2, "HypeSquad Events", "bf01d1073931f921909045f3a39fd264"),
    (
        3,
        "Cazador de bugs, nivel 1",
        "2717692c7dca7289b35297368a940dd0",
    ),
    (
        6,
        "HypeSquad, casa Bravery",
        "8a88d63823d8a71cd5e390baa45efa02",
    ),
    (
        7,
        "HypeSquad, casa Brilliance",
        "011940fd013da3f7fb926e4a1cd2e618",
    ),
    (
        8,
        "HypeSquad, casa Balance",
        "3aa41de486fa12454c3761e8e223442e",
    ),
    (
        9,
        "Apoyo inicial de Discord",
        "7060786766c9c840eb3019e725d2b358",
    ),
    (
        14,
        "Cazador de bugs, nivel 2",
        "848f79194d4be5ff5f81505cbd0ce1e6",
    ),
    (
        17,
        "Desarrollador verificado de bots",
        "6df5892e0f35b051f8b61eace34f4967",
    ),
    (
        18,
        "Antiguo moderador certificado",
        "fee1624003e2fee35cb398e125dc479b",
    ),
    (
        22,
        "Desarrollador activo",
        "6bdc42827a38498929a4920da12695d9",
    ),
];

fn badges(v: &Value) -> Vec<Badge> {
    if let Some(list) = v["badges"].as_array() {
        return list
            .iter()
            .filter_map(|b| {
                let name = or_else(text(&b["description"], 100), || text(&b["id"], 40));
                (!name.is_empty()).then(|| Badge {
                    name,
                    icon: hash(&b["icon"]).unwrap_or_default(),
                })
            })
            .take(MAX_LIST)
            .collect();
    }
    let flags = v["user"]["public_flags"].as_u64().unwrap_or(0);
    FLAGS
        .iter()
        .filter(|(bit, ..)| flags & (1 << bit) != 0)
        .map(|(_, name, icon)| Badge {
            name: t!(name).into(),
            icon: (*icon).into(),
        })
        .collect()
}

/// Solo lo que no rompe una dirección ni cambia de página.
fn slug(s: &str) -> bool {
    let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.');
    !s.is_empty() && s.len() <= 100 && s.bytes().all(plain) && !s.contains("..")
}

/// Una cuenta conectada, con su enlace si tiene página pública. `None`: un
/// servicio que esta app no enseña.
fn connection(v: &Value) -> Option<Connection> {
    // Algunos perfiles omiten la visibilidad. Una cuenta explícitamente
    // privada o revocada nunca debe acabar en la ficha.
    if v["visibility"].as_u64() == Some(0) || v["revoked"] == true {
        return None;
    }
    let kind = v["type"].as_str()?;
    let name = text(&v["name"], 100);
    let account = text(&v["id"], 100);
    let (by_name, by_id) = (slug(&name), slug(&account));
    let link = |ok: bool, url: String| if ok { url } else { String::new() };
    let (service, url) = match kind {
        "battlenet" => ("Battle.net", String::new()),
        "bluesky" => (
            t!("Bluesky"),
            link(by_name, format!("https://bsky.app/profile/{name}")),
        ),
        "bungie" => ("Bungie.net", String::new()),
        "crunchyroll" => (t!("Crunchyroll"), String::new()),
        "domain" => (
            t!("Dominio"),
            link(by_name && name.contains('.'), format!("https://{name}/")),
        ),
        "ebay" => (
            "eBay",
            link(by_name, format!("https://www.ebay.com/usr/{name}")),
        ),
        "facebook" => (
            t!("Facebook"),
            link(by_id, format!("https://www.facebook.com/{account}")),
        ),
        "github" => (
            "GitHub",
            link(by_name, format!("https://github.com/{name}")),
        ),
        "instagram" => (
            t!("Instagram"),
            link(by_name, format!("https://www.instagram.com/{name}")),
        ),
        "leagueoflegends" => (t!("League of Legends"), String::new()),
        "mastodon" => {
            let url = name
                .trim_start_matches('@')
                .split_once('@')
                .filter(|(user, host)| slug(user) && slug(host) && host.contains('.'))
                .map(|(user, host)| format!("https://{host}/@{user}"));
            (t!("Mastodon"), url.unwrap_or_default())
        }
        "paypal" => (
            "PayPal",
            link(by_name, format!("https://www.paypal.me/{name}")),
        ),
        "playstation" => (t!("PlayStation Network"), String::new()),
        "reddit" => (
            t!("Reddit"),
            link(by_name, format!("https://www.reddit.com/user/{name}")),
        ),
        "riotgames" => (t!("Riot Games"), String::new()),
        "roblox" => (
            t!("Roblox"),
            link(
                by_id,
                format!("https://www.roblox.com/users/{account}/profile"),
            ),
        ),
        "spotify" => (
            "Spotify",
            link(by_id, format!("https://open.spotify.com/user/{account}")),
        ),
        "steam" => (
            t!("Steam"),
            link(
                by_id,
                format!("https://steamcommunity.com/profiles/{account}"),
            ),
        ),
        "tiktok" => (
            "TikTok",
            link(by_name, format!("https://www.tiktok.com/@{name}")),
        ),
        "twitch" => (
            "Twitch",
            link(by_name, format!("https://www.twitch.tv/{name}")),
        ),
        "twitter" => ("X", link(by_name, format!("https://x.com/{name}"))),
        "xbox" => (t!("Xbox"), String::new()),
        "youtube" => (
            "YouTube",
            link(by_id, format!("https://www.youtube.com/channel/{account}")),
        ),
        _ => return None,
    };
    (!name.is_empty()).then(|| Connection {
        service,
        name,
        verified: v["verified"].as_bool().unwrap_or(false),
        url,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(v: &Value, guild: Option<u64>) -> Option<UserCard> {
        parse(v.to_string().as_bytes(), guild)
    }

    fn full() -> Value {
        json!({
            "user": {"id": "7", "username": "ana", "global_name": "Ana", "avatar": "aa11",
                     "avatar_decoration_data": {"asset": "a_d1", "sku_id": "1"},
                     "banner": "bb22", "accent_color": 255, "bio": "vieja"},
            "user_profile": {"bio": "global", "pronouns": "ella", "banner": "bb33",
                             "accent_color": 65280, "theme_colors": [1, 2]},
            "guild_member": {"nick": "Anita", "avatar": "cc44", "roles": ["20", 21, "x"],
                             "joined_at": "2021-03-04T05:06:07.000000+00:00"},
            "guild_member_profile": {"guild_id": "9", "bio": "del servidor", "pronouns": "",
                                     "banner": "dd55", "theme_colors": null},
            "badges": [{"id": "staff", "description": "Equipo", "icon": "ee66", "link": "x"},
                       {"id": "nada", "icon": null}, {}],
            "connected_accounts": [
                {"type": "github", "id": "1", "name": "ana-dev", "verified": true},
                {"type": "steam", "id": "765", "name": "Ana con espacios"},
                {"type": "mastodon", "id": "1", "name": "ana@mastodon.social"},
                {"type": "xbox", "id": "1", "name": "ana"},
                {"type": "servicio_nuevo", "id": "1", "name": "ana"}],
            "mutual_guilds": [{"id": "9", "nick": "Anita"}, {"id": "10", "nick": null}],
            "mutual_friends": [{"id": "3", "username": "bea", "global_name": null, "avatar": null}],
            "premium_type": 2
        })
    }

    #[test]
    fn the_server_profile_goes_before_the_global_one() {
        let c = read(&full(), Some(9)).unwrap();
        assert_eq!((c.nick.as_str(), c.global_name.as_str()), ("Anita", "Ana"));
        assert_eq!(c.avatar.as_deref(), Some("g/9/cc44"));
        assert_eq!(c.banner.as_deref(), Some("g/9/dd55"));
        assert_eq!(
            (c.bio.as_str(), c.pronouns.as_str()),
            ("del servidor", "ella")
        );
        assert_eq!((c.accent, c.theme), (Some(65280), Some([1, 2])));
        assert_eq!(c.decoration.as_deref(), Some("a_d1"));
        assert_eq!(c.roles, [20, 21]);
        assert_eq!(c.joined_ms, parse_iso_ms("2021-03-04T05:06:07"));
        let badges: Vec<_> = c.badges.iter().map(|b| (&*b.name, &*b.icon)).collect();
        assert_eq!(badges, [("Equipo", "ee66"), ("nada", "")]);
        assert_eq!(c.mutual_guilds, [(9, "Anita".into()), (10, String::new())]);
        assert_eq!((c.friends[0].name.as_str(), c.friends_total), ("bea", 1));
        // Fuera de un servidor, lo global.
        let mut v = full();
        v["guild_member"] = Value::Null;
        v["guild_member_profile"] = Value::Null;
        let c = read(&v, None).unwrap();
        assert_eq!(
            (c.bio.as_str(), c.avatar.as_deref()),
            ("global", Some("aa11"))
        );
        assert_eq!(c.banner.as_deref(), Some("bb33"));
    }

    /// Discord manda `null` (o nada) en perfiles restringidos: la ficha sale
    /// con lo que haya.
    #[test]
    fn empty_and_odd_profiles_still_read() {
        let c = read(
            &json!({"user": {"username": "ana", "bio": "del usuario"}, "user_profile": null,
                    "badges": null, "connected_accounts": null, "mutual_friends": null}),
            None,
        )
        .unwrap();
        assert_eq!(c.bio, "del usuario");
        let odd = json!({"user": {"username": "ana", "accent_color": -4, "avatar": "../x",
                                  "public_flags": (1 << 6) | (1 << 22)},
                         "user_profile": {"bio": 3, "theme_colors": [null, null]},
                         "guild_member": {"roles": "x", "joined_at": 5}});
        let c = read(&odd, Some(9)).unwrap();
        assert_eq!((c.accent, c.theme, c.avatar), (None, None, None));
        let names: Vec<_> = c.badges.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(names, ["HypeSquad, casa Bravery", "Desarrollador activo"]);
        for bad in ["", "[]", "{}", r#"{"user":null}"#, r#"{"message":"x"}"#] {
            assert_eq!(parse(bad.as_bytes(), None), None, "{bad}");
        }
    }

    #[test]
    fn profile_includes_only_visible_connections() {
        let card = read(
            &json!({"user":{"id":"1","username":"a"},"connected_accounts":[
                {"type":"steam","name":"privada","visibility":0},
                {"type":"xbox","name":"antigua","revoked":true},
                {"type":"twitch","name":"canal","visibility":1,"verified":true},
                {"type":"twitch","name":null},
                {"type":"desconocida","name":"otra"}
            ]}),
            None,
        )
        .unwrap();
        assert_eq!(card.connections.len(), 1);
        let account = &card.connections[0];
        assert_eq!(account.url, "https://www.twitch.tv/canal");
        assert!(account.verified);
    }

    #[test]
    fn connections_link_only_to_safe_pages() {
        let c = read(&full(), None).unwrap();
        let seen: Vec<_> = c
            .connections
            .iter()
            .map(|c| (c.service, c.url.as_str(), c.verified))
            .collect();
        assert_eq!(
            seen,
            [
                ("GitHub", "https://github.com/ana-dev", true),
                ("Steam", "https://steamcommunity.com/profiles/765", false),
                ("Mastodon", "https://mastodon.social/@ana", false),
                ("Xbox", "", false),
            ]
        );
        for (kind, name) in [
            ("github", "ana/../../evil"),
            ("domain", "evil.com/a?b"),
            ("domain", "sinpunto"),
            ("mastodon", "ana@evil.com/x"),
            ("twitter", "a b"),
        ] {
            let c = connection(&json!({"type": kind, "name": name, "id": "1"})).unwrap();
            assert_eq!(c.url, "", "{kind} {name}");
        }
    }

    #[test]
    fn long_lists_are_cut_but_counted() {
        let friends: Vec<_> = (1..=500)
            .map(|i| json!({"id": i.to_string(), "username": "u"}))
            .collect();
        let v = json!({"user": {"username": "ana", "bio": "x".repeat(9000)},
                       "mutual_friends": friends});
        let c = read(&v, None).unwrap();
        assert_eq!((c.friends.len(), c.friends_total), (MAX_FRIENDS, 500));
        assert_eq!(c.bio.len(), MAX_TEXT);
    }

    #[test]
    fn requests() {
        let r = get(7, Some(9));
        assert!(r.path.starts_with("/users/7/profile?"));
        assert!(
            r.path
                .contains("with_mutual_guilds=true&with_mutual_friends=true")
        );
        assert!(r.path.ends_with("&guild_id=9"));
        assert!(!get(7, None).path.contains("guild_id"));
        assert_eq!(get_note(7).path, "/users/@me/notes/7");
        let r = put_note(7, &format!("  {}  ", "ñ".repeat(300)));
        let body: Value = serde_json::from_str(r.body.as_deref().unwrap()).unwrap();
        assert_eq!(body["note"].as_str().unwrap().chars().count(), MAX_NOTE);
        assert_eq!(parse_note(br#"{"note":"hola"}"#).as_deref(), Some("hola"));
        assert_eq!(parse_note(b"[]"), None);
    }
}
