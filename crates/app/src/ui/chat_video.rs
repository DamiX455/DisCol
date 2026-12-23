//! Los enlaces externos son datos hasta que se pulsa reproducir. La miniatura
//! solo pasa por la caché de imágenes de Discord, como el resto de la fila.
use super::*;
use crate::ChatVideo;
use slint::{Image, Rgb8Pixel, SharedPixelBuffer};
use std::{
    io,
    sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[path = "../../../video-helper/src/play_wire.rs"]
mod wire;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Video = 1,
    Loop = 2,
    Browser = 3,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Clip {
    pub kind: Kind,
    pub duration: u32,
}

pub fn clock(s: u32) -> String {
    format!("{}:{:02}", s / 60, s % 60)
}
fn extension(s: &str) -> bool {
    s.split(['?', '#'])
        .next()
        .and_then(|p| p.rsplit_once('.'))
        .is_some_and(|(_, ext)| {
            ["mp4", "mov", "m4v", "webm"]
                .iter()
                .any(|v| ext.eq_ignore_ascii_case(v))
        })
}
fn safe(url: &str) -> bool {
    web_url_ok(url)
        && wire::valid_url(url)
        && reqwest::Url::parse(url)
            .is_ok_and(|u| u.has_host() && u.username().is_empty() && u.password().is_none())
}
fn dimensions(w: Option<u32>, h: Option<u32>) -> (u32, u32) {
    if w.unwrap_or(0) == 0 || h.unwrap_or(0) == 0 {
        (400, 225)
    } else {
        attachment_box(w, h, IMAGE_BOX)
    }
}
pub fn attachment(a: &Attachment) -> Option<AttachmentData> {
    if !(a
        .content_type
        .as_deref()
        .is_some_and(|s| s.get(..6).is_some_and(|t| t.eq_ignore_ascii_case("video/")))
        || extension(&a.filename)
        || extension(&a.url))
    {
        return None;
    }
    let url = [&a.url, &a.proxy_url]
        .into_iter()
        .find(|u| cdn::allowed(u) && safe(u))?;
    let (w, h) = dimensions(a.width, a.height);
    let proxy = if cdn::allowed(&a.proxy_url) {
        &a.proxy_url
    } else {
        url
    };
    let src = proxy.replacen(
        "https://cdn.discordapp.com/",
        "https://media.discordapp.net/",
        1,
    );
    let image = cdn::resized(&src, w, h, w, h).map(|s| {
        let mut url = s.split('#').next().unwrap_or_default().to_owned();
        url.push_str("&format=webp");
        ImageReq {
            key: ImageKey::Attachment(a.id, side_key(w), side_key(h)),
            url,
            w,
            h,
        }
    });
    Some(AttachmentData {
        clip: Some(Clip {
            kind: Kind::Video,
            duration: a.voice_ms.map_or(0, |ms| (ms + 500) / 1000),
        }),
        name: display_line(&a.filename),
        url: url.to_string(),
        size: format_size(a.size),
        image,
        spoiler: a.filename.starts_with("SPOILER_"),
        ..Default::default()
    })
}

fn embed(e: &Embed) -> Option<(&str, Kind)> {
    let page = e.url.as_deref().filter(|u| safe(u));
    if let Some(v) = &e.video {
        let gif = e.kind.as_deref() == Some("gifv");
        let direct = v.url.as_deref().filter(|u| safe(u) && extension(u));
        let proxy = v.proxy_url.as_deref().filter(|u| {
            safe(u) && cdn::allowed_embed_image(u) && (extension(u) || direct.is_some())
        });
        if let Some(u) = proxy.or(direct) {
            return Some((u, if gif { Kind::Loop } else { Kind::Video }));
        }
        return page
            .or_else(|| v.url.as_deref().filter(|u| safe(u)))
            .map(|u| {
                (
                    u,
                    if extension(u) {
                        Kind::Video
                    } else {
                        Kind::Browser
                    },
                )
            });
    }
    page.and_then(|u| {
        if extension(u) {
            Some((u, Kind::Video))
        } else if e.kind.as_deref() == Some("video")
            || reqwest::Url::parse(u).ok().is_some_and(|p| {
                matches!(
                    p.host_str(),
                    Some("youtu.be" | "youtube.com" | "www.youtube.com" | "m.youtube.com")
                )
            })
        {
            Some((u, Kind::Browser))
        } else {
            None
        }
    })
}
pub(super) fn add_links(
    m: &Message,
    spans: &messages::Spans,
    items: &mut Vec<AttachmentData>,
    cards: &mut Vec<EmbedData>,
) {
    for (i, e) in m.embeds.iter().take(MAX_EMBEDS_SHOWN).enumerate() {
        let gif = chat_gif::embed_sources(e);
        if !gif.is_empty() {
            let card = std::mem::take(&mut cards[i]);
            items.push(gif_item(m.id, i as u8, e, card, gif));
            continue;
        }
        // Un enlace a una foto: la foto, sin tarjeta.
        if e.kind.as_deref() == Some("image")
            && (cards[i].big.is_some() || cards[i].thumb.is_some())
        {
            let card = std::mem::take(&mut cards[i]);
            items.push(gif_item(m.id, i as u8, e, card, gif));
            continue;
        }
        let Some((url, kind)) = embed(e) else {
            continue;
        };
        let card = &mut cards[i];
        let video = e.video.as_deref();
        let (w, h) = dimensions(video.and_then(|v| v.width), video.and_then(|v| v.height));
        let image = [&e.thumbnail, &e.image]
            .into_iter()
            .flatten()
            .find_map(|img| {
                let u = img.proxy_url.as_deref()?;
                boxed_req(
                    |w, h| ImageKey::EmbedThumb(m.id, i as u8, crate::bridge::url_hash(u), w, h),
                    u,
                    Some(w),
                    Some(h),
                    IMAGE_BOX,
                    cdn::allowed_embed_image,
                )
            });
        card.big = None;
        card.thumb = None;
        items.push(AttachmentData {
            clip: Some(Clip {
                kind,
                duration: video.map_or(0, |v| v.duration),
            }),
            name: if card.title.is_empty() {
                t!("Vídeo").to_owned()
            } else {
                card.title.clone()
            },
            size: String::new(),
            url: url.to_owned(),
            image,
            ..Default::default()
        });
    }
    cards.retain(|c| {
        !c.title.is_empty()
            || !c.provider.is_empty()
            || !c.spans.is_empty()
            || c.big.is_some()
            || c.thumb.is_some()
    });
    for (_, u) in spans
        .iter()
        .filter(|(kind, u)| *kind == "link" && extension(u) && safe(u))
        .take(MAX_EMBEDS_SHOWN)
    {
        if items.iter().any(|a| a.url == *u)
            || m.embeds.iter().take(MAX_EMBEDS_SHOWN).any(|e| {
                e.url.as_deref() == Some(u)
                    || e.video
                        .as_ref()
                        .is_some_and(|v| v.url.as_deref() == Some(u))
            })
        {
            continue;
        }
        items.push(AttachmentData {
            clip: Some(Clip {
                kind: Kind::Video,
                duration: 0,
            }),
            name: t!("Vídeo").into(),
            url: u.clone(),
            ..Default::default()
        });
    }
}

/// Un GIF que se mueve solo (su imagen fija y de dónde bajarlo) o la foto de
/// un enlace (`gif` vacío). Sin tarjeta, como en Discord.
fn gif_item(
    message: u64,
    index: u8,
    e: &Embed,
    card: EmbedData,
    gif: Vec<String>,
) -> AttachmentData {
    let picture = [&e.thumbnail, &e.image]
        .into_iter()
        .flatten()
        .find(|i| i.proxy_url.is_some());
    let video = e.video.as_deref();
    let size = |w: Option<u32>, h: Option<u32>| w.zip(h).filter(|s| s.0 > 0 && s.1 > 0);
    let natural = picture
        .and_then(|i| size(i.width, i.height))
        .or_else(|| video.and_then(|v| size(v.width, v.height)));
    let (w, h) = natural.unzip();
    let (bw, bh) = dimensions(w, h);
    let image = picture.and_then(|i| {
        let url = i.proxy_url.as_deref()?;
        let key = |w, h| ImageKey::EmbedThumb(message, index, crate::bridge::url_hash(url), w, h);
        match chat_gif::still(url, w.unwrap_or(0), h.unwrap_or(0)) {
            Some(url) => Some(ImageReq {
                key: key(side_key(bw), side_key(bh)),
                url,
                w: bw,
                h: bh,
            }),
            None => boxed_req(
                key,
                url,
                Some(w.unwrap_or(bw)),
                Some(h.unwrap_or(bh)),
                IMAGE_BOX,
                cdn::allowed_embed_image,
            ),
        }
    });
    AttachmentData {
        name: if card.title.is_empty() {
            if gif.is_empty() { t!("Imagen") } else { "GIF" }.to_owned()
        } else {
            card.title
        },
        url: card.url,
        // Sin imagen fija también se reserva su caja.
        image: image.or_else(|| {
            Some(ImageReq {
                key: ImageKey::EmbedThumb(message, index, 0, side_key(bw), side_key(bh)),
                url: String::new(),
                w: bw,
                h: bh,
            })
        }),
        gif,
        ..Default::default()
    }
}

/// app_mock: reproduce el último vídeo por enlace del canal abierto.
#[cfg(feature = "mock")]
#[allow(dead_code)] // solo la app falsa
pub fn clip_script() {
    let Some(c) = current() else { return };
    let found = c.state.borrow().data.iter().rev().find_map(|r| {
        let i = r.attachments.iter().rposition(|a| a.clip.is_some())?;
        Some((r.id.clone(), i))
    });
    if let Some((id, i)) = found {
        c.window
            .global::<ChatVideo>()
            .invoke_start(id.as_str().into(), i as i32);
    }
}

fn guard<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}
struct Frame {
    pixels: Option<SharedPixelBuffer<Rgb8Pixel>>,
    position: u32,
    duration: u32,
}
struct Player {
    _timer: Timer,
    _cancel: tokio::sync::oneshot::Sender<()>,
    requests: Arc<Mutex<[u32; 4]>>,
    url: String,
    last_seen: Instant,
}
thread_local! {static ACTIVE:RefCell<Option<Player>>=const{RefCell::new(None)};}

pub(super) fn stop(c: &Controller) {
    if ACTIVE.take().is_none() {
        return;
    }
    let g = c.window.global::<ChatVideo>();
    if g.get_full() {
        c.window.window().set_fullscreen(c.window.get_video_full());
    }
    g.set_full(false);
    g.set_frame(Image::default());
    g.set_message("".into());
    g.set_notice("".into());
    g.set_name("".into());
}

pub(super) fn connect(c: &Rc<Controller>) {
    let g = c.window.global::<ChatVideo>();
    let weak = Rc::downgrade(c);
    g.on_start(move |id, index| {
        let Some(c) = weak.upgrade() else { return };
        let item = panes::any_row(&c, &|r| {
            (r.id == id.as_str()).then(|| r.attachments.get(index as usize).cloned())?
        });
        if let Some(a) = item
            && let Some(clip) = a.clip
            && safe(&a.url)
        {
            stop(&c);
            if clip.kind == Kind::Browser {
                c.open_url(&a.url);
                return;
            }
            start(&c, id, index, a, clip);
        }
    });
    g.on_seen(|| {
        ACTIVE.with_borrow_mut(|a| {
            if let Some(p) = a {
                p.last_seen = Instant::now()
            }
        })
    });
    let weak = Rc::downgrade(c);
    g.on_control(move |cmd, value| {
        let Some(c) = weak.upgrade() else { return };
        if cmd == "stop" {
            stop(&c);
            return;
        }
        let g = c.window.global::<ChatVideo>();
        ACTIVE.with_borrow(|a| {
            let Some(p) = a else { return };
            let mut r = guard(&p.requests);
            match cmd.as_str() {
                "pause" => {
                    r[0] ^= 1;
                    g.set_paused(r[0] & 1 != 0);
                }
                "volume" => {
                    let vol = value.clamp(0., 100.) as u32;
                    r[1] = vol;
                    g.set_volume(vol as i32);
                }
                "seek" => {
                    r[2] = (value.clamp(0., 1.) * g.get_length() as f32) as u32;
                }
                "full" => {
                    let on = !g.get_full();
                    g.set_full(on);
                    c.window
                        .window()
                        .set_fullscreen(on || c.window.get_video_full());
                }
                "open" => c.open_url(&p.url),
                "download" => download(&c, p.url.clone()),
                _ => {}
            }
        });
    });
}
fn start(c: &Rc<Controller>, message: SharedString, index: i32, a: AttachmentData, clip: Clip) {
    let g = c.window.global::<ChatVideo>();
    g.set_message(message);
    g.set_index(index);
    g.set_name(a.name.into());
    g.set_notice(t!("Cargando vídeo…").into());
    g.set_paused(false);
    g.set_silent(clip.kind == Kind::Loop);
    g.set_position(0);
    g.set_time(format!("0:00 / {}", clock(clip.duration)).into());
    g.set_length(clip.duration.saturating_mul(1000).min(i32::MAX as u32) as i32);
    g.set_failed(false);
    let (w, h) = a.image.as_ref().map_or((400, 225), |r| (r.w, r.h));
    let bounds = (w << 16) | h;
    let requests = Arc::new(Mutex::new([
        if clip.kind == Kind::Loop { 2 } else { 0 },
        g.get_volume() as u32,
        wire::END,
        bounds,
    ]));
    let (tx, rx) = sync_channel(1);
    let (cancel, mut closed) = tokio::sync::oneshot::channel();
    let url = a.url.clone();
    let req = requests.clone();
    let _ = std::thread::Builder::new()
        .name("vídeo-chat".into())
        .spawn(move || {
            // Un solo job, incluso al cambiar de vídeo mientras arranca el anterior.
            static SINGLE: Mutex<()> = Mutex::new(());
            let _guard = guard(&SINGLE);
            if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                rt.block_on(async {
                    tokio::select! {
                        biased;
                        _=&mut closed=>{},
                        _=play(&url,req,tx)=>{}
                    }
                });
            }
        });
    let timer = Timer::default();
    let weak = Rc::downgrade(c);
    timer.start(TimerMode::Repeated, Duration::from_millis(33), move || {
        if let Some(c) = weak.upgrade() {
            tick(&c, &rx, bounds)
        }
    });
    ACTIVE.set(Some(Player {
        _timer: timer,
        _cancel: cancel,
        requests,
        url: a.url,
        last_seen: Instant::now(),
    }));
}
fn tick(c: &Controller, rx: &Receiver<Frame>, bounds: u32) {
    let g = c.window.global::<ChatVideo>();
    let visible = ACTIVE.with_borrow(|a| {
        a.as_ref().is_some_and(|p| {
            guard(&p.requests)[3] = if g.get_full() {
                (1280 << 16) | 720
            } else {
                bounds
            };
            let id = g.get_message();
            let index = g.get_index() as usize;
            let current = panes::any_row(c, &|r| {
                let a = (r.id == id.as_str()).then(|| r.attachments.get(index))??;
                (a.url == p.url).then_some(())
            })
            .is_some();
            current && (g.get_full() || p.last_seen.elapsed() < Duration::from_millis(750))
        })
    });
    if !visible || !c.visible.get() || c.window.window().is_minimized() {
        stop(c);
        return;
    }
    if g.get_failed() {
        return;
    }
    match rx.try_recv() {
        Ok(f) if f.position == wire::END => stop(c),
        Ok(f) => {
            if let Some(px) = f.pixels {
                g.set_frame(Image::from_rgb8(px));
                g.set_notice("".into());
            }
            let length = f.duration.min(i32::MAX as u32) as i32;
            if length > 0 {
                g.set_length(length);
            }
            g.set_position(f.position.min(i32::MAX as u32) as i32);
            g.set_time(
                format!(
                    "{} / {}",
                    clock(f.position / 1000),
                    clock(g.get_length() as u32 / 1000)
                )
                .into(),
            );
        }
        Err(TryRecvError::Disconnected) => {
            g.set_frame(Image::default());
            g.set_failed(true);
            g.set_notice(t!("No se puede reproducir este formato").into());
        }
        Err(TryRecvError::Empty) => {}
    }
}

fn copy_frame(
    planes: &mut wire::Planes,
    slot: usize,
    w: u32,
    h: u32,
) -> SharedPixelBuffer<Rgb8Pixel> {
    let mut px = SharedPixelBuffer::<Rgb8Pixel>::new(w, h);
    px.make_mut_bytes()
        .copy_from_slice(planes.pixels(slot, (w * h * 3) as usize));
    px
}
async fn play(url: &str, requests: Arc<Mutex<[u32; 4]>>, tx: SyncSender<Frame>) -> io::Result<()> {
    let (_job, mut pipe) = crate::share::open_helper(&["--source", "play"]).await?;
    let key = rand::random::<u128>();
    let mut planes = wire::Planes::open(key, true)?;
    pipe.write_all(&key.to_le_bytes()).await?;
    pipe.write_all(&(url.len() as u16).to_le_bytes()).await?;
    pipe.write_all(url.as_bytes()).await?;
    let mut packet = [0; 16];
    loop {
        let req = {
            let mut r = guard(&requests);
            let req = *r;
            r[2] = wire::END;
            req
        };
        pipe.write_all(&wire::pack(req)).await?;
        tokio::time::timeout(Duration::from_secs(20), pipe.read_exact(&mut packet)).await??;
        let [size, slot, position, duration] = wire::unpack(packet);
        if size == wire::END {
            let _ = tx.send(Frame {
                pixels: None,
                position: wire::END,
                duration: 0,
            });
            return Ok(());
        }
        let pixels = if size != 0 {
            let (w, h) = (size >> 16, size & 65535);
            if slot > 1 || w == 0 || h == 0 || w > req[3] >> 16 || h > req[3] & 65535 {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Some(copy_frame(&mut planes, slot as usize, w, h))
        } else {
            None
        };
        if let Err(std::sync::mpsc::TrySendError::Disconnected(_)) = tx.try_send(Frame {
            pixels,
            position,
            duration,
        }) {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(if req[0] & 1 == 0 {
            34
        } else {
            100
        }))
        .await;
    }
}

fn download(c: &Controller, url: String) {
    let weak = c.window.as_weak();
    let _ = std::thread::Builder::new()
        .name("guardar-vídeo".into())
        .spawn(move || {
            let ext = url
                .split(['?', '#'])
                .next()
                .and_then(|s| s.rsplit_once('.'))
                .map_or("mp4", |(_, ext)| ext);
            let name = if extension(&url) {
                format!("video.{ext}")
            } else {
                "video.mp4".into()
            };
            let Some(path) = rfd::FileDialog::new().set_file_name(name).save_file() else {
                return;
            };
            let save = || -> Option<()> {
                use std::io::Write;
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .ok()?;
                rt.block_on(async {
                    let client = crate::tls::client()
                        .https_only(true)
                        .connect_timeout(Duration::from_secs(15))
                        // Sin él, una descarga parada nunca avisa.
                        .read_timeout(Duration::from_secs(30))
                        .redirect(reqwest::redirect::Policy::none())
                        .build()
                        .ok()?;
                    crate::guard::contact(&url, t!("Vídeos"));
                    let mut response =
                        client.get(url).send().await.ok()?.error_for_status().ok()?;
                    if !response.status().is_success() {
                        return None;
                    }
                    let mut output = std::fs::File::create_new(&path).ok()?;
                    let result = async {
                        while let Some(chunk) = response.chunk().await.ok()? {
                            output.write_all(&chunk).ok()?;
                        }
                        output.flush().ok()
                    }
                    .await;
                    drop(output);
                    if result.is_none() {
                        let _ = std::fs::remove_file(path);
                    }
                    result
                })
            };
            if save().is_none() {
                let _ = weak.upgrade_in_event_loop(|w| {
                    w.set_error_text(
                        t!("No se pudo guardar el vídeo. Elige un archivo nuevo.").into(),
                    );
                    w.invoke_show_toast();
                });
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn chat_video_classifies_files_and_hosts() {
        for name in ["A.MP4", "a.m4v", "a.webm", "a.mov", "a.bin"] {
            let a: Attachment = serde_json::from_str(&serde_json::json!({
                "id":"1","filename":name,"url":"https://cdn.discordapp.com/attachments/v?ex=1&hm=x",
                "content_type":if name=="a.bin"{"video/mp4"}else{"application/octet-stream"},
                "duration_secs":61.4
            }).to_string())
            .unwrap();
            let item = attachment(&a).unwrap();
            assert_eq!(item.clip.unwrap().duration, 61);
            assert_eq!(clock(61), "1:01");
            let preview = item.image.unwrap();
            assert!(
                preview
                    .url
                    .starts_with("https://media.discordapp.net/attachments/v?ex=1&hm=x&")
            );
            assert!(preview.url.contains("format=webp"));
            assert_eq!((preview.w, preview.h), (400, 225));
        }
        for url in [
            "http://cdn.discordapp.com/a.mp4",
            "https://cdn.discordapp.com.evil.org/a.mp4",
            "https://evil.org/a.mp4",
            "https://cdn.discordapp.com@evil.org/x.mp4",
        ] {
            let a: Attachment = serde_json::from_str(
                &serde_json::json!({"id":"1","filename":"a.mp4","url":url}).to_string(),
            )
            .unwrap();
            assert!(attachment(&a).is_none());
        }
        assert!(!safe("https://user:password@example.org/x.mp4"));
        assert!(!safe("file:///x.mp4"));
    }
    #[test]
    fn chat_video_one_owner() {
        let make = || {
            let (cancel, rx) = tokio::sync::oneshot::channel();
            let p = Player {
                _timer: Timer::default(),
                _cancel: cancel,
                requests: Arc::new(Mutex::new([0; 4])),
                url: String::new(),
                last_seen: Instant::now(),
            };
            (p, rx)
        };
        let (a, mut first) = make();
        let (b, mut second) = make();
        ACTIVE.set(Some(a));
        ACTIVE.set(Some(b));
        assert!(matches!(
            first.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Closed)
        ));
        assert!(matches!(
            second.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
        ACTIVE.take();
        assert!(matches!(
            second.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Closed)
        ));
    }
    fn private_bytes() -> usize {
        use windows_sys::Win32::System::ProcessStatus::{
            K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let mut counters = PROCESS_MEMORY_COUNTERS_EX::default();
        let len = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        // SAFETY: the current process pseudo-handle is valid, and the
        // output is writable for exactly the size passed to Windows.
        let ok = unsafe {
            K32GetProcessMemoryInfo(
                GetCurrentProcess(),
                (&raw mut counters).cast::<PROCESS_MEMORY_COUNTERS>(),
                len,
            )
        };
        assert_ne!(ok, 0);
        counters.PrivateUsage
    }

    #[test]
    #[ignore = "medición aislada de los búferes de vídeo"]
    fn chat_video_memory() {
        let key = rand::random();
        let before = private_bytes();
        let mut planes = wire::Planes::open(key, true).unwrap();
        let mut visible = None;
        let mut peak = before;
        for i in 0..120 {
            planes.pixels(i % 2, 360000).fill(i as u8);
            let next = copy_frame(&mut planes, i % 2, 400, 300);
            peak = peak.max(private_bytes());
            visible = Some(Image::from_rgb8(next));
        }
        drop((planes, visible));
        println!(
            "privados antes {before}, pico {peak}, después {}",
            private_bytes()
        );
        assert!(peak.saturating_sub(before) <= 2_000_000);
    }
}
