//! Image loader: downloads only from the Discord CDN and decodes at display
//! size, never at full size.
//!
//! Runs inside the network thread's `select!` (see `net::run`). Downloads
//! use their own HTTP client, with no `Authorization` header, so the token
//! never reaches the CDN. Decoding happens in `spawn_blocking`, one image at
//! a time, so a burst of large images cannot multiply the peak memory.
//!
//! The decoded-image cache ([`ImageCache`]) lives on the UI thread: the UI
//! needs `slint::Image` (not `Send`) built from it, can look it up before
//! asking for a download, and clears it synchronously when the window hides
//! into the tray. This thread only keeps what is queued or in flight.

use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Cursor;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use dl_core::cdn;
use dl_core::lru::ByteLru;
use image::{ImageFormat, ImageReader, Limits};
use slint::SharedPixelBuffer;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch};
use tokio::task::{AbortHandle, JoinSet};

use crate::bridge::{ImageKey, Pixels, UiUpdate};

/// Largest response body accepted, checked while downloading.
pub const MAX_BODY: usize = 8 * 1024 * 1024;
/// Largest width or height decoded (before downscaling).
pub const MAX_DIMENSION: u32 = 4096;
/// Largest allocation the decoder may make: about 2048×2048 RGBA plus
/// room for the downscaled copy (final review I1). Bigger originals are
/// refused; the media proxy normally sends them already resized.
pub const MAX_DECODE_ALLOC: u64 = 24 * 1024 * 1024;
/// Downloaded bodies alive at once (downloading or waiting to decode),
/// reserved before each download starts.
pub const IN_TRANSIT_BYTES: usize = 16 * 1024 * 1024;
/// Largest width or height produced, whatever the request.
pub const MAX_TARGET: u32 = 1024;
/// Decoded pixels kept by the UI. Rows on screen hold their own images,
/// so this only bounds what is kept for scrolling back (RAM goal: the
/// whole app near 10 MB). Off screen they leave after `ui::image_rest`.
pub const CACHE_BYTES: usize = 4 * 1024 * 1024;
/// Downloaded files of the pictures in messages, as they came (a photo in
/// a 400×300 box is 10–40 KB, its pixels 360 KB): scrolling back to one
/// whose pixels were let go decodes it again without the network.
const FILES_BYTES: usize = 512 * 1024;
/// Larger files are downloaded again instead of kept.
const MAX_FILE_KEPT: usize = 128 * 1024;
/// Downloads at the same time.
pub const MAX_CONCURRENT: usize = 4;
/// Requests waiting for a download slot; the oldest go first when full.
const MAX_QUEUED: usize = 64;
/// Whole request, body included.
const TIMEOUT: Duration = Duration::from_secs(15);
/// Capacity of the command loop -> image loop channel.
pub const JOB_CAPACITY: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageError {
    /// Not an https URL on the CDN allow list.
    NotAllowed,
    Network,
    /// Any non-2xx answer, redirects included (they are never followed).
    Status(u16),
    TooLarge,
    /// Unknown format, broken data or over the decoder limits.
    Decode,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub key: ImageKey,
    pub url: String,
    pub w: u32,
    pub h: u32,
    /// The channel open when the UI asked (`None` before the first one).
    pub channel: Option<u64>,
}

// ------------------------------------------------------------- decoding

/// Largest size that fits `max_w`×`max_h` keeping the aspect ratio, never
/// larger than the original and never zero.
pub(crate) fn fit(w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let [w, h, max_w, max_h] = [w, h, max_w.max(1), max_h.max(1)].map(u64::from);
    let (tw, th) = if w <= max_w && h <= max_h {
        (w, h)
    } else if w * max_h >= h * max_w {
        (max_w, (h * max_w + w / 2) / w)
    } else {
        ((w * max_h + h / 2) / h, max_h)
    };
    // Both are at most the original u32 sizes.
    (tw.max(1) as u32, th.max(1) as u32)
}

/// Decodes png, jpeg, webp or gif (first frame) and shrinks it to fit
/// `max_w`×`max_h`. Huge or fake headers fail before any big allocation.
pub fn decode(bytes: &[u8], max_w: u32, max_h: u32) -> Result<Pixels, ImageError> {
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| ImageError::Decode)?;
    if !matches!(
        reader.format(),
        Some(ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Gif)
    ) {
        return Err(ImageError::Decode);
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DIMENSION);
    limits.max_image_height = Some(MAX_DIMENSION);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    reader.limits(limits);
    let mut img = reader.decode().map_err(|_| ImageError::Decode)?;
    let (w, h) = fit(
        img.width(),
        img.height(),
        max_w.min(MAX_TARGET),
        max_h.min(MAX_TARGET),
    );
    if (w, h) != (img.width(), img.height()) {
        img = img.thumbnail_exact(w, h);
    }
    if img.color().has_alpha() {
        let rgba = img.into_rgba8();
        // Many opaque pictures still carry an alpha channel.
        if rgba.pixels().any(|p| p.0[3] != 255) {
            return Ok(Pixels::Rgba(SharedPixelBuffer::clone_from_slice(
                rgba.as_raw(),
                w,
                h,
            )));
        }
        img = rgba.into();
    }
    let rgb = img.into_rgb8();
    Ok(Pixels::Rgb(SharedPixelBuffer::clone_from_slice(
        rgb.as_raw(),
        w,
        h,
    )))
}

/// A covered picture is reduced to this side, where nothing can be told
/// apart, and kept at a third of the size it is shown at.
const BLUR_SIDE: u32 = 14;
const BLUR_SCALE: u32 = 3;

/// `small` enlarged without edges.
fn soften(small: &Pixels, w: u32, h: u32) -> Pixels {
    use image::imageops::{FilterType, resize};
    let (w, h) = (w.max(1), h.max(1));
    let (sw, sh, bytes) = (small.width(), small.height(), small.as_bytes().to_vec());
    let big = |img: image::DynamicImage| match img {
        image::DynamicImage::ImageRgb8(i) => {
            let i = resize(&i, w, h, FilterType::Gaussian);
            Pixels::Rgb(SharedPixelBuffer::clone_from_slice(i.as_raw(), w, h))
        }
        other => {
            let i = resize(&other.into_rgba8(), w, h, FilterType::Gaussian);
            Pixels::Rgba(SharedPixelBuffer::clone_from_slice(i.as_raw(), w, h))
        }
    };
    let img = match small {
        Pixels::Rgb(_) => image::RgbImage::from_raw(sw, sh, bytes).map(Into::into),
        Pixels::Rgba(_) => image::RgbaImage::from_raw(sw, sh, bytes).map(Into::into),
    };
    img.map_or_else(|| small.clone(), big)
}

thread_local! {
    /// Set while `guarded` runs a decoder on this thread. The panic hook
    /// (tray.rs) reads it: a panic there is caught, so it must neither
    /// remove the tray icon nor abort.
    static IN_DECODE: Cell<bool> = const { Cell::new(false) };
}

/// `true` while this thread runs a decoder inside [`guarded`].
pub fn in_decode() -> bool {
    IN_DECODE.with(Cell::get)
}

/// Clears `IN_DECODE` on the way out, unwinding included.
struct DecodeFlag;

impl DecodeFlag {
    fn set() -> Self {
        IN_DECODE.with(|f| f.set(true));
        DecodeFlag
    }
}

impl Drop for DecodeFlag {
    fn drop(&mut self) {
        IN_DECODE.with(|f| f.set(false));
    }
}

/// Runs `decoder`; a panic becomes a decode failure.
fn guarded(decoder: Decoder, bytes: &[u8], w: u32, h: u32) -> Result<Pixels, ImageError> {
    // Nothing outlives the call but the result, so a half-done decode
    // cannot be observed after the panic.
    catch_decode(|| decoder(bytes, w, h)).unwrap_or(Err(ImageError::Decode))
}

/// Runs a decoder of untrusted bytes (images, video) with `IN_DECODE` set,
/// so the panic hook reports instead of aborting, and catches the unwind.
pub(crate) fn catch_decode<T>(f: impl FnOnce() -> T) -> std::thread::Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _flag = DecodeFlag::set();
        f()
    }))
}

// ------------------------------------------------------------- download

/// Byte budget for bodies in flight, counted in KiB. A download reserves
/// its whole declared length (or [`MAX_BODY`] when unknown) in one go,
/// so two downloads can never hold half each and wait for each other.
#[derive(Clone)]
pub struct Transit(Arc<Semaphore>);

impl Transit {
    pub fn new(bytes: usize) -> Self {
        Transit(Arc::new(Semaphore::new(bytes / 1024)))
    }

    fn kib(len: Option<u64>) -> u32 {
        let bytes = len.map_or(MAX_BODY, |n| n.min(MAX_BODY as u64) as usize);
        bytes.div_ceil(1024).max(1) as u32
    }

    pub async fn reserve(&self, len: Option<u64>) -> Result<OwnedSemaphorePermit, ImageError> {
        Arc::clone(&self.0)
            .acquire_many_owned(Self::kib(len))
            .await
            .map_err(|_| ImageError::Network)
    }

    #[cfg(test)]
    pub fn try_reserve(&self, len: Option<u64>) -> Option<OwnedSemaphorePermit> {
        Arc::clone(&self.0)
            .try_acquire_many_owned(Self::kib(len))
            .ok()
    }
}

type Decoder = fn(&[u8], u32, u32) -> Result<Pixels, ImageError>;

#[derive(Clone)]
pub struct Loader {
    http: reqwest::Client,
    /// One decode at a time: the decoder may use up to `MAX_DECODE_ALLOC`.
    decoding: Arc<Semaphore>,
    /// Bodies in flight, see [`Transit`].
    transit: Transit,
    /// Files already downloaded, for decoding a picture again.
    files: &'static Files,
    /// Tests serve images from a local `http://` server.
    #[cfg(test)]
    test_prefix: Option<String>,
    /// Tests swap in slow or panicking decoders.
    #[cfg(test)]
    decoder: Decoder,
    /// The mock app (`NetConfig::cdn_base`): allow-listed URLs are fetched
    /// from this local `http://` base instead. `None` in the real app.
    cdn_base: Option<String>,
}

impl Loader {
    /// `cdn_base`: see the field; `None` outside the mock.
    pub fn new(cdn_base: Option<String>) -> Option<Self> {
        Some(Loader {
            http: Self::client(cdn_base.is_none())?,
            decoding: Arc::new(Semaphore::new(1)),
            transit: Transit::new(IN_TRANSIT_BYTES),
            files: &FILES,
            #[cfg(test)]
            test_prefix: None,
            #[cfg(test)]
            decoder: decode,
            cdn_base,
        })
    }

    #[cfg(test)]
    fn for_test(prefix: &str) -> Self {
        Loader {
            http: Self::client(false).unwrap(),
            decoding: Arc::new(Semaphore::new(1)),
            transit: Transit::new(IN_TRANSIT_BYTES),
            files: Box::leak(Box::new(Files(Mutex::new(None)))),
            test_prefix: Some(prefix.to_owned()),
            decoder: decode,
            cdn_base: None,
        }
    }

    /// A client of its own: no default headers (so no token), no
    /// redirects (a hop could leave the allow list) and https only.
    fn client(https_only: bool) -> Option<reqwest::Client> {
        // Tests build clients without the network thread, which installs
        // the process-wide rustls provider in the app: install it here,
        // whatever order the tests run in.
        #[cfg(test)]
        {
            #[allow(deprecated)]
            let _ = rustls::crypto::ring::default_provider().install_default();
        }
        crate::tls::client()
            .redirect(reqwest::redirect::Policy::none())
            .https_only(https_only)
            .pool_max_idle_per_host(1)
            .connect_timeout(Duration::from_secs(10))
            .timeout(TIMEOUT)
            .build()
            .ok()
    }

    /// `embed`: the picture of an embed, which may also come from
    /// Discord's external media proxy (`cdn::allowed_embed_image`).
    fn allowed(&self, url: &str, embed: bool) -> bool {
        let listed = if embed {
            cdn::allowed_embed_image(url)
        } else {
            cdn::allowed(url)
        };
        #[cfg(test)]
        if let Some(prefix) = &self.test_prefix {
            return url.starts_with(prefix.as_str()) || listed;
        }
        listed
    }

    #[cfg(test)]
    pub async fn fetch(&self, url: &str) -> Result<Vec<u8>, ImageError> {
        self.fetch_checked(url, false).await.map(|(body, _)| body)
    }

    /// The body and its share of the transit budget, held until the body
    /// is dropped after decoding.
    async fn fetch_checked(
        &self,
        url: &str,
        embed: bool,
    ) -> Result<(Vec<u8>, OwnedSemaphorePermit), ImageError> {
        if !self.allowed(url, embed) {
            return Err(ImageError::NotAllowed);
        }
        self.fetch_body(url, MAX_BODY).await
    }

    /// A voice message, a sound or a GIF preview, at most `max` bytes.
    pub async fn file(&self, url: &str, max: usize) -> Option<Arc<[u8]>> {
        if !cdn::allowed_gif(url) {
            return None;
        }
        let (body, _held) = self.fetch_body(url, max).await.ok()?;
        Some(body.into())
    }

    /// Sends a recording to the storage Discord named. Like every request
    /// of this client, it carries no token.
    pub async fn upload(&self, url: &str, ogg: &[u8], timeout: Duration) -> bool {
        if !dl_core::media::upload_allowed(url) {
            return false;
        }
        crate::guard::contact(url, t!("Imágenes y archivos"));
        let local = self.local(url);
        self.http
            .put(local.as_deref().unwrap_or(url))
            .header(reqwest::header::CONTENT_TYPE, "audio/ogg")
            .timeout(timeout)
            .body(ogg.to_vec())
            .send()
            .await
            .is_ok_and(|r| r.status().is_success())
    }

    /// The mock's address for `url`.
    fn local(&self, url: &str) -> Option<String> {
        let path = url.strip_prefix("https://")?.split_once('/')?.1;
        Some(format!("{}/{path}", self.cdn_base.as_ref()?))
    }

    /// `url` is already checked against its allow list.
    async fn fetch_body(
        &self,
        url: &str,
        max: usize,
    ) -> Result<(Vec<u8>, OwnedSemaphorePermit), ImageError> {
        let max = max.min(MAX_BODY);
        // Only an allow-listed URL is rewritten, so the mock checks the
        // same URLs as the real app.
        crate::guard::contact(url, t!("Imágenes y archivos"));
        let local = self.local(url);
        let mut resp = self
            .http
            .get(local.as_deref().unwrap_or(url))
            .send()
            .await
            .map_err(|_| ImageError::Network)?;
        let status = resp.status().as_u16();
        if !(200..=299).contains(&status) {
            return Err(ImageError::Status(status));
        }
        let declared = resp.content_length();
        if declared.is_some_and(|n| n > max as u64) {
            return Err(ImageError::TooLarge);
        }
        // Reserved before the first byte is read (final review I1).
        let permit = self.transit.reserve(declared).await?;
        let limit = declared.map_or(max, |n| n as usize);
        let mut body = Vec::with_capacity(declared.map_or(0, |n| n as usize));
        while let Some(chunk) = resp.chunk().await.map_err(|_| ImageError::Network)? {
            // A body longer than it said would overrun its reservation.
            if body.len() + chunk.len() > limit {
                return Err(ImageError::TooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        Ok((body, permit))
    }

    pub async fn load(&self, req: &Request) -> Result<Pixels, ImageError> {
        let blur = matches!(req.key, ImageKey::Blur(..));
        let embed = blur || matches!(req.key, ImageKey::EmbedThumb(..) | ImageKey::Activity(..));
        let (body, held) = match self.files.get(&req.url) {
            Some(body) => (body, None),
            None => {
                let (body, held) = self.fetch_checked(&req.url, embed).await?;
                let body: Arc<[u8]> = body.into();
                self.files.keep(req, &body);
                if let ImageKey::Clip(hash) = req.key {
                    keep_clip(hash, &body);
                }
                (body, Some(held))
            }
        };
        // Owned and moved into the closure: aborting this task cannot free
        // the slot while the blocking thread is still decoding.
        let permit = Arc::clone(&self.decoding)
            .acquire_owned()
            .await
            .map_err(|_| ImageError::Decode)?;
        let (w, h) = (req.w, req.h);
        #[cfg(test)]
        let decoder = self.decoder;
        #[cfg(not(test))]
        let decoder: Decoder = decode;
        let pixels = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let _held = held;
            if blur {
                return guarded(decoder, &body, BLUR_SIDE, BLUR_SIDE)
                    .map(|small| soften(&small, w / BLUR_SCALE, h / BLUR_SCALE));
            }
            guarded(decoder, &body, w, h)
        })
        .await
        .map_err(|_| ImageError::Decode)?;
        if pixels.is_err() {
            // A retry downloads it again.
            self.files.forget(&req.url);
        }
        pixels
    }
}

/// Downloaded files by URL, see [`FILES_BYTES`]. Shared by the network
/// thread, which fills it, and the UI thread, which empties it with the
/// window.
struct Files(Mutex<Option<ByteLru<String, Arc<[u8]>>>>);

static FILES: Files = Files(Mutex::new(None));

impl Files {
    fn lock(&self) -> MutexGuard<'_, Option<ByteLru<String, Arc<[u8]>>>> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn get(&self, url: &str) -> Option<Arc<[u8]>> {
        self.lock().as_mut()?.get(&url.to_owned()).cloned()
    }

    fn keep(&self, req: &Request, body: &Arc<[u8]>) {
        if is_picture(&req.key) && body.len() <= MAX_FILE_KEPT {
            self.lock()
                .get_or_insert_with(|| ByteLru::new(FILES_BYTES))
                .insert(req.url.clone(), Arc::clone(body), body.len());
        }
    }

    fn forget(&self, url: &str) {
        if let Some(files) = self.lock().as_mut() {
            files.remove(&url.to_owned());
        }
    }

    fn clear(&self) {
        *self.lock() = None;
    }
}

/// GIF files of the open profile card (its avatar and its banner), until
/// the UI thread takes them.
static CLIPS: Mutex<Vec<(u32, Arc<[u8]>)>> = Mutex::new(Vec::new());
/// A bigger one stays still.
const MAX_CLIP: usize = 2 * 1024 * 1024;

fn keep_clip(hash: u32, body: &Arc<[u8]>) {
    let mut clips = CLIPS.lock().unwrap_or_else(|p| p.into_inner());
    clips.retain(|c| c.0 != hash);
    if body.len() <= MAX_CLIP {
        clips.truncate(1);
        clips.insert(0, (hash, Arc::clone(body)));
    }
}

/// The file of `ImageKey::Clip(hash)`, which leaves the waiting list.
pub fn take_clip(hash: u32) -> Option<Arc<[u8]>> {
    let mut clips = CLIPS.lock().unwrap_or_else(|p| p.into_inner());
    let i = clips.iter().position(|c| c.0 == hash)?;
    Some(clips.swap_remove(i).1)
}

/// A picture inside a message: big, unlike avatars, icons and emoji. A
/// covered one is not: its file is of no use to show it sharp.
fn is_picture(key: &ImageKey) -> bool {
    matches!(key, ImageKey::Attachment(..) | ImageKey::EmbedThumb(..))
}

// ------------------------------------------------------------ scheduling

/// Which requests start, which wait and which are stale. Pure, no I/O.
#[derive(Default)]
pub struct Scheduler {
    /// The open channel; `None` before the first one.
    channel: Option<u64>,
    /// Requests with the channel open when they arrived (`None` for
    /// guild icons, which never go stale).
    queue: VecDeque<(Option<u64>, Request)>,
    /// Ticket -> (key, channel).
    running: HashMap<u64, (ImageKey, Option<u64>)>,
    next_ticket: u64,
}

impl Scheduler {
    /// The channel a request belongs to, as the command loop saw it.
    fn tag(req: &Request) -> Option<u64> {
        if req.key.is_global() {
            return None;
        }
        // Before any channel was opened: stale at the first one.
        Some(req.channel.unwrap_or(0))
    }

    fn stale(&self, tag: Option<u64>) -> bool {
        tag.is_some_and(|ch| self.channel.is_some_and(|open| open != ch))
    }

    /// Queues `req` unless it is stale or the same key is already queued
    /// or running. Call [`Scheduler::sync`] first.
    pub fn push(&mut self, req: Request) -> bool {
        let tag = Self::tag(&req);
        if self.stale(tag) {
            return false;
        }
        let busy = self.queue.iter().any(|(_, r)| r.key == req.key)
            || self.running.values().any(|(k, _)| *k == req.key);
        if busy {
            return false;
        }
        if self.queue.len() >= MAX_QUEUED {
            self.queue.pop_front();
        }
        self.queue.push_back((tag, req));
        true
    }

    /// Catches up with the open channel the command loop published;
    /// returns the tickets to abort.
    pub fn sync(&mut self, open: Option<u64>) -> Vec<u64> {
        match open {
            Some(channel) if self.channel != Some(channel) => self.open(channel),
            _ => Vec::new(),
        }
    }

    /// The open channel changed: drops the queued requests of other
    /// channels and returns the tickets to abort.
    pub fn open(&mut self, channel: u64) -> Vec<u64> {
        self.channel = Some(channel);
        self.queue
            .retain(|(tag, _)| !tag.is_some_and(|ch| ch != channel));
        let stale: Vec<u64> = self
            .running
            .iter()
            .filter(|(_, (_, tag))| tag.is_some_and(|ch| ch != channel))
            .map(|(&ticket, _)| ticket)
            .collect();
        for ticket in &stale {
            self.running.remove(ticket);
        }
        stale
    }

    /// The next request to start, if a download slot is free.
    pub fn next(&mut self) -> Option<(u64, Request)> {
        if self.running.len() >= MAX_CONCURRENT {
            return None;
        }
        let (tag, req) = self.queue.pop_front()?;
        debug_assert!(!self.stale(tag));
        let ticket = self.next_ticket;
        self.next_ticket += 1;
        self.running.insert(ticket, (req.key.clone(), tag));
        Some((ticket, req))
    }

    /// A download ended; its key when the result is still wanted.
    pub fn finish(&mut self, ticket: u64) -> Option<ImageKey> {
        let (key, tag) = self.running.remove(&ticket)?;
        (!self.stale(tag)).then_some(key)
    }

    #[cfg(test)]
    pub fn running(&self) -> usize {
        self.running.len()
    }

    #[cfg(test)]
    pub fn queued(&self) -> usize {
        self.queue.len()
    }
}

type Done = (u64, Result<Pixels, ImageError>);

/// Runs until the network thread stops (never returns on its own).
/// `open` carries the open channel. The command loop publishes a switch
/// there before sending the requests of the new channel, so syncing with
/// it before each request makes the order of `select!` irrelevant.
pub async fn run(
    loader: Loader,
    jobs: &mut mpsc::Receiver<Request>,
    mut open: watch::Receiver<Option<u64>>,
    emit: &dyn Fn(UiUpdate),
) {
    let mut sched = Scheduler::default();
    let mut tasks: JoinSet<Done> = JoinSet::new();
    let mut aborts: HashMap<u64, AbortHandle> = HashMap::new();
    let mut jobs_open = true;
    loop {
        while let Some((ticket, req)) = sched.next() {
            let loader = loader.clone();
            let handle = tasks.spawn(async move { (ticket, loader.load(&req).await) });
            aborts.insert(ticket, handle);
        }
        tokio::select! {
            job = jobs.recv(), if jobs_open => match job {
                Some(req) => {
                    let current = *open.borrow_and_update();
                    for ticket in sched.sync(current) {
                        if let Some(handle) = aborts.remove(&ticket) {
                            handle.abort();
                        }
                    }
                    sched.push(req);
                }
                None => jobs_open = false,
            },
            changed = open.changed() => {
                if changed.is_err() {
                    // The sender is gone: the thread is stopping.
                    std::future::pending::<()>().await;
                }
                let current = *open.borrow_and_update();
                for ticket in sched.sync(current) {
                    if let Some(handle) = aborts.remove(&ticket) {
                        handle.abort();
                    }
                }
            }
            Some(done) = tasks.join_next(), if !tasks.is_empty() => {
                // Aborted tasks were already removed from the scheduler.
                let Ok((ticket, result)) = done else { continue };
                aborts.remove(&ticket);
                match (sched.finish(ticket), result) {
                    (Some(key), Ok(pixels)) => emit(UiUpdate::Image { key, pixels }),
                    (Some(key), Err(_)) => emit(UiUpdate::ImageFailed(key)),
                    (None, _) => {}
                }
            }
        }
    }
}

// ----------------------------------------------------------------- cache

/// Decoded images on the UI thread, at most [`CACHE_BYTES`] of pixels.
pub struct ImageCache(ByteLru<ImageKey, Pixels>);

impl Default for ImageCache {
    fn default() -> Self {
        ImageCache(ByteLru::new(CACHE_BYTES))
    }
}

impl ImageCache {
    pub(crate) fn set_limit(&mut self, mb: i32) {
        let total = (mb.clamp(1, 4) as usize) << 20;
        self.0 = ByteLru::new(total - FILES_BYTES);
    }

    pub(crate) fn retained_bytes(&self) -> usize {
        self.0.used_bytes() + FILES.lock().as_ref().map_or(0, ByteLru::used_bytes)
    }

    // Las claves de red mantienen su ámbito (global o por canal). En la LRU
    // basta un búfer por usuario, hash y tamaño, incluso con dos peticiones en vuelo.
    fn equivalent(&self, key: &ImageKey) -> Option<ImageKey> {
        use ImageKey::{Avatar, ListAvatar, VoiceAvatar};
        let (id, hash, side) = match key {
            Avatar(id, hash, side) | ListAvatar(id, hash, side) | VoiceAvatar(id, hash, side) => {
                (*id, hash, *side)
            }
            _ => return None,
        };
        [Avatar, ListAvatar, VoiceAvatar]
            .into_iter()
            .map(|make| make(id, hash.clone(), side))
            .find(|other| other != key && self.0.contains(other))
    }

    pub fn get(&mut self, key: &ImageKey) -> Option<&Pixels> {
        if self.0.contains(key) {
            return self.0.get(key);
        }
        let other = self.equivalent(key)?;
        self.0.get(&other)
    }

    pub fn insert(&mut self, key: ImageKey, pixels: Pixels) -> bool {
        if self.equivalent(&key).is_some() {
            return true;
        }
        let bytes = pixels.as_bytes().len();
        self.0.insert(key, pixels, bytes)
    }

    pub fn remove_sizes(&mut self, obsolete: impl Fn(&ImageKey) -> bool) {
        self.0.retain(|key| !obsolete(key));
    }

    /// Everything, the downloaded files included (hidden in the tray).
    pub fn clear(&mut self) {
        self.0.clear();
        FILES.clear();
    }

    /// Lets go of the pictures of messages that are not in `keep`; avatars,
    /// icons and emoji are small and stay. Returns whether any left.
    pub fn keep_only(&mut self, keep: &HashSet<&ImageKey>) -> bool {
        let before = self.0.len();
        self.0
            .retain(|k| !(is_picture(k) || matches!(k, ImageKey::Blur(..))) || keep.contains(k));
        self.0.len() != before
    }

    /// Without making it the most recent.
    pub fn contains(&self, key: &ImageKey) -> bool {
        self.0.contains(key) || self.equivalent(key).is_some()
    }

    pub fn remove(&mut self, key: &ImageKey) {
        self.0.remove(key);
    }

    #[cfg(test)]
    pub fn used_bytes(&self) -> usize {
        self.0.used_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc as std_mpsc;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_fn(w, h, |x, y| image::Rgba([x as u8, y as u8, 7, 255]));
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, ImageFormat::Png).unwrap();
        out.into_inner()
    }

    fn chunk(kind: &[u8], data: &[u8]) -> Vec<u8> {
        let mut out = (data.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        let mut crc = flate2::Crc::new();
        crc.update(kind);
        crc.update(data);
        out.extend_from_slice(&crc.sum().to_be_bytes());
        out
    }

    #[test]
    fn rejects_huge_dimensions() {
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&100_000u32.to_be_bytes());
        ihdr.extend_from_slice(&100_000u32.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        let mut bomb = b"\x89PNG\r\n\x1a\n".to_vec();
        bomb.extend(chunk(b"IHDR", &ihdr));
        bomb.extend(chunk(
            b"IDAT",
            &[0x78, 0x9c, 0x03, 0x00, 0x00, 0x00, 0x00, 0x01],
        ));
        bomb.extend(chunk(b"IEND", &[]));
        assert_eq!(decode(&bomb, 400, 300).err(), Some(ImageError::Decode));
        // Fake or truncated headers fail the same way, without panicking.
        for junk in [
            &b""[..],
            b"\x89PNG\r\n\x1a\n",
            b"GIF89a",
            b"<html>",
            &bomb[..20],
        ] {
            assert_eq!(decode(junk, 400, 300).err(), Some(ImageError::Decode));
        }
        // 4096 is still accepted by the size check.
        assert!(decode(&png(4096, 1), 64, 64).is_ok());
        assert_eq!(
            decode(&png(4097, 1), 64, 64).err(),
            Some(ImageError::Decode)
        );
    }

    /// Final review I1: a picture whose decoded pixels would not fit the
    /// decode budget is refused before the allocation.
    #[test]
    fn decode_refuses_pictures_over_the_pixel_budget() {
        // 4096×2048 RGBA = 32 MiB.
        assert_eq!(
            decode(&png(4096, 2048), 64, 64).err(),
            Some(ImageError::Decode)
        );
        // 2048×2048 still fits.
        assert!(decode(&png(2048, 2048), 64, 64).is_ok());
    }

    /// Final review I1: bodies in flight share one byte budget, reserved
    /// before downloading; a reservation waits until another is freed.
    #[test]
    fn transit_budget_caps_bodies_in_flight() {
        let budget = Transit::new(IN_TRANSIT_BYTES);
        let mib = |n: u64| Some(n * 1024 * 1024);
        let first = block_on(budget.reserve(mib(7))).unwrap();
        let second = budget.try_reserve(mib(7)).unwrap();
        assert!(
            budget.try_reserve(mib(7)).is_none(),
            "over the budget: waits"
        );
        drop(first);
        let third = budget.try_reserve(mib(7));
        assert!(third.is_some());
        drop((second, third));
        // An unknown length reserves the largest body.
        let unknown = budget.try_reserve(None).unwrap();
        assert_eq!(unknown.num_permits(), MAX_BODY / 1024);
    }

    #[test]
    fn downscales_to_target() {
        let px = decode(&png(800, 400), 400, 300).unwrap();
        assert_eq!((px.width(), px.height()), (400, 200));
        // Opaque: no alpha byte.
        assert_eq!(px.as_bytes().len(), 400 * 200 * 3);
        let px = decode(&png(300, 900), 400, 300).unwrap();
        assert_eq!((px.width(), px.height()), (100, 300));
        // Never upscaled.
        let px = decode(&png(16, 9), 400, 300).unwrap();
        assert_eq!((px.width(), px.height()), (16, 9));
        // Never larger than MAX_TARGET, whatever the request.
        let px = decode(&png(2000, 1500), 4096, 4096).unwrap();
        assert_eq!((px.width(), px.height()), (MAX_TARGET, 768));
        let px = decode(&png(5000 / 2, 1), 64, 64).unwrap();
        assert_eq!((px.width(), px.height()), (64, 1));
        assert_eq!(fit(10, 10, 0, 0), (1, 1));
    }

    /// Local HTTP server: answers each connection with the next response
    /// and reports every request head (lowercased).
    fn server(responses: Vec<Vec<u8>>) -> (String, std_mpsc::Receiver<String>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = std_mpsc::channel();
        std::thread::spawn(move || {
            for resp in responses {
                let Ok((mut s, _)) = listener.accept() else {
                    return;
                };
                let mut head = Vec::new();
                let mut buf = [0u8; 1024];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match s.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => head.extend_from_slice(&buf[..n]),
                    }
                }
                let _ = tx.send(String::from_utf8_lossy(&head).to_lowercase());
                let _ = s.write_all(&resp);
            }
        });
        (format!("http://127.0.0.1:{port}"), rx)
    }

    fn ok(body: &[u8]) -> Vec<u8> {
        let mut r = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        r.extend_from_slice(body);
        r
    }

    fn block_on<F: std::future::Future>(f: F) -> F::Output {
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(f)
    }

    fn request(url: String, w: u32, h: u32) -> Request {
        Request {
            key: ImageKey::Attachment(1, 400, 300),
            url,
            w,
            h,
            channel: Some(1),
        }
    }

    #[test]
    fn no_auth_header_on_cdn_requests() {
        let (base, heads) = server(vec![ok(&png(64, 32))]);
        let loader = block_on(async { Loader::for_test(&base) });
        let px = block_on(loader.load(&request(format!("{base}/a.png"), 32, 32))).unwrap();
        assert_eq!((px.width(), px.height()), (32, 16));
        let head = heads.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(head.starts_with("get /a.png "), "{head}");
        assert!(!head.contains("authorization"), "{head}");
        assert!(!head.contains("fake-token"), "{head}");
        // Off the allow list: refused before connecting.
        for url in ["https://evil.com/a.png", "http://cdn.discordapp.com/a.png"] {
            assert_eq!(
                block_on(Loader::new(None).unwrap().fetch(url)),
                Err(ImageError::NotAllowed)
            );
        }
    }

    #[test]
    fn no_redirects_followed() {
        let redirect = b"HTTP/1.1 302 Found\r\nLocation: /b.png\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec();
        let (base, heads) = server(vec![redirect, ok(&png(8, 8))]);
        let loader = Loader::for_test(&base);
        assert_eq!(
            block_on(loader.load(&request(format!("{base}/a.png"), 8, 8))).err(),
            Some(ImageError::Status(302))
        );
        assert!(heads.recv_timeout(Duration::from_secs(5)).is_ok());
        assert!(heads.recv_timeout(Duration::from_millis(300)).is_err());
    }

    #[test]
    fn body_over_cap_rejected() {
        let mut big = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n".to_vec();
        big.resize(big.len() + MAX_BODY + 1024, 0);
        let (base, _heads) = server(vec![big]);
        let loader = Loader::for_test(&base);
        assert_eq!(
            block_on(loader.fetch(&format!("{base}/big"))),
            Err(ImageError::TooLarge)
        );
    }

    fn req(channel: Option<u64>, key: ImageKey) -> Request {
        Request {
            key,
            url: String::new(),
            w: 1,
            h: 1,
            channel,
        }
    }

    #[test]
    fn stale_channel_requests_dropped() {
        let mut s = Scheduler::default();
        s.open(1);
        for id in 0..6 {
            assert!(s.push(req(Some(1), ImageKey::Attachment(id, 400, 300))));
        }
        assert!(!s.push(req(Some(1), ImageKey::Attachment(0, 400, 300))));
        assert!(s.push(req(Some(1), ImageKey::GuildIcon(9, 64))));
        let started: Vec<u64> = std::iter::from_fn(|| s.next().map(|(t, _)| t)).collect();
        assert_eq!(started.len(), MAX_CONCURRENT);
        // Running keys are not downloaded twice.
        assert!(!s.push(req(Some(1), ImageKey::Attachment(0, 400, 300))));

        let aborted = s.open(2);
        assert_eq!(aborted.len(), MAX_CONCURRENT);
        // Only the guild icon survives the switch.
        assert_eq!(s.queued(), 1);
        assert_eq!(s.running(), 0);
        for ticket in started {
            assert_eq!(s.finish(ticket), None);
        }
        let (icon, r) = s.next().unwrap();
        assert_eq!(r.key, ImageKey::GuildIcon(9, 64));
        // A late request of the old channel is dropped at once.
        assert!(!s.push(req(Some(1), ImageKey::Attachment(7, 400, 300))));
        assert!(s.push(req(Some(2), ImageKey::Attachment(0, 400, 300))));
        let (att, _) = s.next().unwrap();
        assert_eq!(s.finish(att), Some(ImageKey::Attachment(0, 400, 300)));
        // A guild icon is still delivered after another switch.
        s.open(3);
        assert_eq!(s.finish(icon), Some(ImageKey::GuildIcon(9, 64)));
    }

    #[test]
    fn requests_before_any_channel_go_stale() {
        let mut s = Scheduler::default();
        assert!(s.push(req(None, ImageKey::Emoji(1, 48))));
        let (t, _) = s.next().unwrap();
        assert_eq!(s.open(1), vec![t]);
        assert_eq!(s.finish(t), None);
    }

    #[test]
    fn queue_is_bounded() {
        let mut s = Scheduler::default();
        s.open(1);
        for id in 0..(MAX_QUEUED as u64 + 10) {
            s.push(req(Some(1), ImageKey::Attachment(id, 400, 300)));
        }
        assert_eq!(s.queued(), MAX_QUEUED);
        // The oldest were dropped.
        assert_eq!(s.next().unwrap().1.key, ImageKey::Attachment(10, 400, 300));
    }

    #[test]
    fn request_for_new_channel_survives_open_race() {
        const ROUNDS: u64 = 12;
        let (base, _heads) = server((0..ROUNDS).map(|_| ok(&png(4, 4))).collect());
        let loader = Loader::for_test(&base);
        let got = block_on(async {
            let (jobs_tx, mut jobs_rx) = mpsc::channel(JOB_CAPACITY);
            let (open_tx, open_rx) = watch::channel(Some(0));
            let (img_tx, mut img_rx) = mpsc::unbounded_channel();
            let emit = move |u: UiUpdate| {
                if let UiUpdate::Image { key, .. } = u {
                    let _ = img_tx.send(key);
                }
            };
            let driver = async {
                let mut got = 0;
                for round in 1..=ROUNDS {
                    // As in command_loop: the switch and a request of the new
                    // channel become ready in the same poll of `run`.
                    open_tx.send_replace(Some(round));
                    let key = ImageKey::Attachment(round, 4, 4);
                    jobs_tx
                        .try_send(Request {
                            key: key.clone(),
                            url: format!("{base}/{round}.png"),
                            w: 4,
                            h: 4,
                            channel: Some(round),
                        })
                        .unwrap();
                    match tokio::time::timeout(Duration::from_secs(3), img_rx.recv()).await {
                        Ok(Some(k)) if k == key => got += 1,
                        _ => break,
                    }
                }
                got
            };
            tokio::select! {
                () = run(loader, &mut jobs_rx, open_rx, &emit) => unreachable!(),
                got = driver => got,
            }
        });
        assert_eq!(got, ROUNDS);
    }

    static SLOW_STARTED: AtomicBool = AtomicBool::new(false);
    static SLOW_DONE: AtomicBool = AtomicBool::new(false);

    fn slow_decode(bytes: &[u8], w: u32, h: u32) -> Result<Pixels, ImageError> {
        SLOW_STARTED.store(true, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(400));
        SLOW_DONE.store(true, Ordering::SeqCst);
        decode(bytes, w, h)
    }

    #[test]
    fn decode_permit_held_until_decode_ends() {
        let (base, _heads) = server(vec![ok(&png(4, 4))]);
        let mut loader = Loader::for_test(&base);
        loader.decoder = slow_decode;
        let permits = Arc::clone(&loader.decoding);
        block_on(async move {
            let req = request(format!("{base}/a.png"), 4, 4);
            let task = tokio::spawn(async move { loader.load(&req).await });
            while !SLOW_STARTED.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            // A channel switch aborts the download mid-decode.
            task.abort();
            let _ = task.await;
            assert!(!SLOW_DONE.load(Ordering::SeqCst));
            // The blocking thread still decodes: no second decode may start.
            assert_eq!(permits.available_permits(), 0);
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while permits.available_permits() == 0 && std::time::Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert!(SLOW_DONE.load(Ordering::SeqCst));
            assert_eq!(permits.available_permits(), 1);
        });
    }

    fn panicking_decode(_: &[u8], _: u32, _: u32) -> Result<Pixels, ImageError> {
        panic!("decoder bug")
    }

    #[test]
    fn decode_panic_becomes_load_failure() {
        // Caught inside the blocking closure, so it also holds with the
        // release profile's own panic handling.
        assert_eq!(
            guarded(panicking_decode, &[], 1, 1).err(),
            Some(ImageError::Decode)
        );
        let (base, _heads) = server(vec![ok(&png(4, 4)), ok(&png(4, 4))]);
        let mut loader = Loader::for_test(&base);
        loader.decoder = panicking_decode;
        let req = request(format!("{base}/a.png"), 4, 4);
        assert_eq!(block_on(loader.load(&req)).err(), Some(ImageError::Decode));
        // The permit came back: the next image loads.
        loader.decoder = decode;
        assert!(block_on(loader.load(&req)).is_ok());
    }

    static SEEN_IN_DECODE: AtomicBool = AtomicBool::new(false);

    fn flag_checking_decode(_: &[u8], _: u32, _: u32) -> Result<Pixels, ImageError> {
        SEEN_IN_DECODE.store(in_decode(), Ordering::SeqCst);
        panic!("decoder bug")
    }

    #[test]
    fn in_decode_only_inside_guarded() {
        assert!(!in_decode());
        assert_eq!(
            guarded(flag_checking_decode, &[], 1, 1).err(),
            Some(ImageError::Decode)
        );
        assert!(SEEN_IN_DECODE.load(Ordering::SeqCst));
        // Cleared again even though the decoder panicked.
        assert!(!in_decode());
    }

    #[test]
    fn pixels_debug_shows_size_only() {
        let px = Pixels::Rgba(SharedPixelBuffer::new(400, 300));
        assert_eq!(format!("{px:?}"), "Pixels(400×300)");
    }

    #[test]
    fn same_avatar_and_side_share_pixels_across_panels() {
        let mut c = ImageCache::default();
        let px = Pixels::Rgba(SharedPixelBuffer::new(32, 32));
        for key in [
            ImageKey::Avatar,
            ImageKey::VoiceAvatar,
            ImageKey::ListAvatar,
        ] {
            let k = key(42, "ab12".into(), 32);
            assert!(c.insert(k.clone(), px.clone()));
            assert!(c.contains(&k) && c.get(&k).is_some());
            assert_eq!(c.used_bytes(), 32 * 32 * 4);
        }
        assert!(!c.contains(&ImageKey::Avatar(42, "ab12".into(), 40)));
        assert!(!c.contains(&ImageKey::ListAvatar(42, "ab13".into(), 32)));
    }

    #[test]
    fn megabyte_limit_includes_downloads_and_evicts_least_recent() {
        let mut c = ImageCache::default();
        c.set_limit(1);
        let px = Pixels::Rgba(SharedPixelBuffer::new(256, 256));
        let key = |id| ImageKey::Attachment(id, 256, 256);
        assert!(c.insert(key(1), px.clone()));
        assert!(c.insert(key(2), px.clone()));
        assert!(c.get(&key(1)).is_some());
        assert!(c.insert(key(3), px));
        assert!(c.contains(&key(1)) && !c.contains(&key(2)));
        assert!(c.used_bytes() + FILES_BYTES <= 1 << 20);
    }

    #[test]
    fn cache_respects_cap_and_clears() {
        let mut c = ImageCache::default();
        let px = Pixels::Rgba(SharedPixelBuffer::new(400, 300));
        for id in 0..100 {
            c.insert(ImageKey::Attachment(id, 400, 300), px.clone());
            assert!(c.used_bytes() <= CACHE_BYTES);
        }
        assert!(c.get(&ImageKey::Attachment(99, 400, 300)).is_some());
        assert!(c.get(&ImageKey::Attachment(0, 400, 300)).is_none());
        c.clear();
        assert_eq!(c.used_bytes(), 0);
    }

    #[test]
    fn clips_wait_once_and_only_small_ones() {
        for hash in 1..=3 {
            keep_clip(hash, &Arc::from([hash as u8]));
        }
        keep_clip(4, &vec![0; MAX_CLIP + 1].into());
        assert_eq!(take_clip(3).as_deref(), Some(&[3][..]));
        assert!(take_clip(3).is_none() && take_clip(1).is_none() && take_clip(4).is_none());
        assert!(take_clip(2).is_some());
    }

    #[test]
    fn only_pictures_with_transparency_keep_the_alpha_byte() {
        assert!(matches!(decode(&png(8, 8), 8, 8).unwrap(), Pixels::Rgb(_)));
        let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([10, 20, 30, 40]));
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, ImageFormat::Png).unwrap();
        let px = decode(&out.into_inner(), 8, 8).unwrap();
        assert!(matches!(px, Pixels::Rgba(_)));
        assert_eq!(&px.as_bytes()[..4], &[10, 20, 30, 40]);
    }

    #[test]
    fn pictures_off_screen_leave_and_small_images_stay() {
        let mut c = ImageCache::default();
        let px = Pixels::Rgba(SharedPixelBuffer::new(4, 4));
        let (seen, gone) = (
            ImageKey::Attachment(1, 4, 4),
            ImageKey::EmbedThumb(2, 0, 0, 4, 4),
        );
        let avatar = ImageKey::Avatar(3, "a".into(), 40);
        for k in [&seen, &gone, &avatar] {
            c.insert(k.clone(), px.clone());
        }
        let keep = HashSet::from([&seen]);
        assert!(c.keep_only(&keep));
        assert!(c.contains(&seen) && c.contains(&avatar) && !c.contains(&gone));
        assert!(!c.keep_only(&keep), "nothing else to let go");
    }

    /// Coming back to a picture decodes the file again: one download.
    #[test]
    fn picture_is_downloaded_once() {
        let (base, heads) = server(vec![ok(&png(64, 32))]);
        let loader = Loader::for_test(&base);
        let req = request(format!("{base}/a.png"), 32, 32);
        let first = block_on(loader.load(&req)).unwrap();
        assert_eq!(block_on(loader.load(&req)), Ok(first));
        assert_eq!(heads.try_iter().count(), 1);
        // Avatars are not kept: their pixels never leave the cache first.
        let (base, _heads) = server(vec![ok(&png(8, 8))]);
        let loader = Loader::for_test(&base);
        let mut req = request(format!("{base}/b.png"), 8, 8);
        req.key = ImageKey::Avatar(1, "b".into(), 8);
        assert!(block_on(loader.load(&req)).is_ok());
        assert!(loader.files.get(&req.url).is_none());
    }
}
