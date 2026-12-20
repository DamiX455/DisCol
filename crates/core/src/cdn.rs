//! Construcción y validación de URL de imágenes de Discord, sin red.

use compact_str::{CompactString, format_compact};
use std::fmt::Write;

const CDN: &str = "cdn.discordapp.com";
const MEDIA: &str = "media.discordapp.net";
/// Discord's media proxy for pictures of external links (embed thumbnails
/// and images). Allowed only for those, never for other downloads.
const EXTERNAL: [&str; 2] = ["images-ext-1.discordapp.net", "images-ext-2.discordapp.net"];

/// Avatar de un usuario. `hash` es el del avatar global o la referencia de
/// [`member_image_ref`] (avatar propio de un servidor).
pub fn avatar(user_id: u64, hash: &str, size: u32) -> Option<String> {
    match member_image(user_id, hash, "avatars", size) {
        Some(url) => url,
        None => hashed_image("avatars", user_id, hash, size),
    }
}

/// Referencia a una imagen de perfil propia de un servidor. Ocupa el sitio
/// de un hash normal (claves de caché, filas) y [`avatar`] y [`banner`] la
/// entienden; `/` nunca aparece en un hash de Discord.
pub fn member_image_ref(guild_id: u64, hash: &str) -> CompactString {
    format_compact!("g/{guild_id}/{hash}")
}

/// `hash` es una referencia de [`member_image_ref`].
pub fn is_member_image(hash: &str) -> bool {
    hash.starts_with("g/")
}

/// `None` si `hash` no es una referencia de servidor; `Some(None)` si lo es
/// pero no es válida.
fn member_image(user_id: u64, hash: &str, kind: &str, size: u32) -> Option<Option<String>> {
    let rest = hash.strip_prefix("g/")?;
    Some((|| {
        let (guild, hash) = rest.split_once('/')?;
        let guild: u64 = guild.parse().ok().filter(|&g| g != 0)?;
        let file = (user_id != 0).then(|| hashed_file(hash, size))??;
        Some(format!(
            "https://{CDN}/guilds/{guild}/users/{user_id}/{kind}/{file}"
        ))
    })())
}

pub fn guild_icon(guild_id: u64, hash: &str, size: u32) -> Option<String> {
    hashed_image("icons", guild_id, hash, size)
}

/// Icono de un grupo de MD.
pub fn group_icon(channel_id: u64, hash: &str, size: u32) -> Option<String> {
    hashed_image("channel-icons", channel_id, hash, size)
}

/// Banner de un servidor (estático).
pub fn guild_banner(guild_id: u64, hash: &str, size: u32) -> Option<String> {
    hashed_image("banners", guild_id, hash, size)
}

/// Dibujo de la etiqueta de un servidor.
pub fn guild_tag_badge(guild_id: u64, hash: &str, size: u32) -> Option<String> {
    hashed_image("guild-tag-badges", guild_id, hash, size)
}

/// Banner de perfil de un usuario (estático: el primer fotograma si es animado).
pub fn banner(user_id: u64, hash: &str, size: u32) -> Option<String> {
    match member_image(user_id, hash, "banners", size) {
        Some(url) => url,
        None => hashed_image("banners", user_id, hash, size),
    }
}

/// Marco de un avatar (PNG con transparencia; quieto).
pub fn decoration(asset: &str, size: u32) -> Option<String> {
    let file = hashed_file(asset, size)?;
    let (_, query) = file.split_once('?')?;
    Some(format!(
        "https://{CDN}/avatar-decoration-presets/{asset}.png?{query}&passthrough=false"
    ))
}

/// Dibujo de una insignia del perfil.
pub fn badge(icon: &str) -> Option<String> {
    hashed_file(icon, 64)?;
    Some(format!("https://{CDN}/badge-icons/{icon}.png"))
}

/// El GIF de un avatar o banner animado a partir de su imagen quieta
/// ([`avatar`], [`banner`]); `None` si no se mueve.
pub fn animated(still: &str) -> Option<String> {
    let (path, query) = still.split_once(".webp?size=")?;
    let size: u32 = query.parse().ok()?;
    let moving = path.rsplit('/').next()?.starts_with("a_");
    moving.then(|| format!("{path}.gif?size={}", size.min(512)))
}

/// Discord only serves powers of two between 16 and 4096.
fn pow2_size(size: u32) -> u32 {
    size.clamp(16, 4096).next_power_of_two()
}

fn hashed_image(path: &str, id: u64, hash: &str, size: u32) -> Option<String> {
    let file = (id != 0).then(|| hashed_file(hash, size))??;
    Some(format!("https://{CDN}/{path}/{id}/{file}"))
}

/// `<hash>.<ext>?size=<n>` de un hash válido.
fn hashed_file(hash: &str, size: u32) -> Option<String> {
    let (hex, ext) = match hash.strip_prefix("a_") {
        Some(hex) => (hex, "webp"), // Vista estática del primer fotograma.
        None => (hash, "png"),
    };
    if hash.len() > 40 || hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let size = pow2_size(size);
    Some(format!("{hash}.{ext}?size={size}"))
}

pub fn emoji(id: u64, animated: bool, size: u32) -> Option<String> {
    if id == 0 {
        return None;
    }
    let ext = if animated { "gif" } else { "webp" };
    let size = pow2_size(size);
    Some(format!("https://{CDN}/emojis/{id}.{ext}?size={size}"))
}

// Comparamos la autoridad literal, sin normalizar mayúsculas, escapes ni credenciales.
fn https_host(url: &str) -> Option<&str> {
    let (authority, _) = url.strip_prefix("https://")?.split_once('/')?;
    if url
        .chars()
        .any(|c| c == '\\' || c.is_control() || c.is_whitespace())
    {
        return None;
    }
    Some(authority.strip_suffix(":443").unwrap_or(authority))
}

pub fn allowed(url: &str) -> bool {
    matches!(https_host(url), Some(CDN | MEDIA))
}

/// Carátulas de Spotify: de donde las baja también el cliente oficial.
const SPOTIFY: &str = "https://i.scdn.co/image/";

/// Imagen de una actividad (`assets.large_image`): portada de Spotify, una
/// externa por el proxy de Discord o un recurso de la aplicación `app`.
pub fn activity_image(asset: &str, app: u64) -> Option<String> {
    let id =
        |s: &str| !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric());
    if let Some(cover) = asset.strip_prefix("spotify:") {
        return id(cover).then(|| format!("{SPOTIFY}{cover}"));
    }
    if let Some(path) = asset.strip_prefix("mp:") {
        let plain = path
            .bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b'\\' | b'?' | b'#'));
        let known = path.starts_with("external/") || path.starts_with("attachments/");
        return (plain && known && path.len() <= 1024 && !path.contains(".."))
            .then(|| format!("https://{MEDIA}/{path}?width=128&height=128"));
    }
    (app != 0
        && !asset.is_empty()
        && asset.len() <= 20
        && asset.bytes().all(|b| b.is_ascii_digit()))
    .then(|| format!("https://{CDN}/app-assets/{app}/{asset}.png?size=128"))
}

/// [`allowed`], plus Discord's external media proxy and Spotify's covers:
/// only for the pictures of an embed or an activity.
pub fn allowed_embed_image(url: &str) -> bool {
    let cover = |id: &str| !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric());
    allowed(url)
        || url.strip_prefix(SPOTIFY).is_some_and(cover)
        || https_host(url).is_some_and(|h| EXTERNAL.contains(&h))
}

/// Miniatura de un GIF de la búsqueda: el proveedor que usa Discord, o
/// Discord mismo. Solo para el selector.
pub fn allowed_gif(url: &str) -> bool {
    allowed_embed_image(url)
        || https_host(url).is_some_and(|h| {
            !h.contains(['@', ':'])
                && [".tenor.com", ".tenor.co", ".klipy.com", ".giphy.com"]
                    .iter()
                    .any(|d| h.ends_with(d))
        })
}

// Reconoce también claves como w%69dth o Width sin recodificar los parámetros
// firmados. `key` es ASCII en minúsculas.
fn query_key_eq(mut raw: &str, key: &str) -> bool {
    for byte in key.bytes() {
        if let Some(rest) = raw.strip_prefix('%') {
            let Some((hex, tail)) = rest.split_at_checked(2) else {
                return false;
            };
            if !u8::from_str_radix(hex, 16).is_ok_and(|b| b.eq_ignore_ascii_case(&byte)) {
                return false;
            }
            raw = tail;
        } else if raw
            .as_bytes()
            .first()
            .is_some_and(|b| b.eq_ignore_ascii_case(&byte))
        {
            // Un byte ASCII: el corte cae en un límite de carácter.
            raw = &raw[1..];
        } else {
            return false;
        }
    }
    raw.is_empty()
}

/// Ajusta al rectángulo máximo sin ampliar el original ni alterar la firma del proxy.
pub fn resized(proxy_url: &str, max_w: u32, max_h: u32, w: u32, h: u32) -> Option<String> {
    let resizes = https_host(proxy_url).is_some_and(|h| h == MEDIA || EXTERNAL.contains(&h));
    if !resizes || [max_w, max_h, w, h].contains(&0) {
        return None;
    }
    // Los productos de dos dimensiones u32 caben en u64, incluso al redondear.
    let [max_w, max_h, w, h] = [max_w, max_h, w, h].map(u64::from);
    let (width, height) = if w <= max_w && h <= max_h {
        (w, h)
    } else if w * max_h >= h * max_w {
        (max_w, ((h * max_w + w / 2) / w).max(1))
    } else {
        (((w * max_h + h / 2) / h).max(1), max_h)
    };

    let (url, fragment) = proxy_url.split_at(proxy_url.find('#').unwrap_or(proxy_url.len()));
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    let mut result = String::with_capacity(proxy_url.len() + 40);
    result.push_str(path);
    result.push('?');
    for field in query.split_terminator('&') {
        let key = field.split_once('=').map_or(field, |(key, _)| key);
        if !query_key_eq(key, "width") && !query_key_eq(key, "height") {
            result.push_str(field);
            result.push('&');
        }
    }
    write!(result, "width={width}&height={height}{fragment}").ok()?;
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_images() {
        assert_eq!(
            decoration("a_1f", 100).unwrap(),
            "https://cdn.discordapp.com/avatar-decoration-presets/a_1f.png?size=128&passthrough=false"
        );
        assert_eq!(
            badge("ee66").unwrap(),
            "https://cdn.discordapp.com/badge-icons/ee66.png"
        );
        assert_eq!((decoration("../x", 64), badge("")), (None, None));
        let gif = |hash: &str| animated(&banner(7, hash, 600).unwrap());
        assert_eq!(
            gif("a_bb").unwrap(),
            "https://cdn.discordapp.com/banners/7/a_bb.gif?size=512"
        );
        assert!(gif("bb").is_none());
    }

    #[test]
    fn activity_images() {
        let cases = [
            ("spotify:ab12", "https://i.scdn.co/image/ab12"),
            (
                "mp:external/Fi-r_m4/https/ejemplo.com/a.png",
                "https://media.discordapp.net/external/Fi-r_m4/https/ejemplo.com/a.png?width=128&height=128",
            ),
            (
                "123",
                "https://cdn.discordapp.com/app-assets/7/123.png?size=128",
            ),
        ];
        for (asset, url) in cases {
            assert_eq!(activity_image(asset, 7).as_deref(), Some(url));
            assert!(allowed_embed_image(url), "{url}");
        }
        for bad in [
            "spotify:../x",
            "spotify:",
            "mp:otro/x",
            "mp:external/../x",
            "mp:external/a b",
            "youtube:x",
            "+5",
            "x",
        ] {
            assert_eq!(activity_image(bad, 7), None, "{bad}");
        }
        assert_eq!(activity_image("123", 0), None);
        assert!(!allowed("https://i.scdn.co/image/ab12"));
        assert!(!allowed_embed_image("https://i.scdn.co/image/a/../b"));
    }

    #[test]
    fn member_images_use_the_guild_path() {
        let r = member_image_ref(9, "a_abc1");
        assert!(is_member_image(&r) && !is_member_image("abc1"));
        assert_eq!(
            avatar(3, &r, 64).as_deref(),
            Some("https://cdn.discordapp.com/guilds/9/users/3/avatars/a_abc1.webp?size=64")
        );
        assert_eq!(
            banner(3, &member_image_ref(9, "ff"), 512).as_deref(),
            Some("https://cdn.discordapp.com/guilds/9/users/3/banners/ff.png?size=512")
        );
        assert!(allowed(&avatar(3, &r, 64).unwrap()));
        for bad in ["g/9/../x", "g/0/abc", "g/x/abc", "g/9/", "g/9", "g/"] {
            assert_eq!(avatar(3, bad, 64), None, "{bad}");
        }
        assert_eq!(avatar(0, &r, 64), None);
    }

    #[test]
    fn gif_hosts() {
        for ok in [
            "https://media.tenor.com/a.gif",
            "https://static.klipy.com/a",
        ] {
            assert!(allowed_gif(ok), "{ok}");
        }
        for bad in [
            "https://eviltenor.com/a",
            "http://media.tenor.com/a",
            "https://x@media.tenor.com/a",
            "https://media.tenor.com.evil.com/a",
        ] {
            assert!(!allowed_gif(bad), "{bad}");
        }
    }

    #[test]
    fn avatar_url_format() {
        assert_eq!(
            avatar(42, "abCD01", 64).as_deref(),
            Some("https://cdn.discordapp.com/avatars/42/abCD01.png?size=64")
        );
        assert_eq!(
            avatar(42, "a_12ab", 64).as_deref(),
            Some("https://cdn.discordapp.com/avatars/42/a_12ab.webp?size=64")
        );
        assert_eq!(
            guild_icon(7, "a_beef", 48).as_deref(),
            Some("https://cdn.discordapp.com/icons/7/a_beef.webp?size=64")
        );
        assert_eq!(
            banner(42, "abc123", 600).as_deref(),
            Some("https://cdn.discordapp.com/banners/42/abc123.png?size=1024")
        );
        assert_eq!(banner(42, "../x", 600), None);
    }

    #[test]
    fn emoji_url_animated_gif() {
        assert_eq!(
            emoji(9, true, 48).as_deref(),
            Some("https://cdn.discordapp.com/emojis/9.gif?size=64")
        );
        assert_eq!(
            emoji(9, false, 48).as_deref(),
            Some("https://cdn.discordapp.com/emojis/9.webp?size=64")
        );
        assert_eq!(emoji(0, true, 48), None);
    }

    #[test]
    fn emoji_size_clamped() {
        for (requested, expected) in [(0, 16), (48, 64), (64, 64), (5000, 4096), (u32::MAX, 4096)] {
            assert!(
                emoji(9, false, requested)
                    .unwrap()
                    .ends_with(&format!("?size={expected}")),
                "{requested}"
            );
        }
    }

    #[test]
    fn resized_replaces_dimension_keys_any_case() {
        let url = "https://media.discordapp.net/x?Width=9&HEIGHT=8&%57idth=7&ex=1";
        assert_eq!(
            resized(url, 400, 300, 800, 400).as_deref(),
            Some("https://media.discordapp.net/x?ex=1&width=400&height=200")
        );
    }

    #[test]
    fn invalid_hash_rejected() {
        assert!(avatar(1, &"f".repeat(40), 64).is_some());
        for hash in [
            "",
            "a_",
            "a_a_ab",
            "ffg",
            "a_../",
            "ab?c",
            "é",
            &"a".repeat(41),
        ] {
            assert_eq!(avatar(1, hash, 64), None, "{hash}");
            assert_eq!(guild_icon(1, hash, 64), None, "{hash}");
        }
        assert_eq!(avatar(0, "abc", 64), None);
        assert_eq!(guild_icon(0, "a_abc", 64), None);
    }

    #[test]
    fn size_clamped_pow2() {
        for (requested, expected) in [(0, 16), (16, 16), (17, 32), (65, 128), (u32::MAX, 4096)] {
            assert!(
                avatar(1, "ff", requested)
                    .unwrap()
                    .ends_with(&format!("?size={expected}"))
            );
        }
    }

    #[test]
    fn embed_images_allow_external_proxy() {
        for url in [
            "https://images-ext-1.discordapp.net/external/abc/https/example.org/a.png",
            "https://images-ext-2.discordapp.net:443/external/x",
            "https://media.discordapp.net/external/x",
        ] {
            assert!(allowed_embed_image(url), "{url}");
        }
        for url in [
            "http://images-ext-1.discordapp.net/external/x",
            "https://images-ext-3.discordapp.net/external/x",
            "https://images-ext-1.discordapp.net.evil.com/x",
            "https://user@images-ext-1.discordapp.net/x",
            "https://IMAGES-EXT-1.discordapp.net/x",
            "https://images-ext-1.discordapp.net/a\\b",
            "https://evil.com/x",
        ] {
            assert!(!allowed_embed_image(url), "{url}");
        }
        // Not for any other download.
        assert!(!allowed("https://images-ext-1.discordapp.net/external/x"));
    }

    #[test]
    fn cdn_allow_list() {
        for url in [
            "https://cdn.discordapp.com/avatars/1/ff.png?size=64",
            "https://media.discordapp.net:443/external/a%2Fb",
            "https://cdn.discordapp.com:443/x",
        ] {
            assert!(allowed(url), "{url}");
        }
        for url in [
            "http://cdn.discordapp.com/x",
            "//cdn.discordapp.com/x",
            "https://evil.com/x",
            "https://cdn.discordapp.com.evil.com/x",
            "https://cdn.discordapp.com@evil.com/x",
            "https://evil.com@cdn.discordapp.com/x",
            "https://user:pass@media.discordapp.net/x",
            "https://@cdn.discordapp.com/x",
            "https://cdn.discordapp.com:80/x",
            "https://media.discordapp.net:4433/x",
            "https://cdn.discordapp.com:/x",
            "https://CDN.discordapp.com/x",
            "https://cdn.discordapp.com./x",
            "https://media。discordapp.net/x",
            "https://cdn.discordapp.com%2Fevil.com/x",
            "https://%63dn.discordapp.com/x",
            "https://cdn.discordapp.com\\@evil.com/x",
            "https://media.discordapp.net/a\\b",
            "https://cdn.disco\trdapp.com/x",
            "https://cdn.discordapp.com/x\r\n",
            "https://media.discordapp.net/\0x",
            " https://cdn.discordapp.com/x",
        ] {
            assert!(!allowed(url), "{url:?}");
        }
    }

    #[test]
    fn resized_keeps_aspect() {
        let url = "https://media.discordapp.net/a.png";
        for (w, h, expected) in [
            (1920, 1080, "width=400&height=225"),
            (600, 900, "width=200&height=300"),
            (16, 9, "width=16&height=9"),
            (1, u32::MAX, "width=1&height=300"),
            (u32::MAX, u32::MAX, "width=300&height=300"),
        ] {
            assert_eq!(
                resized(url, 400, 300, w, h),
                Some(format!("{url}?{expected}"))
            );
        }
        // El proxy de enlaces externos también reduce.
        assert_eq!(
            resized(
                "https://images-ext-1.discordapp.net/external/s/https/x.org/a.png",
                400,
                300,
                1200,
                600
            )
            .as_deref(),
            Some(
                "https://images-ext-1.discordapp.net/external/s/https/x.org/a.png?width=400&height=200"
            )
        );
        assert_eq!(resized(url, 400, 300, 0, 1), None);
        assert_eq!(resized(url, 400, 0, 1, 1), None);
        assert_eq!(resized("https://cdn.discordapp.com/x", 1, 1, 1, 1), None);
        assert_eq!(
            resized("https://media.discordapp.net.evil.com/x", 1, 1, 1, 1),
            None
        );
    }

    #[test]
    fn resized_preserves_signed_query_and_replaces_dimensions() {
        let url =
            "https://media.discordapp.net:443/x?width=5&ex=12&height=1&hm=A%2Fb+c=&width=8#img";
        assert_eq!(
            resized(url, 400, 300, 800, 400).as_deref(),
            Some("https://media.discordapp.net:443/x?ex=12&hm=A%2Fb+c=&width=400&height=200#img")
        );
    }

    #[test]
    fn resized_replaces_encoded_dimension_keys_only() {
        let url = "https://media.discordapp.net/x?w%69dth=9&%68e%69ght=8&%68m=width%3D1&width%ZZ=2";
        assert_eq!(
            resized(url, 400, 300, 800, 400).as_deref(),
            Some("https://media.discordapp.net/x?%68m=width%3D1&width%ZZ=2&width=400&height=200")
        );
    }
}
