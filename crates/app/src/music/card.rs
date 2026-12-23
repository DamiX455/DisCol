//! Tarjeta de canción solicitada al pulsar un enlace de YouTube Music del chat.
use super::{Controller, lock, now_ms};
use crate::{SongPreview, bridge::Pixels, links};
use dl_music::api::read;
use reqwest::Url;
use slint::ComponentHandle;
use std::{cell::Cell, rc::Rc, time::Duration};
use tokio::sync::oneshot;

thread_local! {
    static REQUEST: Cell<Option<oneshot::Sender<()>>> = const { Cell::new(None) };
    static SERIAL: Cell<u64> = const { Cell::new(0) };
}

pub(super) fn connect(c: &Rc<Controller>) {
    let weak = Rc::downgrade(c);
    // El resto de enlaces conserva el controlador y las alertas del chat.
    c.window.on_open_url(move |url| {
        let Some(c) = weak.upgrade() else { return };
        if let Some(id) = links::song(&url)
            && visible(&c, &url)
        {
            show(&c, id, url.to_string());
        } else {
            c.open_url(&url);
        }
    });
    let g = c.window.global::<SongPreview>();
    let weak = c.window.as_weak();
    g.on_close(move || {
        REQUEST.set(None);
        if let Some(w) = weak.upgrade() {
            let g = w.global::<SongPreview>();
            g.set_id(Default::default());
            g.set_art(Default::default());
            g.set_title(Default::default());
            g.on_position(|| -1);
            g.on_external(|| {});
        }
    });
}

fn visible(c: &Controller, url: &str) -> bool {
    let s = c.state.borrow();
    let mut found = false;
    for row in &s.data {
        if row.link_label(url).is_some() {
            return false;
        }
        found |= row.links().any(|u| u == url);
    }
    found
}

fn position(c: &Controller, url: &str) -> Option<i32> {
    let s = c.state.borrow();
    let channel = s.open?;
    let store = lock(&c.store);
    let now = now_ms();
    store.messages(channel).iter().rev().find_map(|m| {
        let ms = links::listening_at(&m.content, url, now)?;
        let id = m.id.to_string();
        s.data.iter().any(|r| r.id == id).then_some(ms)
    })
}

fn show(c: &Rc<Controller>, id: String, url: String) {
    let g = c.window.global::<SongPreview>();
    g.set_id(id.as_str().into());
    g.set_art(Default::default());
    g.set_title(t!("Consultando YouTube Music…").into());
    g.set_together(position(c, &url).is_some());
    let ctrl = Rc::downgrade(c);
    g.on_position(move || {
        ctrl.upgrade()
            .and_then(|c| position(&c, &url))
            .unwrap_or(-1)
    });
    let canonical = format!("https://music.youtube.com/watch?v={id}");
    let external = canonical.clone();
    g.on_external(move || crate::system::open_url(&external));

    let w = c.window.as_weak();
    let (cancel, stop) = oneshot::channel();
    let serial = SERIAL.get().wrapping_add(1);
    SERIAL.set(serial);
    REQUEST.set(Some(cancel));
    if std::thread::Builder::new()
        .name("YouTube oEmbed".into())
        .spawn(move || {
            let result = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()
                .and_then(|rt| {
                    rt.block_on(async {
                        tokio::select! {
                            biased;
                            _ = stop => None,
                            result = fetch(&canonical) => result,
                        }
                    })
                });
            let _ = w.upgrade_in_event_loop(move |w| {
                let g = w.global::<SongPreview>();
                if SERIAL.get() == serial && g.get_id().as_str() == id {
                    REQUEST.set(None);
                    if let Some((title, art)) = result {
                        g.set_title(title.into());
                        if let Some(p) = art {
                            g.set_art(p.image());
                        }
                    } else {
                        g.set_title(t!("Canción de YouTube Music").into());
                    }
                }
            });
        })
        .is_err()
    {
        g.set_title(t!("Canción de YouTube Music").into());
    }
}

fn oembed_url(canonical: &str) -> Option<Url> {
    let mut url = Url::parse("https://www.youtube.com/oembed").ok()?;
    url.query_pairs_mut().append_pair("url", canonical);
    Some(url)
}

// Nunca se inserta el HTML de la respuesta en una vista web.
fn metadata(bytes: &[u8]) -> Option<(String, Option<Url>)> {
    let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    if value["provider_name"] != "YouTube" || value["type"] != "video" {
        return None;
    }
    let title = value["title"].as_str()?.trim();
    let image = value["thumbnail_url"]
        .as_str()
        .and_then(|s| Url::parse(s).ok())
        .filter(|u| {
            u.scheme() == "https"
                && u.host_str() == Some("i.ytimg.com")
                && u.port().is_none()
                && u.username().is_empty()
                && u.password().is_none()
                && u.path().starts_with("/vi/")
        });
    (!title.is_empty()).then(|| (title.chars().take(160).collect(), image))
}

async fn fetch(canonical: &str) -> Option<(String, Option<Pixels>)> {
    let http = crate::tls::client()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(6))
        .build()
        .ok()?;
    crate::guard::contact(
        "https://www.youtube.com",
        t!("Vista previa de YouTube Music"),
    );
    let bytes = read(http.get(oembed_url(canonical)?), 16 * 1024)
        .await
        .ok()?;
    let (title, url) = metadata(&bytes)?;
    let art = async {
        let url = url?;
        crate::guard::contact(url.as_str(), t!("Carátulas de YouTube"));
        let bytes = read(http.get(url), 256 * 1024).await.ok()?;
        let (w, h) = image::ImageReader::new(std::io::Cursor::new(&bytes))
            .with_guessed_format()
            .ok()?
            .into_dimensions()
            .ok()?;
        if w > 640 || h > 640 {
            return None;
        }
        crate::images::decode(&bytes, 72, 72).ok()
    }
    .await;
    Some((title, art))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oembed_only_uses_youtube_metadata() {
        let url = oembed_url("https://music.youtube.com/watch?v=abc").unwrap();
        assert_eq!(
            url.as_str(),
            "https://www.youtube.com/oembed?url=https%3A%2F%2Fmusic.youtube.com%2Fwatch%3Fv%3Dabc"
        );
        let good = br#"{"type":"video","provider_name":"YouTube","title":"Tema","html":"ignored","thumbnail_url":"https://i.ytimg.com/vi/a/hq.jpg"}"#;
        let (title, art) = metadata(good).unwrap();
        assert_eq!(title, "Tema");
        assert_eq!(art.unwrap().path(), "/vi/a/hq.jpg");
        let bad = br#"{"type":"video","provider_name":"YouTube","title":"Tema","thumbnail_url":"https://i.ytimg.com.evil/vi/a/hq.jpg"}"#;
        assert!(metadata(bad).unwrap().1.is_none());
        assert!(metadata(br#"{"provider_name":"Other","title":"Tema","type":"video"}"#).is_none());
    }
}
