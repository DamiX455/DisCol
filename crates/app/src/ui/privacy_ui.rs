//! Privacidad en la interfaz: las imágenes difuminadas del chat, y las
//! preguntas de antes de llamar y de abrir un enlace (`crate::guard` y
//! `crate::links`).

use std::cell::RefCell;
use std::rc::Rc;

use dl_core::cdn;
use dl_core::model::ChannelKind;
use dl_core::relationships::RelKind;
use dl_core::text::display_line;
use slint::{ComponentHandle, ModelRc, VecModel};

use super::{Controller, ImageReq, RowData, channel_name, lock, user_name};
use crate::bridge::{ImageKey, url_hash};
use crate::guard::{self, Blur};
use crate::links::{self, Verdict};
use crate::{Privacy, TrustRow};

/// Lado de la imagen que se pide para difuminarla: en ella ya no se
/// distingue nada.
const TINY: u32 = 32;
/// Mensajes destapados que se recuerdan en una conversación.
const MAX_REVEALED: usize = 200;

#[path = "identity.rs"]
mod identity;
pub(super) use identity::{clear as clear_avatars, dm_warning, remember_avatar, warning};

#[derive(Clone, Copy)]
struct Before {
    deaf: bool,
    playing: bool,
}
thread_local! {
    static BEFORE: std::cell::Cell<Option<Before>> = const {std::cell::Cell::new(None)};
}
pub(super) fn panic_key(c: &Controller) {
    if guard::hidden() {
        c.show_window();
        return;
    }
    let music = c.window.global::<crate::DiscolFy>();
    let before = Before {
        deaf: c.panel.borrow().deaf,
        playing: music.get_playing(),
    };
    BEFORE.set(Some(before));
    guard::PANIC.store(true, std::sync::atomic::Ordering::Relaxed);
    super::hotkeys::lock_mic(c);
    c.command(crate::bridge::UiCommand::SetMute(true));
    c.command(crate::bridge::UiCommand::SetDeaf(true));
    {
        let mut p = c.panel.borrow_mut();
        p.mute = true;
        p.deaf = true;
    }
    c.stop_ring(None);
    super::call_view::close_overlay();
    c.balloon_timer.stop();
    *c.balloons.borrow_mut() = Default::default();
    // Con el atajo local y sin bandeja debe quedar una vía para volver.
    if crate::tray::active() {
        let _ = c.window.hide();
    } else {
        c.window.window().set_minimized(true);
    }
    c.revoke_video();
    if before.playing {
        music.invoke_command("panic-pause".into(), 0, Default::default());
    }
    #[cfg(windows)]
    crate::tray::dismiss_balloons();
    c.release_rows();
}

pub(super) fn restore(c: &Controller) {
    let Some(before) = BEFORE.take() else { return };
    guard::PANIC.store(false, std::sync::atomic::Ordering::Relaxed);
    c.panel.borrow_mut().deaf = before.deaf;
    c.command(crate::bridge::UiCommand::SetDeaf(before.deaf));
    if before.playing {
        c.window.global::<crate::DiscolFy>().invoke_command(
            "panic-resume".into(),
            0,
            Default::default(),
        );
    }
    c.refresh_voice();
}

enum Ask {
    /// Canal al que se llama y a quién se recuerda (persona o grupo).
    Call(u64, u64),
    Link(String),
}

thread_local! {
    static ASK: RefCell<Option<Ask>> = const { RefCell::new(None) };
    static REVEALED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

pub(super) fn connect(ctrl: &Rc<Controller>) {
    BEFORE.take();
    guard::PANIC.store(false, std::sync::atomic::Ordering::Relaxed);
    identity::clear();
    ASK.take();
    REVEALED.take();
    let g = ctrl.window.global::<Privacy>();
    let weak = Rc::downgrade(ctrl);
    let with = move |f: &dyn Fn(&Controller)| {
        if let Some(c) = weak.upgrade() {
            f(&c);
        }
    };
    let on = with.clone();
    g.on_set(move |what, v| on(&|c| set(c, &what, v)));
    let on = with.clone();
    g.on_forget(move |what, id| on(&|c| forget(c, &what, &id)));
    let on = with.clone();
    g.on_answer(move |go, remember| on(&|c| answer(c, go, remember)));
    let on = with.clone();
    g.on_trust_identity(move |id| {
        on(&|c| {
            if let Ok(id) = id.parse::<u64>() {
                guard::change(|p| p.trust_identity(id));
                c.window.global::<Privacy>().set_card_warning(false);
                dm_warning(c);
            }
        })
    });
    g.on_reveal(move |id| with(&|c| reveal(c, &id)));
    fill(ctrl);
}

// ------------------------------------------------------------------ ajustes

fn fill(c: &Controller) {
    let p = guard::get();
    let g = c.window.global::<Privacy>();
    g.set_blur(p.blur as i32);
    g.set_strip(p.strip);
    g.set_clean_cache(p.clean_cache);
    g.set_ask_call(p.ask_call);
    g.set_ask_link(p.ask_link);
    g.set_phishing(p.phishing);
    g.set_detect(p.identities);
    g.set_reports(p.reports);
    g.set_connections(p.connections);
    g.set_trusted_count(p.trusted.len() as i32);
    let people: Vec<TrustRow> = {
        let s = lock(&c.store);
        let name = |id: u64| {
            user_name(&s, None, None, id)
                .or_else(|| {
                    let r = s.relations().all().iter().find(|r| r.id == id)?;
                    Some(display_line(r.name()))
                })
                .or_else(|| channel_name(&s, id))
                .unwrap_or_else(|| id.to_string())
        };
        let row = |&id: &u64| TrustRow {
            id: slint::format!("{id}"),
            name: name(id).into(),
        };
        p.people.iter().map(row).collect()
    };
    g.set_people(ModelRc::new(VecModel::from(people)));
    let domains: Vec<TrustRow> = p
        .domains
        .iter()
        .map(|d| TrustRow {
            id: d.as_str().into(),
            name: d.as_str().into(),
        })
        .collect();
    g.set_domains(ModelRc::new(VecModel::from(domains)));
}

fn set(c: &Controller, what: &str, v: i32) {
    let g = c.window.global::<Privacy>();
    match what {
        "load" => {
            g.set_report(guard::report().into());
            g.set_log(guard::services().into());
            return fill(c);
        }
        "refresh" => return g.set_log(guard::services().into()),
        "erase" => {
            if guard::erase() {
                g.set_report(Default::default())
            } else {
                c.show_error(t!("No se pudo borrar el informe."));
            }
            return;
        }
        "copy" => {
            #[cfg(windows)]
            if !crate::system::native_hwnd(c.window.window())
                .is_some_and(|owner| crate::clipboard::put_text(owner, &g.get_report()))
            {
                c.show_error(t!("No se pudo copiar el informe."));
            }
            return;
        }
        "issue" => {
            crate::system::open_url("https://github.com/DamiX455/DisCol/issues/new");
            return;
        }
        _ => {}
    }
    let on = v != 0;
    guard::change(|p| match what {
        "detect" => p.identities = on,
        "reset-identities" => p.trusted.clear(),
        "reports" => p.reports = on,
        "connections" => p.connections = on,
        "blur" => p.blur = Blur::from_index(v),
        "strip" => p.strip = on,
        "cache" => p.clean_cache = on,
        "call" => p.ask_call = on,
        "link" => p.ask_link = on,
        "phishing" => p.phishing = on,
        _ => {}
    });
    fill(c);
    guard::configure(&guard::get());
    if what == "connections" {
        g.set_log(guard::services().into());
    }
    if matches!(what, "detect" | "reset-identities") {
        if !on && what == "detect" {
            identity::clear();
            g.set_card_warning(false);
        }
        dm_warning(c);
        super::card::images_changed(c);
    }
    if what == "blur" {
        // Lo que ya estaba nítido deja de estarlo en memoria.
        let sharp: Vec<ImageKey> = {
            let st = c.state.borrow();
            let pictures = st.data.iter().flat_map(|r| r.images());
            pictures
                .map(|r| &r.key)
                .filter(|k| {
                    matches!(
                        k,
                        ImageKey::Attachment(..) | ImageKey::EmbedThumb(..) | ImageKey::Blur(..)
                    )
                })
                .cloned()
                .collect()
        };
        let mut cache = c.images.borrow_mut();
        for k in &sharp {
            cache.remove(k);
        }
        drop(cache);
        REVEALED.take();
        c.refresh_messages();
        c.reask();
    }
}

fn forget(c: &Controller, what: &str, id: &str) {
    guard::change(|p| {
        if what == "person" {
            p.people.retain(|x| x.to_string() != id);
        } else {
            p.domains.retain(|d| d != id);
        }
    });
    fill(c);
}

// ----------------------------------------------------------------- imágenes

/// La petición de la versión difuminada de `r`: otra imagen, diminuta. La
/// nítida no se llega a pedir.
fn blurred(r: &ImageReq) -> ImageReq {
    let side = |n: u32| u16::try_from(n).unwrap_or(u16::MAX);
    ImageReq {
        key: ImageKey::Blur(url_hash(&r.url), side(r.w), side(r.h)),
        url: cdn::resized(&r.url, TINY, TINY, r.w, r.h).unwrap_or_else(|| r.url.clone()),
        w: r.w,
        h: r.h,
    }
}

fn cover(rows: &mut [RowData], blur: Blur, friend: &dyn Fn(u64) -> bool, revealed: &[String]) {
    for r in rows {
        if !blur.applies(r.mine, friend(r.author_id)) {
            continue;
        }
        let shown = revealed.contains(&r.id);
        for a in &mut r.attachments {
            let Some(req) = &a.image else { continue };
            // Los stickers los pone Discord.
            if req
                .url
                .starts_with("https://media.discordapp.net/stickers/")
            {
                continue;
            }
            if shown {
                // Quien la destapó ya aceptó verla.
                a.spoiler = false;
                continue;
            }
            a.image = Some(blurred(req));
            a.blurred = true;
            a.gif.clear();
        }
        for e in &mut r.embeds {
            if shown || (e.thumb.is_none() && e.big.is_none()) {
                continue;
            }
            e.thumb = e.thumb.as_ref().map(blurred);
            e.big = e.big.as_ref().map(blurred);
            e.blurred = true;
        }
    }
}

/// Difumina lo que toque de las filas, ya colocadas en su mosaico.
pub(super) fn blur_rows(c: &Controller, rows: &mut [RowData]) {
    let blur = guard::blur();
    if blur == Blur::Never {
        return;
    }
    let s = lock(&c.store);
    let all = s.relations().all();
    let friend = |id: u64| all.iter().any(|r| r.id == id && r.kind == RelKind::Friend);
    REVEALED.with_borrow(|shown| cover(rows, blur, &friend, shown));
}

pub(super) fn conversation_changed() {
    REVEALED.take();
}

/// Un clic en una imagen difuminada: las del mensaje se piden nítidas y las
/// borrosas se sueltan.
fn reveal(c: &Controller, id: &str) {
    REVEALED.with_borrow_mut(|r| {
        if !r.iter().any(|x| x == id) {
            if r.len() == MAX_REVEALED {
                r.remove(0);
            }
            r.push(id.to_owned());
        }
    });
    let old: Vec<ImageKey> = {
        let st = c.state.borrow();
        let row = st.data.iter().find(|r| r.id == id);
        row.into_iter()
            .flat_map(|r| r.images())
            .map(|r| r.key.clone())
            .filter(|k| matches!(k, ImageKey::Blur(..)))
            .collect()
    };
    let mut cache = c.images.borrow_mut();
    for k in &old {
        cache.remove(k);
    }
    drop(cache);
    c.refresh_messages();
    c.request_rows(&[id.to_owned()]);
}

// ----------------------------------------------------------------- llamadas

/// Antes de llamar al MD abierto. `true`: se preguntó y la respuesta sigue
/// el camino; `false`: que llame ya.
pub(super) fn ask_call(c: &Controller) -> bool {
    let Some(ch) = c.state.borrow().open else {
        return false;
    };
    if c.panel.borrow().channel == Some(ch) {
        return false;
    }
    let p = guard::get();
    if !p.ask_call {
        return false;
    }
    let (who, name) = {
        let s = lock(&c.store);
        let Some(dm) = s.dm(ch) else { return false };
        let who = match dm.kind {
            ChannelKind::Dm => dm.recipients().first().map_or(ch, |u| u.id),
            _ => ch,
        };
        (who, display_line(&dm.name))
    };
    if p.people.contains(&who) {
        return false;
    }
    ASK.set(Some(Ask::Call(ch, who)));
    let g = c.window.global::<Privacy>();
    g.set_name(name.into());
    g.set_reason("".into());
    g.set_ask("call".into());
    true
}

// ------------------------------------------------------------------ enlaces

// Indicadores históricos de la campaña Nitro analizada por Malwarebytes.
// https://www.malwarebytes.com/blog/news/2021/11/this-steam-phish-baits-you-with-free-discord-nitro
const SEED: &[&str] = &[
    "1nitro.club",
    "appnitro-discord.com",
    "asstralissteam.org.ru",
    "discord-steam-promo.com",
    "discordgifte.com",
    "dicsord-ticket.com",
    "discord-appnitro.com",
    "ds-nitro.com",
    "nitro-discordapp.com",
    "nitrodsgiveways.com",
    "steam-nitro.online",
];

fn listed(host: &str, signed: Option<&[String]>) -> bool {
    let matches = |domain: &str| {
        host.strip_suffix(domain)
            .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with('.'))
    };
    match signed {
        Some(domains) => domains.iter().any(|d| matches(d)),
        None => SEED.iter().any(|d| matches(d)),
    }
}

#[test]
fn phishing_checks_host_boundaries_and_replaces_old_entries() {
    let host = links::host("https://discord.com@CDN.DiscordGifTe.com./gift").unwrap();
    assert!(listed(&host, None));
    assert!(!listed("notdiscordgifte.com", None));
    assert!(!listed("discordgifte.com.example", None));
    let update = [String::from("fake.example")];
    assert!(listed("sub.fake.example", Some(&update)));
    assert!(!listed(&host, Some(&update)));
}

/// Abre `url` en el navegador, preguntando si no se conoce a dónde va.
/// `label`: el texto con el que se ve, si no es la propia dirección.
pub(super) fn open_link(c: &Controller, url: &str, label: &str) {
    let p = guard::get();
    let host = links::host(url).unwrap_or_default();
    let danger = p.phishing
        && !host.is_empty()
        && listed(&host, crate::plugins::phishing_domains().as_deref());
    let verdict = if p.ask_link {
        links::check(url, label, &p.domains)
    } else {
        Verdict::Trusted
    };
    let reason = if danger {
        t!("Este dominio figura en la lista local de phishing.")
    } else {
        match verdict {
            Verdict::Trusted => {
                crate::system::open_url(url);
                return;
            }
            Verdict::Unknown => "",
            Verdict::Suspicious(r) => r.text(),
        }
    };
    let g = c.window.global::<Privacy>();
    g.set_readable(links::readable(&host).into());
    g.set_name(host.into());
    g.set_url(url.into());
    g.set_reason(reason.into());
    g.set_ask("link".into());
    ASK.set(Some(Ask::Link(url.to_owned())));
}

fn answer(c: &Controller, go: bool, remember: bool) {
    c.window.global::<Privacy>().set_ask("".into());
    let Some(ask) = ASK.take().filter(|_| go) else {
        return;
    };
    match ask {
        Ask::Call(ch, who) => {
            if remember {
                guard::change(|p| p.trust_person(who));
            }
            if c.state.borrow().open == Some(ch) {
                c.start_call();
            }
        }
        Ask::Link(url) => {
            if remember && let Some(host) = links::host(&url) {
                guard::change(|p| p.trust_domain(&host));
            }
            crate::system::open_url(&url);
        }
    }
    if remember {
        fill(c);
    }
}

/// Para las capturas: un ajuste, una pregunta, una respuesta o destapar.
#[cfg(feature = "mock")]
#[allow(dead_code)]
pub fn privacy_script(what: &str, arg: &str, n: i32) {
    let Some(c) = super::current() else { return };
    match what {
        "dial" => c.window.invoke_start_call(),
        "open" => {
            let (url, label) = arg.split_once('|').unwrap_or((arg, ""));
            open_link(&c, url, label);
        }
        "answer" => answer(&c, n & 1 != 0, n & 2 != 0),
        "reveal" => reveal(&c, arg),
        "person" => {
            guard::change(|p| p.trust_person(arg.parse().unwrap_or(0)));
            fill(&c);
        }
        "domain" => {
            guard::change(|p| p.trust_domain(arg));
            fill(&c);
        }
        what => set(&c, what, n),
    }
}

#[cfg(test)]
mod tests {
    use super::super::{AttachmentData, EmbedData};
    use super::*;

    fn req(url: &str) -> ImageReq {
        ImageReq {
            key: ImageKey::Attachment(1, 400, 300),
            url: url.into(),
            w: 400,
            h: 300,
        }
    }

    fn row(id: &str, author: u64, mine: bool) -> RowData {
        let photo = "https://media.discordapp.net/attachments/1/2/a.png?ex=1&width=400&height=300";
        let mut r = super::super::tests::row(id, "hola");
        r.id = id.into();
        r.author_id = author;
        r.mine = mine;
        r.attachments = vec![
            AttachmentData {
                image: Some(req(photo)),
                spoiler: true,
                gif: vec!["x".into()],
                ..Default::default()
            },
            AttachmentData {
                image: Some(req("https://media.discordapp.net/stickers/5.png?size=160")),
                ..Default::default()
            },
            AttachmentData::default(),
        ];
        r.embeds = vec![EmbedData {
            big: Some(req(photo)),
            ..Default::default()
        }];
        r
    }

    #[test]
    fn strangers_are_covered_and_the_sharp_url_is_not_asked() {
        let mut rows = [
            row("1", 5, false),
            row("2", 6, false),
            row("3", 7, true),
            row("4", 6, false),
        ];
        let before = rows.clone();
        cover(&mut rows, Blur::Strangers, &|id| id == 5, &["4".into()]);
        assert_eq!(rows[0], before[0], "un amigo");
        assert_eq!(rows[2], before[2], "lo mío");
        let a = &rows[1].attachments[0];
        assert!(a.blurred && a.gif.is_empty() && a.spoiler);
        let img = a.image.as_ref().unwrap();
        assert!(matches!(img.key, ImageKey::Blur(_, 400, 300)));
        assert_eq!((img.w, img.h), (400, 300));
        assert!(img.url.contains("width=32&height=24"), "{}", img.url);
        assert!(!img.url.contains("width=400"));
        assert!(rows[1].embeds[0].blurred);
        assert!(!rows[1].attachments[1].blurred, "un sticker");
        assert!(!rows[1].attachments[2].blurred);
        // Destapado: nítido y sin la tapa de spoiler.
        let a = &rows[3].attachments[0];
        assert!(!a.blurred && !a.spoiler && a.image == before[3].attachments[0].image);
    }
}
