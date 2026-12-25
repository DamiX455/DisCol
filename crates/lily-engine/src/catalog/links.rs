//! Enlaces a los servicios comerciales: los que da el catálogo, los de su
//! buscador y los que pega el usuario. Aquí no se pide nada a ninguno.

use lily_proto::{Service, Site, Song};

use crate::net::{encode, host};

/// El buscador del servicio con la canción puesta.
pub fn search(service: Service, text: &str, country: &str) -> String {
    let home = service.home();
    let text = encode(&lily_proto::plain(text, 160), false);
    match service {
        Service::Spotify | Service::Deezer => format!("{home}search/{text}"),
        Service::YoutubeMusic => format!("{home}search?q={text}"),
        Service::AppleMusic => {
            format!("{home}{}/search?term={text}", country.to_ascii_lowercase())
        }
    }
}

/// Un enlace de fuera, si es de uno de los cuatro y se puede abrir tal cual.
pub fn site(url: &str) -> Option<Site> {
    let (service, url) = match host(url)? {
        "open.spotify.com" => (Service::Spotify, url.to_owned()),
        "music.youtube.com" => (Service::YoutubeMusic, url.to_owned()),
        "www.youtube.com" | "youtube.com" => {
            let video = param(url, "v").filter(|_| url.contains("/watch"))?;
            (
                Service::YoutubeMusic,
                format!("https://music.youtube.com/watch?v={video}"),
            )
        }
        "music.apple.com" | "itunes.apple.com" => {
            (Service::AppleMusic, apple(url).unwrap_or(url.to_owned()))
        }
        "www.deezer.com" | "deezer.com" => (
            Service::Deezer,
            url.replacen("https://deezer.com/", "https://www.deezer.com/", 1),
        ),
        _ => return None,
    };
    Site::Outside {
        service,
        url,
        exact: true,
    }
    .clean()
}

/// La página de una canción en Apple Music, sin lo que le cuelga detrás.
pub fn apple(url: &str) -> Option<String> {
    let url = url.replacen("https://itunes.apple.com/", "https://music.apple.com/", 1);
    let (page, _) = url.split_once('?').unwrap_or((&url, ""));
    let song = param(&url, "i").map(|i| format!("?i={i}"));
    page.starts_with(Service::AppleMusic.home())
        .then(|| format!("{page}{}", song.unwrap_or_default()))
}

/// Un parámetro de la dirección que sea un identificador y nada más.
fn param<'a>(url: &'a str, name: &str) -> Option<&'a str> {
    let (_, query) = url.split_once('?')?;
    let query = query.split('#').next()?;
    let value = query
        .split('&')
        .find_map(|p| p.split_once('=').filter(|(k, _)| *k == name))?
        .1;
    id(value)
}

fn id(text: &str) -> Option<&str> {
    let good = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
    (!text.is_empty() && text.len() <= 40 && text.bytes().all(good)).then_some(text)
}

/// Lo que hay en un enlace pegado.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Song,
    Artist,
    Album,
    List,
}

/// Qué es un enlace pegado y cómo lo escribe MusicBrainz. `None`: no es de los
/// que se conocen.
pub fn pasted(text: &str) -> Option<(Kind, Vec<String>)> {
    let text = text.trim();
    if text.contains(char::is_whitespace) || !text.contains('.') || !text.contains('/') {
        return None;
    }
    let url = if text.contains("://") {
        text.to_owned()
    } else {
        format!("https://{text}")
    };
    let server = host(&url)?.to_ascii_lowercase();
    let (_, rest) = url.split_once("://")?;
    let path = rest.split_once('/')?.1;
    let path = path.split(['?', '#']).next()?;
    let mut parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    match server.as_str() {
        "open.spotify.com" => {
            // «intl-es/track/…».
            if parts.first().is_some_and(|p| p.starts_with("intl-")) {
                parts.remove(0);
            }
            let [what, code, ..] = parts[..] else {
                return None;
            };
            let kind = match what {
                "track" => Kind::Song,
                "artist" => Kind::Artist,
                "album" => Kind::Album,
                "playlist" => Kind::List,
                _ => return None,
            };
            let code = id(code)?;
            Some((
                kind,
                vec![format!("https://open.spotify.com/{what}/{code}")],
            ))
        }
        "www.youtube.com" | "youtube.com" | "m.youtube.com" | "music.youtube.com" | "youtu.be" => {
            if parts.first() == Some(&"playlist") {
                return Some((Kind::List, Vec::new()));
            }
            let video = if server == "youtu.be" {
                parts.first().and_then(|v| id(v))
            } else {
                param(&url, "v").filter(|_| parts.first() == Some(&"watch"))
            }?;
            Some((
                Kind::Song,
                vec![
                    format!("https://www.youtube.com/watch?v={video}"),
                    format!("https://music.youtube.com/watch?v={video}"),
                ],
            ))
        }
        "music.apple.com" | "itunes.apple.com" => {
            if parts.contains(&"playlist") {
                return Some((Kind::List, Vec::new()));
            }
            let last = parts.last().and_then(|p| id(p.trim_start_matches("id")))?;
            let country = parts.first().filter(|c| c.len() == 2).unwrap_or(&"us");
            let page =
                |what: &str, code: &str| format!("https://music.apple.com/{country}/{what}/{code}");
            if let Some(song) = param(&url, "i") {
                return Some((Kind::Song, vec![page("song", song)]));
            }
            if parts.contains(&"song") {
                return Some((Kind::Song, vec![page("song", last)]));
            }
            if parts.contains(&"artist") {
                return Some((Kind::Artist, vec![page("artist", last)]));
            }
            parts
                .contains(&"album")
                .then(|| (Kind::Album, vec![page("album", last)]))
        }
        "www.deezer.com" | "deezer.com" => {
            // «es/track/…».
            if parts.first().is_some_and(|p| p.len() == 2) {
                parts.remove(0);
            }
            let [what, code, ..] = parts[..] else {
                return None;
            };
            let kind = match what {
                "track" => Kind::Song,
                "artist" => Kind::Artist,
                "album" => Kind::Album,
                "playlist" => Kind::List,
                _ => return None,
            };
            let code = id(code)?;
            Some((kind, vec![format!("https://www.deezer.com/{what}/{code}")]))
        }
        _ => None,
    }
}

/// El número de Apple de una canción, de cualquiera de sus enlaces.
pub fn apple_id(url: &str) -> Option<&str> {
    if !url.starts_with(Service::AppleMusic.home()) {
        return None;
    }
    let number = param(url, "i").or_else(|| {
        let (page, _) = url.split_once('?').unwrap_or((url, ""));
        page.contains("/song/").then(|| page.rsplit('/').next())?
    })?;
    number.bytes().all(|b| b.is_ascii_digit()).then_some(number)
}

/// Pone en la canción un sitio nuevo: si ya había uno de ese servicio, gana el
/// que lleva a la canción y no a buscarla.
pub fn add(sites: &mut Vec<Site>, new: Site) {
    let Site::Outside { service, exact, .. } = &new else {
        let there = |s: &Site| match (s, &new) {
            (Site::Here { track: a, .. }, Site::Here { track: b, .. })
            | (Site::Preview { track: a }, Site::Preview { track: b }) => a.same(b),
            _ => false,
        };
        // De Apple, un fragmento basta.
        let piece = matches!(new, Site::Preview { .. })
            && sites.iter().any(|s| matches!(s, Site::Preview { .. }));
        if !piece && !sites.iter().any(there) {
            sites.push(new);
        }
        return;
    };
    let old = sites
        .iter_mut()
        .find(|s| matches!(s, Site::Outside { service: other, .. } if other == service));
    match old {
        Some(Site::Outside { exact: true, .. }) => {}
        Some(old) if *exact => *old = new,
        Some(_) => {}
        None => sites.push(new),
    }
}

/// Deja los sitios en orden, sin los servicios que la persona no usa ni los
/// fragmentos si están apagados. A una canción comercial (`sold`) le pone el
/// buscador de los servicios donde no se sabe si está.
pub fn tidy(song: &mut Song, services: &[Service], country: &str, previews: bool, sold: bool) {
    song.sites.retain(|s| match s {
        Site::Here { .. } => true,
        Site::Preview { .. } => previews,
        Site::Outside { service, .. } => services.contains(service),
    });
    if sold {
        let text = format!("{} {}", song.title, song.artist);
        ways(&mut song.sites, &text, services, country);
    }
    order(&mut song.sites);
    song.plays = song.plays();
}

/// Lo mismo para la página de un artista o de un álbum.
pub fn places(sites: &mut Vec<Site>, text: &str, services: &[Service], country: &str) {
    sites.retain(|s| matches!(s, Site::Outside { service, .. } if services.contains(service)));
    ways(sites, text, services, country);
    order(sites);
}

fn ways(sites: &mut Vec<Site>, text: &str, services: &[Service], country: &str) {
    for service in services {
        add(
            sites,
            Site::Outside {
                service: *service,
                url: search(*service, text, country),
                exact: false,
            },
        );
    }
}

fn order(sites: &mut [Site]) {
    sites.sort_by_key(|s| match s {
        Site::Here { .. } => (0, None),
        Site::Preview { .. } => (1, None),
        Site::Outside { service, .. } => (2, Some(*service)),
    });
}

#[cfg(test)]
mod tests {
    use lily_proto::Plays;

    use super::*;

    #[test]
    fn links_from_the_catalog_are_checked() {
        let url = |raw: &str| match site(raw) {
            Some(Site::Outside {
                url, exact: true, ..
            }) => url,
            _ => String::new(),
        };
        assert_eq!(
            url("https://open.spotify.com/track/63OQupATfueTdZMWTxW03A"),
            "https://open.spotify.com/track/63OQupATfueTdZMWTxW03A"
        );
        assert_eq!(
            url("https://www.youtube.com/watch?v=1uYWYWPc9HU&list=x"),
            "https://music.youtube.com/watch?v=1uYWYWPc9HU"
        );
        assert_eq!(
            url("https://itunes.apple.com/gb/song/1109731797?uo=4"),
            "https://music.apple.com/gb/song/1109731797"
        );
        assert_eq!(
            url("https://music.apple.com/us/album/hello/1544494115?i=1544494392&uo=4"),
            "https://music.apple.com/us/album/hello/1544494115?i=1544494392"
        );
        assert_eq!(
            url("https://www.deezer.com/track/138539981"),
            "https://www.deezer.com/track/138539981"
        );
        for bad in [
            "https://tidal.com/track/1",
            "https://open.spotify.com.evil.example/track/1",
            "http://open.spotify.com/track/1",
            "https://www.youtube.com/channel/x",
            "javascript:alert(1)",
        ] {
            assert_eq!(site(bad), None, "{bad}");
        }
    }

    #[test]
    fn pasted_links_are_understood() {
        let one = |raw: &str| {
            let (kind, urls) = pasted(raw).unwrap_or_else(|| panic!("{raw}"));
            (kind, urls.into_iter().next().unwrap_or_default())
        };
        let spotify = "https://open.spotify.com/track/63OQupATfueTdZMWTxW03A";
        for raw in [
            spotify,
            "https://open.spotify.com/intl-es/track/63OQupATfueTdZMWTxW03A?si=abc",
            " open.spotify.com/track/63OQupATfueTdZMWTxW03A ",
        ] {
            assert_eq!(one(raw), (Kind::Song, spotify.into()), "{raw}");
        }
        for raw in [
            "https://youtu.be/1uYWYWPc9HU?t=3",
            "https://m.youtube.com/watch?v=1uYWYWPc9HU",
            "https://music.youtube.com/watch?v=1uYWYWPc9HU&si=x",
        ] {
            let video = "https://www.youtube.com/watch?v=1uYWYWPc9HU";
            assert_eq!(one(raw), (Kind::Song, video.into()), "{raw}");
        }
        assert_eq!(
            one("https://music.apple.com/us/album/hello/1544494115?i=1544494392"),
            (
                Kind::Song,
                "https://music.apple.com/us/song/1544494392".into()
            )
        );
        assert_eq!(
            one("https://music.apple.com/co/album/ok-computer/1097861387").0,
            Kind::Album
        );
        assert_eq!(
            one("https://www.deezer.com/es/artist/399"),
            (Kind::Artist, "https://www.deezer.com/artist/399".into())
        );
        for raw in [
            "https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M",
            "https://www.youtube.com/playlist?list=PLx",
            "https://www.deezer.com/playlist/1",
        ] {
            assert_eq!(pasted(raw).unwrap().0, Kind::List, "{raw}");
        }
        for raw in [
            "karma police",
            "AC/DC",
            "a.b/c d",
            "https://example.com/track/1",
            "https://open.spotify.com/track/../../x",
            "https://open.spotify.com/",
            "https://youtu.be/<script>",
        ] {
            assert!(pasted(raw).is_none(), "{raw}");
        }
    }

    #[test]
    fn every_service_has_a_way_in() {
        for service in Service::ALL {
            let url = search(service, "Aserejé & más \"x\" / Las Ketchup", "US");
            assert!(url.starts_with(service.home()), "{url}");
            let site = Site::Outside {
                service,
                url: url.clone(),
                exact: false,
            };
            assert!(site.clean().is_some(), "{url}");
        }
        let mut song = Song {
            title: "Hello".into(),
            artist: "Adele".into(),
            ..Song::default()
        };
        let exact = site("https://open.spotify.com/track/63OQupATfueTdZMWTxW03A").unwrap();
        tidy(
            &mut song,
            &[Service::Spotify, Service::Deezer],
            "US",
            false,
            true,
        );
        assert!(!song.link(Service::Spotify).unwrap().1);
        add(&mut song.sites, exact);
        assert!(song.link(Service::Spotify).unwrap().1);
        tidy(&mut song, &[Service::Deezer], "US", false, true);
        assert_eq!(song.link(Service::Spotify), None);
        assert_eq!((song.sites.len(), song.plays), (1, Plays::Link));
        assert_eq!(
            apple_id("https://music.apple.com/us/album/hello/1544494115?i=1544494392"),
            Some("1544494392")
        );
        assert_eq!(apple_id("https://music.apple.com/us/song/12"), Some("12"));
        assert_eq!(apple_id("https://music.apple.com/us/album/12"), None);
    }
}
