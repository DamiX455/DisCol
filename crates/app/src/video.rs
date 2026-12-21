//! CPU decoder for the single focused stream, plus the RTP pipelines on
//! both sides of a call: [`Receiver`] (RTP, DAVE, decoder) for the focused
//! stream and [`Sender`] (DAVE, packetizer, RTX) for our camera or screen.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dl_voice::protocol::VideoSsrc;
use dl_voice::rtp::RtpHeader;
use dl_voice::video_rtp::{self, Depacketizer, VideoPacket};
use dl_voice::{E2ee, Transport, rtcp};

use VideoError::{Malformed, NeedsKeyframe, TooLarge, Unsupported};
use openh264::decoder::Decoder;
use openh264::formats::YUVSource;
use slint::{Rgb8Pixel, SharedPixelBuffer};

#[cfg(windows)]
use crate::video_decode::rotate;
use crate::voice_session::vlog;

/// Only the Windows build decodes calls; elsewhere pictures stay as sent.
#[cfg(not(windows))]
fn rotate(src: &[u8], size: (u16, u16), _: u8, out: &mut [u8]) -> (u16, u16) {
    out.copy_from_slice(src);
    size
}

const MAX_FRAME: usize = 1024 * 1024; // Same bound as the RTP reassembler.
// OpenH264 grows its NAL table in fixed increments and copies it each time.
const MAX_NALS: usize = 512;
// Bound the native DPB to two references at 1080p or four at 720p.
const MAX_REFERENCE_MBS: u32 = 16_384;
// The longest and the shortest side: a phone may send 1080 × 1920.
const MAX_LONG: u32 = 1920;
const MAX_SHORT: u32 = 1080;

fn fits(w: u32, h: u32) -> bool {
    w.max(h) <= MAX_LONG && w.min(h) <= MAX_SHORT
}

/// Keep this lease until the UI replaces `Image::from_rgb8((*frame).clone())`.
pub type FrameRef = Arc<SharedPixelBuffer<Rgb8Pixel>>;

#[derive(Debug, PartialEq, Eq)]
pub enum VideoError {
    Malformed,
    TooLarge,
    /// Unsupported codec features, including B slices.
    Unsupported,
    /// Dropped before decode. Request an IDR via the receiver's PLI limiter.
    NeedsKeyframe,
    Decode,
}

/// One owner per focused stream. Open the codec only after the first valid SPS.
pub struct VideoDecoder {
    codec: Option<Decoder>,
    pool: FramePool,
    stream: StreamConfig,
    needs_keyframe: bool,
}

impl VideoDecoder {
    pub fn new(w: u32, h: u32) -> Self {
        let mut decoder = Self {
            codec: None,
            pool: FramePool::default(),
            stream: StreamConfig::new(),
            needs_keyframe: false,
        };
        decoder.set_panel(w, h);
        decoder
    }

    /// Fit the next picture to the panel in physical pixels, keeping the DPB.
    pub fn set_panel(&mut self, w: u32, h: u32) {
        self.pool.max_w = w.clamp(1, 1280);
        self.pool.max_h = h.clamp(1, 720);
    }

    /// Stays set across dependent pictures until the codec accepts an IDR.
    #[cfg(test)]
    pub fn needs_keyframe(&self) -> bool {
        self.needs_keyframe
    }

    /// `turn`: quarter turns clockwise to show it upright.
    pub fn set_turn(&mut self, turn: u8) {
        self.pool.turn = turn & 3;
    }

    /// One complete Annex B access unit. None means no picture or a busy UI.
    pub fn decode(&mut self, annexb_frame: &[u8]) -> Result<Option<FrameRef>, VideoError> {
        self.decode_at(annexb_frame, Instant::now())
    }

    fn decode_at(&mut self, frame: &[u8], now: Instant) -> Result<Option<FrameRef>, VideoError> {
        let result = crate::images::catch_decode(|| {
            // A rejected AU must not replace cached parameter sets or move the
            // cooldown. Charge an admitted resize even if native decode fails.
            let mut next = self.stream.clone();
            let picture = validate(frame, &mut next, now)?;
            if self.needs_keyframe && picture == Picture::NonIdr {
                return Err(NeedsKeyframe);
            }
            self.stream = next;
            let codec = match &mut self.codec {
                Some(codec) => codec,
                None => self
                    .codec
                    .insert(Decoder::new().map_err(|_| VideoError::Decode)?),
            };
            let output = codec.decode_into(frame, &mut self.pool)?;
            if picture == Picture::Idr {
                self.needs_keyframe = false;
            }
            Ok(output)
        });
        let result = result.unwrap_or_else(|_| {
            // Never reuse a half-updated codec after an unwind.
            self.reset();
            Err(VideoError::Decode)
        });
        if matches!(result, Err(NeedsKeyframe)) {
            self.needs_keyframe = true;
        }
        result
    }

    /// Pictures copied on write since this decoder started (see [`Shown`]).
    #[cfg(any(test, feature = "mock"))]
    pub fn copies(&self) -> u32 {
        self.pool.copies
    }

    /// Drop the reference pictures and all pool leases owned by this stream.
    pub fn reset(&mut self) {
        let turn = self.pool.turn;
        *self = Self::new(self.pool.max_w, self.pool.max_h);
        self.pool.turn = turn;
    }
}

/// The picture on screen: the Slint image and its pool lease. The lease is
/// let go only after the window property holds the next image, so the
/// decoder never writes into pixels Slint still shows (no copy on write).
#[derive(Default)]
pub struct Shown {
    image: Option<slint::Image>,
    lease: Option<FrameRef>,
}

impl Shown {
    /// `set` puts the new image in the window; the old image and then its
    /// lease are dropped afterwards.
    pub fn replace(&mut self, frame: FrameRef, set: impl FnOnce(slint::Image)) {
        let image = slint::Image::from_rgb8((*frame).clone());
        set(image.clone());
        self.image = Some(image);
        self.lease = Some(frame);
    }

    /// Nothing shown: `set` clears the property, then the lease goes.
    pub fn clear(&mut self, set: impl FnOnce(slint::Image)) {
        set(slint::Image::default());
        self.image = None;
        self.lease = None;
    }

    pub fn is_empty(&self) -> bool {
        self.lease.is_none()
    }
}

/// What one datagram of the focused stream gave.
#[derive(Debug)]
pub enum Received {
    Picture(FrameRef),
    /// The stream uses something the decoder refuses (B-frames, profile).
    Unsupported,
}

/// What is known of the stream itself, not of the picture on screen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StreamInfo {
    /// As its sender encodes it (0: not known yet).
    pub width: u16,
    pub height: u16,
    pub fps: u16,
}

impl StreamInfo {
    /// «1080p 60 FPS», with what is known; empty with nothing.
    pub fn label(self) -> String {
        let lines = self.width.min(self.height);
        match (lines, self.fps) {
            (0, _) => String::new(),
            (lines, 0) => format!("{lines}p"),
            (lines, fps) => format!("{lines}p {fps} FPS"),
        }
    }
}

/// Frames per second over [`FPS_WINDOW`].
struct FrameRate {
    since: Instant,
    frames: u32,
    fps: u16,
}

const FPS_WINDOW: Duration = Duration::from_secs(3);

impl FrameRate {
    fn new(now: Instant) -> Self {
        Self {
            since: now,
            frames: 0,
            fps: 0,
        }
    }

    fn frame(&mut self, now: Instant) {
        self.frames += 1;
        let elapsed = now.saturating_duration_since(self.since);
        if elapsed < FPS_WINDOW {
            return;
        }
        let real = self.frames as f32 / elapsed.as_secs_f32();
        // A few lost frames do not make «59 FPS».
        self.fps = [15u16, 20, 24, 30, 60, 90, 120]
            .into_iter()
            .find(|&n| (real - f32::from(n)).abs() <= f32::from(n) * 0.08)
            .unwrap_or(real.round() as u16);
        self.since = now;
        self.frames = 0;
    }
}

/// Without a picture for this long, the log says where it got stuck.
pub const NO_PICTURE: Duration = Duration::from_secs(10);

/// How far the received video got, for `voz.log` (never who or what).
struct Trail {
    /// «cámara» or «directo».
    what: &'static str,
    packets: u32,
    frames: u32,
    opened: u32,
    pictures: u32,
    last: Instant,
    stuck: bool,
}

impl Trail {
    fn new(what: &'static str, now: Instant) -> Self {
        Self {
            what,
            packets: 0,
            frames: 0,
            opened: 0,
            pictures: 0,
            last: now,
            stuck: false,
        }
    }

    fn picture(&mut self, now: Instant) -> Option<&'static str> {
        self.last = now;
        self.pictures = self.pictures.saturating_add(1);
        let back = std::mem::take(&mut self.stuck);
        if self.pictures == 1 {
            return Some(t!("primer fotograma"));
        }
        back.then_some(t!("vuelve la imagen"))
    }

    /// The step it is stuck at, once per cut.
    fn check(&mut self, now: Instant, missing_idr: bool) -> Option<&'static str> {
        if self.stuck || now.saturating_duration_since(self.last) < NO_PICTURE {
            return None;
        }
        self.stuck = true;
        let step = if self.packets == 0 {
            t!("no llegan paquetes")
        } else if self.frames == 0 {
            t!("llegan paquetes, pero ningún fotograma completo")
        } else if self.opened == 0 {
            t!("no se puede descifrar (DAVE)")
        } else if missing_idr {
            t!("falta un fotograma clave")
        } else {
            t!("el decodificador no da imágenes")
        };
        // Counted again from here for the next cut.
        (self.packets, self.frames, self.opened) = (0, 0, 0);
        Some(step)
    }
}

/// The focused stream of one user: depacketizer, DAVE and decoder. Dropping
/// it frees the decoder and its pool (one per call at most).
/// E10: decoding runs on the network thread, so it may take at most this
/// much of each [`DECODE_WINDOW`]; past it the stream skips to an IDR.
pub const DECODE_BUDGET: Duration = Duration::from_millis(300);
pub const DECODE_WINDOW: Duration = Duration::from_secs(1);

/// Decode time spent in the current window.
pub struct DecodeBudget {
    window: Instant,
    spent: Duration,
    limit: Duration,
}

impl DecodeBudget {
    pub fn new(now: Instant) -> Self {
        Self {
            window: now,
            spent: Duration::ZERO,
            limit: DECODE_BUDGET,
        }
    }

    /// Whether a frame may be decoded now.
    pub fn allow(&mut self, now: Instant) -> bool {
        if now.saturating_duration_since(self.window) >= DECODE_WINDOW {
            self.window = now;
            self.spent = Duration::ZERO;
        }
        self.spent < self.limit
    }

    pub fn charge(&mut self, took: Duration) {
        self.spent += took;
    }

    /// Tests that pump a whole fixture faster than real time.
    #[cfg(test)]
    fn unlimited() -> Self {
        Self {
            limit: Duration::MAX,
            ..Self::new(Instant::now())
        }
    }
}

/// E10: one per call, shared by every receiver of it (our voice camera
/// focus and a watched Go Live) and kept when the SSRC changes. Decoding
/// stays within [`DECODE_BUDGET`] per second in total, and a new receiver
/// inherits the last picture size and resize time, so rotating SSRCs
/// neither refills the budget nor skips the resize cooldown.
#[derive(Clone)]
pub struct DecodeQuota(Arc<std::sync::Mutex<Quota>>);

struct Quota {
    budget: DecodeBudget,
    resolution: Option<Resolution>,
    last_change: Option<Instant>,
}

impl Default for DecodeQuota {
    fn default() -> Self {
        Self(Arc::new(std::sync::Mutex::new(Quota {
            budget: DecodeBudget::new(Instant::now()),
            resolution: None,
            last_change: None,
        })))
    }
}

impl DecodeQuota {
    fn lock(&self) -> std::sync::MutexGuard<'_, Quota> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Tests that pump a whole fixture faster than real time.
    #[cfg(test)]
    fn unlimited() -> Self {
        let quota = Self::default();
        quota.lock().budget = DecodeBudget::unlimited();
        quota
    }

    #[cfg(test)]
    fn spend_all(&self) {
        self.lock().budget.charge(DECODE_BUDGET);
    }
}

pub struct Receiver {
    pub user: u64,
    pub stream: VideoSsrc,
    depack: Depacketizer,
    decoder: VideoDecoder,
    quota: DecodeQuota,
    since: Instant,
    wire: Vec<u8>,
    plain: Vec<u8>,
    rtcp: Vec<u8>,
    /// «Unsupported» was already reported: once per receiver, not per frame.
    unsupported: bool,
    /// Decoding in `dl-video-helper.exe` (hardware when it can): only
    /// panel-sized pictures come back. `None`: OpenH264 in this process.
    #[cfg(windows)]
    helper: Option<crate::video_decode::DecodeClient>,
    /// The helper waits for an IDR: at the start, after a full queue or
    /// after its own decode error.
    helper_idr: bool,
    /// Quarter turns to show the camera upright, as last announced.
    turn: u8,
    info: StreamInfo,
    rate: FrameRate,
    trail: Trail,
}

/// app_mock: whether the real Slint renderer kept an old picture alive
/// (each copy-on-write of a pool buffer counts), checked on every switch.
#[cfg(feature = "mock")]
impl Drop for Receiver {
    fn drop(&mut self) {
        eprintln!(
            "vídeo: receptor cerrado, {} copias al escribir",
            self.copies()
        );
    }
}

impl Receiver {
    /// `own_ssrc`: our audio SSRC, the RTCP sender.
    /// `quota`: the call's, shared with its other receivers (E10).
    pub fn new(
        own_ssrc: u32,
        user: u64,
        stream: VideoSsrc,
        panel: (u32, u32),
        quota: DecodeQuota,
    ) -> Self {
        let now = Instant::now();
        Self {
            user,
            stream,
            depack: Depacketizer::new(own_ssrc, stream.ssrc),
            decoder: VideoDecoder::new(panel.0, panel.1),
            quota,
            since: now,
            wire: Vec::new(),
            plain: Vec::new(),
            rtcp: Vec::new(),
            unsupported: false,
            #[cfg(windows)]
            helper: crate::video_decode::available()
                .then(|| crate::video_decode::DecodeClient::start(clamp_panel(panel)).ok())
                .flatten(),
            helper_idr: true,
            turn: 0,
            info: StreamInfo::default(),
            rate: FrameRate::new(now),
            trail: Trail::new(t!("cámara"), now),
        }
    }

    /// The same for a Go Live: only the log tells them apart.
    pub fn of_stream(mut self, stream: bool) -> Self {
        if stream {
            self.trail.what = "directo";
        }
        self
    }

    /// Size and rate of what the sender encodes, as far as known.
    pub fn info(&self) -> StreamInfo {
        StreamInfo {
            fps: self.rate.fps,
            ..self.info
        }
    }

    fn log(&self, text: &str) {
        vlog::line(&format!("vídeo ({}): {text}", self.trail.what));
    }

    /// A picture is on its way to the window.
    fn shown(&mut self) {
        if let Some(text) = self.trail.picture(Instant::now()) {
            let StreamInfo { width, height, .. } = self.info;
            let turn = u32::from(self.turn) * 90;
            self.log(&format!("{text} ({width}×{height}, giro {turn}°)"));
        }
    }

    pub fn set_panel(&mut self, (w, h): (u32, u32)) {
        self.decoder.set_panel(w, h);
        #[cfg(windows)]
        if let Some(helper) = &self.helper {
            helper.set_panel(clamp_panel((w, h)));
        }
    }

    /// The next picture the helper decoded. Never resolves while decoding
    /// runs in this process. A helper that fails hands decoding back to
    /// OpenH264 here, from the next IDR on.
    #[cfg(windows)]
    pub async fn next_decoded(&mut self) -> Received {
        use crate::video_decode::Decoded;
        loop {
            let Some(helper) = &mut self.helper else {
                return std::future::pending().await;
            };
            match helper.next().await {
                Decoded::Picture(frame) => {
                    self.shown();
                    return Received::Picture(frame);
                }
                Decoded::Keyframe => {
                    self.helper_idr = true;
                    self.depack.request_keyframe();
                }
                Decoded::Ready(hardware) => eprintln!(
                    "vídeo: decodificación en el auxiliar ({})",
                    if hardware { "hardware" } else { "software" }
                ),
                Decoded::Failed(reason) => {
                    self.log(&format!("el auxiliar no decodifica ({reason}); uso la CPU"));
                    self.helper = None;
                    self.decoder.needs_keyframe = true;
                    self.depack.request_keyframe();
                }
            }
        }
    }

    /// Whether a datagram is RTP of this stream (primary or RTX), before
    /// authenticating it.
    pub fn owns(&self, packet: &[u8]) -> bool {
        packet
            .get(8..12)
            .map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
            .is_some_and(|ssrc| ssrc == self.stream.ssrc || Some(ssrc) == self.stream.rtx_ssrc)
    }

    /// One datagram of this stream. Returns the newest picture it completed.
    pub fn on_packet(
        &mut self,
        packet: &[u8],
        transport: &Transport,
        e2ee: &mut E2ee,
    ) -> Option<Received> {
        let mut turn = None;
        let packet = transport.open_video_turned(packet, self.stream, &mut self.wire, &mut turn)?;
        // Phones only say it on the last packet of each keyframe: the frame
        // it completes is decoded below, already with it.
        if let Some(turn) = turn {
            self.turn = turn;
        }
        let first = self.trail.packets == 0 && self.trail.pictures == 0 && !self.trail.stuck;
        self.trail.packets = self.trail.packets.saturating_add(1);
        let mut next = self.depack.push(packet);
        let mut last = None;
        while let Some(frame) = next {
            if let Some(got) = self.decode(&frame, e2ee) {
                last = Some(got);
            }
            next = self.depack.take_ready();
        }
        if first {
            self.log("primer paquete");
        }
        last
    }

    fn decode(&mut self, frame: &[u8], e2ee: &mut E2ee) -> Option<Received> {
        self.trail.frames = self.trail.frames.saturating_add(1);
        if !e2ee.decrypt_video(self.user, frame, &mut self.plain) {
            // No key yet or a bad frame: wait for the next IDR.
            self.depack.request_keyframe();
            return None;
        }
        self.trail.opened = self.trail.opened.saturating_add(1);
        self.rate.frame(Instant::now());
        if let Some((w, h)) = picture_size(&self.plain) {
            (self.info.width, self.info.height) = (w, h);
        }
        #[cfg(windows)]
        if let Some(helper) = &self.helper {
            // The helper decodes on its own: the network thread only copies
            // the access unit into its queue.
            if self.helper_idr && !has_idr(&self.plain) {
                self.depack.request_keyframe();
            } else if helper.push(&self.plain, self.turn) {
                self.helper_idr = false;
            } else {
                self.helper_idr = true;
                self.depack.request_keyframe();
            }
            return None;
        }
        let now = Instant::now();
        {
            let mut quota = self.quota.lock();
            if !quota.budget.allow(now) {
                // Behind: drop this frame and every one after it until an
                // IDR, asked for at the PLI pace.
                self.decoder.needs_keyframe = true;
                self.depack.request_keyframe();
                return None;
            }
            self.decoder
                .stream
                .adopt(quota.resolution, quota.last_change);
        }
        self.decoder.set_turn(self.turn);
        let decoded = self.decoder.decode(&self.plain);
        let mut quota = self.quota.lock();
        quota.budget.charge(now.elapsed());
        quota.resolution = self.decoder.stream.resolution.or(quota.resolution);
        quota.last_change = self.decoder.stream.last_change.max(quota.last_change);
        drop(quota);
        match decoded {
            Ok(picture) => {
                if picture.is_some() {
                    self.shown();
                }
                picture.map(Received::Picture)
            }
            Err(Unsupported) => {
                if std::mem::replace(&mut self.unsupported, true) {
                    return None;
                }
                self.log("formato no compatible");
                Some(Received::Unsupported)
            }
            Err(_) => {
                self.depack.request_keyframe();
                None
            }
        }
    }

    /// Every 500 ms, with or without traffic: PLI while a keyframe is
    /// missing and a Receiver Report every 5 s, sealed for the transport.
    pub fn poll_rtcp(
        &mut self,
        now: Instant,
        transport: &mut Transport,
        mut send: impl FnMut(&[u8]),
    ) {
        #[cfg(windows)]
        let missing = match &self.helper {
            Some(_) => self.helper_idr,
            None => self.decoder.needs_keyframe,
        };
        #[cfg(not(windows))]
        let missing = self.decoder.needs_keyframe;
        if let Some(step) = self.trail.check(now, missing) {
            self.log(&format!("10 s sin imagen: {step}"));
        }
        if let Some(pli) = self.depack.take_pli(now)
            && transport.seal_rtcp(&pli, &mut self.rtcp).is_some()
        {
            send(&self.rtcp);
        }
        let elapsed = now.saturating_duration_since(self.since);
        if let Some(rr) = self.depack.poll_report(elapsed)
            && transport.seal_rtcp(&rr, &mut self.rtcp).is_some()
        {
            send(&self.rtcp);
        }
    }

    #[cfg(any(test, feature = "mock"))]
    fn copies(&self) -> u32 {
        self.decoder.copies()
    }
}

/// Largest picture the app keeps, in physical pixels: the panel at full
/// screen is scaled up by Slint. Two such pictures are ~5.5 MB.
pub const PANEL_MAX: (u32, u32) = (1280, 720);

fn clamp_panel((w, h): (u32, u32)) -> (u32, u32) {
    (w.clamp(1, PANEL_MAX.0), h.clamp(1, PANEL_MAX.1))
}

/// The size in the SPS of an access unit that has one, whatever it is: this
/// only labels the picture, the limits are checked when decoding here.
fn picture_size(au: &[u8]) -> Option<(u16, u16)> {
    // AUD, SPS: the parameter sets always come first.
    let sps = openh264::nal_units(au)
        .take(3)
        .find(|nal| nal.get(3).is_some_and(|h| h & 31 == 7))?;
    let (_, size) = Bits::new(sps.get(4..)?).any_sps().ok()?;
    let (w, h) = size.visible;
    Some((u16::try_from(w).ok()?, u16::try_from(h).ok()?))
}

/// Whether an Annex B access unit holds an IDR slice (NAL type 5).
fn has_idr(au: &[u8]) -> bool {
    au.windows(4)
        .any(|w| w[..3] == [0, 0, 1] && w[3] & 0x1f == 5)
}

/// Packets kept for RTX: about 0.3 MB, a few frames of 720p.
/// RTX limits for NACKs, which come from the network.
const RTX_PER_RTCP: u32 = 64;
const RTX_PER_SECOND: u32 = 400;
const HISTORY: usize = 256;

struct Sent {
    seq: u16,
    ts: u32,
    marker: bool,
    payload: Vec<u8>,
}

/// Our outgoing stream: DAVE per frame, H.264 packetizer, transport and
/// a short history to answer NACKs over RTX.
pub struct Sender {
    pub codec: video_rtp::Codec,
    stream: VideoSsrc,
    seq: u16,
    rtx_seq: u16,
    history: VecDeque<Sent>,
    /// RTX packets left in the current second, and when it started.
    rtx_budget: u32,
    rtx_window: Instant,
    encrypted: Vec<u8>,
    wire: Vec<u8>,
}

impl Sender {
    pub fn new(stream: VideoSsrc) -> Self {
        // Random first sequence numbers: the SSRC stays the same when the
        // camera comes back in the same call, and a sequence going back
        // to 0 would look like old packets to the SFU and the viewers.
        use std::hash::{BuildHasher, RandomState};
        let random = RandomState::new().hash_one(stream.ssrc);
        Self {
            stream,
            codec: video_rtp::Codec::H264,
            seq: random as u16,
            rtx_seq: (random >> 16) as u16,
            history: VecDeque::with_capacity(HISTORY),
            rtx_budget: RTX_PER_SECOND,
            rtx_window: Instant::now(),
            encrypted: Vec::new(),
            wire: Vec::new(),
        }
    }

    /// One access unit from the helper, `ts` on the 90 kHz clock. `false`
    /// if DAVE or the packetizer refused it (ask for a keyframe then).
    pub fn send(
        &mut self,
        ts: u32,
        frame: &[u8],
        keyframe: bool,
        transport: &mut Transport,
        e2ee: &mut E2ee,
        mut send: impl FnMut(&[u8]),
    ) -> bool {
        if !e2ee.encrypt_video_as(self.codec, frame, &mut self.encrypted) {
            return false;
        }
        let Self {
            stream,
            seq,
            history,
            encrypted,
            wire,
            ..
        } = self;
        let header = RtpHeader {
            seq: *seq,
            ts,
            ssrc: stream.ssrc,
        };
        let codec = self.codec;
        let sent = video_rtp::packetize_as(codec, keyframe, header, encrypted, |p| {
            *seq = p.header.seq.wrapping_add(1);
            transport.seal_video_as(codec, p, wire)?;
            send(wire);
            let reused = (history.len() == HISTORY).then(|| history.pop_front());
            let mut payload = reused.flatten().map(|s| s.payload).unwrap_or_default();
            payload.clear();
            payload.extend_from_slice(p.payload);
            history.push_back(Sent {
                seq: p.header.seq,
                ts: p.header.ts,
                marker: p.marker,
                payload,
            });
            Some(())
        });
        sent.is_some()
    }

    /// A decrypted RTCP datagram: NACKed packets go out again over RTX.
    /// Returns whether a PLI or NACK asked for a keyframe of our stream.
    /// The NACK comes from the network: each packet goes out at most once
    /// per datagram, at most [`RTX_PER_RTCP`] per datagram and
    /// [`RTX_PER_SECOND`] per second.
    pub fn on_rtcp(
        &mut self,
        plain: &[u8],
        transport: &mut Transport,
        send: impl FnMut(&[u8]),
    ) -> bool {
        self.on_rtcp_at(plain, Instant::now(), transport, send)
    }

    fn on_rtcp_at(
        &mut self,
        plain: &[u8],
        now: Instant,
        transport: &mut Transport,
        mut send: impl FnMut(&[u8]),
    ) -> bool {
        let codec = self.codec;
        let wanted = rtcp::requests_keyframe(plain, self.stream.ssrc);
        if now.saturating_duration_since(self.rtx_window) >= Duration::from_secs(1) {
            self.rtx_window = now;
            self.rtx_budget = RTX_PER_SECOND;
        }
        if let Some(rtx_ssrc) = self.stream.rtx_ssrc {
            let Self {
                history,
                rtx_seq,
                rtx_budget,
                wire,
                stream,
                ..
            } = self;
            // One bit per history slot: already resent for this datagram.
            let mut resent = [0u64; HISTORY / 64];
            let mut left = RTX_PER_RTCP.min(*rtx_budget);
            // E16: the walk stops once the budget is spent.
            rtcp::nacked_while(plain, stream.ssrc, |lost| {
                if left == 0 {
                    return false;
                }
                // The history is contiguous: index by distance.
                let Some(first) = history.front().map(|s| s.seq) else {
                    return false;
                };
                let i = usize::from(lost.wrapping_sub(first));
                let Some(sent) = history.get(i).filter(|s| s.seq == lost) else {
                    return true;
                };
                if resent[i / 64] & (1 << (i % 64)) != 0 {
                    return true;
                }
                resent[i / 64] |= 1 << (i % 64);
                left -= 1;
                *rtx_budget -= 1;
                let packet = VideoPacket {
                    header: RtpHeader {
                        seq: sent.seq,
                        ts: sent.ts,
                        ssrc: stream.ssrc,
                    },
                    marker: sent.marker,
                    payload: &sent.payload,
                };
                let rtx = RtpHeader {
                    seq: *rtx_seq,
                    ts: sent.ts,
                    ssrc: rtx_ssrc,
                };
                if transport
                    .seal_video_rtx_as(codec, packet, rtx, wire)
                    .is_some()
                {
                    *rtx_seq = rtx_seq.wrapping_add(1);
                    send(wire);
                }
                true
            });
        }
        wanted
    }
}

/// Keep the back end's borrowed YUV planes inside the decode call. A software
/// Media Foundation implementation can feed the same pool without COM in the UI.
trait Backend {
    fn decode_into(
        &mut self,
        frame: &[u8],
        pool: &mut FramePool,
    ) -> Result<Option<FrameRef>, VideoError>;
}

impl Backend for Decoder {
    fn decode_into(
        &mut self,
        frame: &[u8],
        pool: &mut FramePool,
    ) -> Result<Option<FrameRef>, VideoError> {
        match self.decode(frame).map_err(|_| VideoError::Decode)? {
            Some(yuv) => pool.render(&yuv),
            None => Ok(None),
        }
    }
}

#[derive(Default)]
struct FramePool {
    max_w: u32,
    max_h: u32,
    slots: [Option<FrameRef>; 3],
    /// Quarter turns clockwise, and the picture before turning it.
    turn: u8,
    side: Option<SharedPixelBuffer<Rgb8Pixel>>,
    /// Pictures whose pixels were copied on write because something (a
    /// Slint `Image` without its lease) still shared the buffer.
    copies: u32,
}

impl FramePool {
    fn fit(&self, w: u32, h: u32) -> (u32, u32) {
        if w <= self.max_w && h <= self.max_h {
            (w, h)
        } else if w * self.max_h >= h * self.max_w {
            (self.max_w, ((h * self.max_w + w / 2) / w).max(1))
        } else {
            (((w * self.max_h + h / 2) / h).max(1), self.max_h)
        }
    }

    fn render(&mut self, yuv: &impl YUVSource) -> Result<Option<FrameRef>, VideoError> {
        let (w, h) = yuv.dimensions();
        if w == 0 || h == 0 || !fits(w as u32, h as u32) {
            return Err(TooLarge);
        }
        let turn = self.turn;
        let (tw, th) = if turn & 1 == 1 {
            self.fit(h as u32, w as u32)
        } else {
            self.fit(w as u32, h as u32)
        };
        if turn == 0 {
            self.side = None;
        } else {
            let (sw, sh) = if turn & 1 == 1 { (th, tw) } else { (tw, th) };
            let side = self
                .side
                .get_or_insert_with(|| SharedPixelBuffer::new(sw, sh));
            if (side.width(), side.height()) != (sw, sh) {
                *side = SharedPixelBuffer::new(sw, sh);
            }
            scale(yuv, side)?;
        }
        // Fill slots in order. One displayed frame needs just two buffers.
        for slot in &mut self.slots {
            let frame = slot.get_or_insert_with(|| Arc::new(SharedPixelBuffer::new(tw, th)));
            let Some(buffer) = Arc::get_mut(frame) else {
                continue;
            };
            if (buffer.width(), buffer.height()) != (tw, th) {
                *buffer = SharedPixelBuffer::new(tw, th);
            }
            // H3: a unique `Arc` does not prove that the pixels are unique.
            let before = buffer.as_bytes().as_ptr();
            match &self.side {
                Some(side) => {
                    let size = (side.width() as u16, side.height() as u16);
                    rotate(side.as_bytes(), size, turn, buffer.make_mut_bytes());
                }
                None => scale(yuv, buffer)?,
            }
            if buffer.as_bytes().as_ptr() != before {
                self.copies += 1;
            }
            let output = Arc::clone(frame);
            // Reclaim the overflow buffer when the UI catches up.
            if self.slots[2].as_mut().and_then(Arc::get_mut).is_some() {
                self.slots[2] = None;
            }
            return Ok(Some(output));
        }
        // All three are busy. The codec still consumed the reference picture.
        Ok(None)
    }
}

/// Nearest-neighbour I420 -> limited-range BT.601 RGB, directly into Slint.
/// Compute horizontal coordinates once per image, even for a non-integer ratio.
fn scale(yuv: &impl YUVSource, out: &mut SharedPixelBuffer<Rgb8Pixel>) -> Result<(), VideoError> {
    let (w, h) = yuv.dimensions();
    let (sy, su, sv) = yuv.strides();
    let (y, u, v) = (yuv.y(), yuv.u(), yuv.v());
    let (tw, th) = (out.width() as usize, out.height() as usize);
    for (plane, stride, width, height) in [
        (y, sy, w, h),
        (u, su, w.div_ceil(2), h.div_ceil(2)),
        (v, sv, w.div_ceil(2), h.div_ceil(2)),
    ] {
        if stride < width || plane.len() / stride < height {
            return Err(Malformed);
        }
    }
    let mut xs = [0u16; 1280];
    for (i, x) in xs[..tw].iter_mut().enumerate() {
        *x = (i * w / tw) as u16;
    }
    for (row, dst) in out
        .make_mut_bytes()
        .as_chunks_mut::<3>()
        .0
        .chunks_exact_mut(tw)
        .enumerate()
    {
        let src = row * h / th;
        let y = &y[src * sy..];
        let u = &u[src / 2 * su..];
        let v = &v[src / 2 * sv..];
        dl_pixels::i420_row(y, u, v, &xs, dst);
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Resolution {
    coded: (u32, u32),
    visible: (u32, u32),
    /// E10: OpenH264 rebuilds its picture buffer for a new reference
    /// count too, so it is part of the size.
    refs: u32,
}

// A slice can switch back to an older SPS through its PPS without sending
// another SPS. Track both bounded ID spaces before OpenH264 can resize its DPB.
#[derive(Clone)]
struct StreamConfig {
    sps: [Option<Resolution>; 32],
    pps: [Option<u8>; 256],
    resolution: Option<Resolution>,
    picture_size: Option<Resolution>,
    last_change: Option<Instant>,
}

impl StreamConfig {
    fn new() -> Self {
        Self {
            sps: [None; 32],
            pps: [None; 256],
            resolution: None,
            picture_size: None,
            last_change: None,
        }
    }

    /// E10: a new receiver of the call starts from the call's last size
    /// and resize time, so its first different size waits out the
    /// cooldown too.
    fn adopt(&mut self, resolution: Option<Resolution>, last_change: Option<Instant>) {
        if self.resolution.is_none() {
            self.resolution = resolution;
        }
        self.last_change = self.last_change.max(last_change);
    }

    fn check_resolution(&mut self, size: Resolution, now: Instant) -> Result<(), VideoError> {
        if self.resolution.is_some_and(|prev| prev != size) {
            if self
                .last_change
                .is_some_and(|t| now.duration_since(t) < Duration::from_secs(1))
            {
                return Err(NeedsKeyframe);
            }
            self.last_change = Some(now);
        }
        self.resolution = Some(size);
        Ok(())
    }

    fn activate_pps(&mut self, pps: usize, now: Instant) -> Result<(), VideoError> {
        let sps = self.pps[pps].ok_or(NeedsKeyframe)?;
        let size = self.sps[usize::from(sps)].ok_or(NeedsKeyframe)?;
        self.check_resolution(size, now)?;
        // An SPS may arrive well before the first slice that uses it. Keep
        // the full interval between actual picture changes in that case too.
        if self
            .picture_size
            .replace(size)
            .is_some_and(|prev| prev != size)
        {
            self.last_change = Some(now);
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Picture {
    Headers,
    Idr,
    NonIdr,
}

/// Check the entire access unit before handing any of it to the native decoder.
/// In particular a second SPS must meet the same limits as the first one.
fn validate(frame: &[u8], stream: &mut StreamConfig, now: Instant) -> Result<Picture, VideoError> {
    if frame.len() > MAX_FRAME {
        return Err(TooLarge);
    }
    if !frame.starts_with(&[0, 0, 1]) && !frame.starts_with(&[0, 0, 0, 1]) {
        return Err(Malformed);
    }
    let mut picture = Picture::Headers;
    for (i, nal) in openh264::nal_units(frame).enumerate() {
        if i >= MAX_NALS {
            return Err(TooLarge);
        }
        // nal_units retains exactly the three-byte prefix.
        let [0, 0, 1, header, payload @ ..] = nal else {
            return Err(Malformed);
        };
        let kind = header & 31;
        if header & 0x80 != 0
            || payload.is_empty()
            || (matches!(kind, 5 | 7 | 8) && header & 0x60 == 0)
        {
            return Err(Malformed);
        }
        let mut bits = Bits::new(payload);
        match kind {
            7 => {
                let (id, size) = bits.sps()?;
                stream.check_resolution(size, now)?;
                stream.sps[id] = Some(size);
            }
            8 => {
                let (id, sps) = bits.pps()?;
                stream.sps[usize::from(sps)].ok_or(NeedsKeyframe)?;
                stream.pps[id] = Some(sps);
            }
            1 | 5 => {
                bits.ue()?; // first_mb_in_slice
                // Only P and I (including the all-slices variants). In
                // particular reject B and B-all even with no VUI reorder hint.
                if !matches!(bits.ue()?, 0 | 2 | 5 | 7) {
                    return Err(Unsupported);
                }
                let pps = bits.bounded(255)? as usize;
                stream.activate_pps(pps, now)?;
                let slice = if kind == 5 {
                    Picture::Idr
                } else {
                    Picture::NonIdr
                };
                if picture != Picture::Headers && picture != slice {
                    return Err(Malformed);
                }
                picture = slice;
            }
            6 | 9..=12 => (),             // SEI, AUD, end markers, filler
            _ => return Err(Unsupported), // includes subset SPS and extension slices
        }
    }
    if stream.resolution.is_none() {
        return Err(Malformed);
    }
    Ok(picture)
}

/// RBSP reader. Remove emulation prevention bytes on demand, never copy a NAL.
#[derive(Clone)]
struct Bits<'a> {
    input: &'a [u8],
    zeros: u8,
    byte: u8,
    left: u8,
}

impl<'a> Bits<'a> {
    fn new(input: &'a [u8]) -> Self {
        Self {
            input,
            zeros: 0,
            byte: 0,
            left: 0,
        }
    }

    fn bit(&mut self) -> Result<bool, VideoError> {
        if self.left == 0 {
            if self.zeros == 2 {
                match self.input {
                    [3, 0..=3, ..] => {
                        self.input = &self.input[1..];
                        self.zeros = 0;
                    }
                    [0..=3, ..] => return Err(Malformed),
                    _ => (),
                }
            }
            let (&byte, rest) = self.input.split_first().ok_or(Malformed)?;
            self.input = rest;
            self.zeros = if byte == 0 { self.zeros + 1 } else { 0 };
            self.byte = byte;
            self.left = 8;
        }
        let bit = self.byte & 0x80 != 0;
        self.byte <<= 1;
        self.left -= 1;
        Ok(bit)
    }

    fn read(&mut self, n: u32) -> Result<u32, VideoError> {
        let mut value = 0;
        for _ in 0..n {
            value = (value << 1) | u32::from(self.bit()?);
        }
        Ok(value)
    }

    /// Unsigned Exp-Golomb. Bound the shift even for an unterminated code.
    fn ue(&mut self) -> Result<u32, VideoError> {
        let mut zeros = 0;
        while !self.bit()? {
            zeros += 1;
            if zeros == 32 {
                return Err(Malformed);
            }
        }
        Ok((1 << zeros) - 1 + self.read(zeros)?)
    }

    fn bounded(&mut self, max: u32) -> Result<u32, VideoError> {
        let n = self.ue()?;
        (n <= max).then_some(n).ok_or(Malformed)
    }

    fn trailing_bits(&mut self) -> Result<(), VideoError> {
        // One stop bit, zero padding and possibly Annex B trailing zero bytes.
        if !self.bit()? || self.byte != 0 || self.input.iter().any(|&b| b != 0) {
            return Err(Malformed);
        }
        Ok(())
    }

    // H.264 7.3.2.2. For 8-bit streams the signed ranges -26..=25
    // and -12..=12 map to Exp-Golomb codes 0..=50 or 52, and 0..=24.
    fn pps(&mut self) -> Result<(usize, u8), VideoError> {
        let id = self.bounded(255)? as usize; // pic_parameter_set_id
        let sps = self.bounded(31)? as u8; // seq_parameter_set_id
        self.read(2)?; // entropy coding and bottom-field order flags
        if self.ue()? != 0 {
            return Err(Unsupported); // slice groups
        }
        self.bounded(15)?; // num_ref_idx_l0_default_active_minus1
        self.bounded(15)?; // num_ref_idx_l1_default_active_minus1
        self.bit()?; // weighted_pred_flag
        if self.read(2)? == 3 {
            return Err(Malformed);
        }
        for _ in 0..2 {
            if self.bounded(52)? == 51 {
                return Err(Malformed);
            }
        }
        self.bounded(24)?; // chroma_qp_index_offset
        self.read(3)?; // deblocking, constrained intra and redundant pic flags
        if self.clone().trailing_bits().is_ok() {
            return Ok((id, sps));
        }
        self.bit()?; // transform_8x8_mode_flag
        if self.bit()? {
            return Err(Unsupported); // custom scaling matrices
        }
        self.bounded(24)?; // second_chroma_qp_index_offset
        self.trailing_bits()?;
        Ok((id, sps))
    }

    // H.264 7.3.2.1.1. Progressive 8-bit 4:2:0 as used by WebRTC.
    fn sps(&mut self) -> Result<(usize, Resolution), VideoError> {
        let (id, size) = self.any_sps()?;
        // Bound coded macroblocks, not only the cropped size. 1080p is
        // normally stored as 1088 lines with the last eight cropped away.
        let (w, h) = (size.coded.0 / 16, size.coded.1 / 16);
        if !fits(size.visible.0, size.visible.1)
            || w.max(h) > MAX_LONG.div_ceil(16)
            || w.min(h) > MAX_SHORT.div_ceil(16)
            || w * h * size.refs > MAX_REFERENCE_MBS
        {
            return Err(TooLarge);
        }
        Ok((id, size))
    }

    /// The same without the limits of the decoder in this process.
    fn any_sps(&mut self) -> Result<(usize, Resolution), VideoError> {
        let profile = self.read(8)?;
        let constraints = self.read(8)?;
        if !matches!(profile, 66 | 77 | 100) || constraints & 3 != 0 {
            return Err(Unsupported);
        }
        // Levels recognized by OpenH264's GetLevelLimits.
        if !matches!(self.read(8)?, 9..=13 | 20..=22 | 30..=32 | 40..=42 | 50..=52) {
            return Err(Unsupported);
        }
        let id = self.bounded(31)? as usize; // seq_parameter_set_id
        if profile == 100 {
            if self.ue()? != 1 || self.ue()? != 0 || self.ue()? != 0 {
                return Err(Unsupported);
            }
            self.bit()?; // qpprime_y_zero_transform_bypass_flag
            if self.bit()? {
                return Err(Unsupported); // custom scaling matrices
            }
        }
        self.bounded(12)?; // log2_max_frame_num_minus4
        let poc = self.bounded(2)?; // pic_order_cnt_type
        match poc {
            0 => {
                self.bounded(12)?; // log2_max_pic_order_cnt_lsb_minus4
            }
            1 => {
                self.bit()?;
                self.ue()?; // signed offsets have the same code length
                self.ue()?;
                for _ in 0..self.bounded(255)? {
                    self.ue()?;
                }
            }
            _ => (),
        }
        let refs = self.bounded(16)?; // max_num_ref_frames
        self.bit()?; // gaps_in_frame_num_value_allowed_flag
        let (w, h) = (self.ue()?, self.ue()?);
        // Nothing that big exists; it also keeps the sums in range.
        if w >= 1024 || h >= 1024 {
            return Err(TooLarge);
        }
        if !self.bit()? {
            return Err(Unsupported); // interlaced
        }
        self.bit()?; // direct_8x8_inference_flag
        let coded = ((w + 1) * 16, (h + 1) * 16);
        let (mut width, mut height) = coded;
        if self.bit()? {
            let horizontal = self.bounded(width / 2)? + self.bounded(width / 2)?;
            let vertical = self.bounded(height / 2)? + self.bounded(height / 2)?;
            if horizontal * 2 >= width || vertical * 2 >= height {
                return Err(Malformed);
            }
            width -= horizontal * 2;
            height -= vertical * 2;
        }
        if self.bit()? {
            self.vui()?;
        }
        self.trailing_bits()?;
        Ok((
            id,
            Resolution {
                coded,
                visible: (width, height),
                refs,
            },
        ))
    }

    /// H.264 Annex E. A reorder limit does not tell us which slices are used.
    fn vui(&mut self) -> Result<(), VideoError> {
        if self.bit()? && self.read(8)? == 255 {
            self.read(32)?; // extended sample aspect ratio
        }
        if self.bit()? {
            self.bit()?; // overscan
        }
        if self.bit()? {
            self.read(4)?; // video format and range
            if self.bit()? {
                self.read(24)?; // colour description
            }
        }
        if self.bit()? {
            self.ue()?;
            self.ue()?; // chroma locations
        }
        if self.bit()? {
            self.read(32)?;
            self.read(32)?;
            self.bit()?; // timing info
        }
        let mut hrd = false;
        for _ in 0..2 {
            if self.bit()? {
                hrd = true; // NAL and VCL HRD parameters
                let count_minus_one = self.bounded(31)?;
                self.read(8)?;
                for _ in 0..=count_minus_one {
                    self.ue()?;
                    self.ue()?;
                    self.bit()?;
                }
                self.read(20)?;
            }
        }
        if hrd {
            self.bit()?; // low_delay_hrd_flag
        }
        self.bit()?; // pic_struct_present_flag
        if !self.bit()? {
            return Ok(());
        }
        self.bit()?; // motion_vectors_over_pic_boundaries_flag
        for _ in 0..4 {
            self.bounded(16)?;
        }
        self.bounded(16)?; // max_num_reorder_frames
        self.bounded(16)?; // max_dec_frame_buffering
        Ok(())
    }
}

#[cfg(test)]
#[path = "../../../spikes/video/src/annexb.rs"]
mod annexb;

#[cfg(test)]
mod tests {
    use super::*;
    use annexb::access_units;

    #[test]
    fn video_panic_is_in_decode() {
        // The decoder runs through the same guard as images, so the panic
        // hook sees IN_DECODE and reports instead of aborting.
        assert_eq!(
            crate::images::catch_decode(crate::images::in_decode).ok(),
            Some(true)
        );
        assert!(!crate::images::in_decode());
        let r = crate::images::catch_decode(|| -> u8 { panic!("hostile stream") });
        assert!(r.is_err());
        assert!(!crate::images::in_decode());
    }

    const CB: &[u8] = include_bytes!("../../../spikes/video/fixtures/cb-720p30-1s.h264");
    const HIGH: &[u8] = include_bytes!("../../../spikes/video/fixtures/chigh-720p30-1s.h264");
    const B_FRAMES: &[u8] =
        include_bytes!("../../../spikes/video/fixtures/high-bframes-720p30-1s.h264");
    // Same coded picture as CB, but crop two pixels from the right.
    const CROPPED_CB_SPS: &[u8] = b"\0\0\x01\x67\x42\xc0\x1f\xd9\x00\x50\x05\xbe\xb4";

    fn inspect(frame: &[u8]) -> Result<Picture, VideoError> {
        validate(frame, &mut StreamConfig::new(), Instant::now())
    }

    #[test]
    fn rejects_huge_sps() {
        // Progressive baseline, 120x68 macroblocks, crop four pairs of lines.
        let hd = b"\0\0\x01\x67\x42\xc0\x28\xda\x01\xe0\x08\x9f\x95";
        assert_eq!(inspect(hd), Ok(Picture::Headers));
        let mut decoder = VideoDecoder::new(1280, 720);
        for oversized in [
            // 1936x1080, 1920x1082, 4096x2304.
            b"\0\0\x01\x67\x42\xc0\x28\xda\x01\xe4\x08\x9f\x95".as_slice(),
            b"\0\0\x01\x67\x42\xc0\x28\xda\x01\xe0\x08\x9f\x91",
            b"\0\0\x01\x67\x42\xc0\x28\xda\x00\x40\x00\x48\x64",
        ] {
            assert_eq!(decoder.decode(oversized).err(), Some(VideoError::TooLarge));
            let both = [hd.as_slice(), oversized].concat();
            assert_eq!(decoder.decode(&both).err(), Some(VideoError::TooLarge));
        }
        for end in 0..hd.len() {
            assert!(decoder.decode(&hd[..end]).is_err(), "prefix {end}");
        }
        // Both IDs and slice group count are valid. The rest of the PPS is missing.
        let truncated_pps = [hd.as_slice(), b"\0\0\x01\x68\xc8"].concat();
        assert_eq!(decoder.decode(&truncated_pps).err(), Some(Malformed));
        for (i, invalid) in [(3, 0x07), (6, 0xff)] {
            let mut bad = *hd;
            bad[i] = invalid;
            assert!(inspect(&bad).is_err());
        }
        assert!(decoder.codec.is_none());
        assert!(decoder.pool.slots.iter().all(Option::is_none));
    }

    /// E10: one more reference picture at the same size is a change too
    /// (OpenH264 rebuilds its picture buffer), so it waits like a resize.
    #[test]
    fn reference_change_is_a_resize() {
        let one = b"\0\0\x01\x67\x42\xc0\x28\xda\x01\xe0\x08\x9f\x95";
        let two = b"\0\0\x01\x67\x42\xc0\x28\xdb\x01\xe0\x08\x9f\x95";
        let t0 = Instant::now();
        let mut stream = StreamConfig::new();
        assert_eq!(validate(one, &mut stream, t0), Ok(Picture::Headers));
        assert_eq!(validate(two, &mut stream, t0), Ok(Picture::Headers));
        let soon = t0 + Duration::from_millis(100);
        assert_eq!(validate(one, &mut stream, soon), Err(NeedsKeyframe));
        let later = t0 + Duration::from_secs(2);
        assert_eq!(validate(one, &mut stream, later), Ok(Picture::Headers));
    }

    /// E10: decoding may take at most a share of the network thread; past
    /// it the rest of the second is skipped (then an IDR).
    #[test]
    fn decode_budget_skips_when_behind() {
        let t0 = Instant::now();
        let mut budget = DecodeBudget::new(t0);
        assert!(budget.allow(t0));
        budget.charge(DECODE_BUDGET / 2);
        assert!(budget.allow(t0 + Duration::from_millis(100)));
        budget.charge(DECODE_BUDGET);
        assert!(!budget.allow(t0 + Duration::from_millis(200)));
        assert!(!budget.allow(t0 + Duration::from_millis(900)));
        // A new window.
        assert!(budget.allow(t0 + DECODE_WINDOW));
    }

    #[test]
    fn limits_native_decoder_work_before_opening() {
        // 1080p permits two references, 720p four. Reject the very next one.
        for allowed in [
            b"\0\0\x01\x67\x42\xc0\x28\xdb\x01\xe0\x08\x9f\x95".as_slice(),
            b"\0\0\x01\x67\x42\xc0\x1f\xd9\x40\x50\x05\xb9",
        ] {
            assert_eq!(inspect(allowed), Ok(Picture::Headers));
        }
        for excessive in [
            b"\0\0\x01\x67\x42\xc0\x28\xd9\x00\x78\x02\x27\xe5\x40".as_slice(),
            b"\0\0\x01\x67\x42\xc0\x1f\xd9\x80\x50\x05\xb9",
            b"\0\0\x01\x67\x42\xc0\x33\xd8\x44\x07\x80\x22\x7e\x54",
        ] {
            assert_eq!(inspect(excessive), Err(TooLarge));
        }
        let slices = b"\0\0\x01\x65\xb8".repeat(1024);
        let many = [access_units(CB)[0], &slices].concat();
        assert_eq!(inspect(&many), Err(TooLarge));
    }

    #[test]
    fn main_profile_without_vui_accepted() {
        // Main and High, 1280x720, one reference, POC type 0, no VUI.
        for sps in [
            b"\0\0\x01\x67\x4d\x00\x1f\xf4\x02\x80\x2d\xc8".as_slice(),
            b"\0\0\x01\x67\x64\x00\x1f\xac\xe8\x05\x00\x5b\x90",
        ] {
            assert_eq!(inspect(sps), Ok(Picture::Headers));
            let mut decoder = VideoDecoder::new(960, 540);
            assert!(decoder.decode(sps).unwrap().is_none());
            for bits in [0xa0, 0x9c] {
                assert_eq!(decoder.decode(&[0, 0, 1, 1, bits]).err(), Some(Unsupported));
            }
        }
    }

    #[test]
    fn decodes_sample_stream() {
        let mut decoder = VideoDecoder::new(u32::MAX, u32::MAX);
        for stream in [CB, HIGH] {
            let frames = access_units(stream);
            assert_eq!(frames.len(), 30);
            for frame in &frames {
                let pixels = decoder.decode(frame).unwrap().unwrap();
                assert_eq!((pixels.width(), pixels.height()), (1280, 720));
                assert_eq!(pixels.as_bytes().len(), 1280 * 720 * 3);
                assert!(pixels.as_slice().iter().any(|p| p.r > 200 && p.g < 60));
            }
            decoder.reset();
            assert!(decoder.decode(frames[1]).is_err());
        }
        // The reorder limit is only a hint. Reject the first actual B slice.
        let frames = access_units(B_FRAMES);
        assert!(decoder.decode(frames[0]).is_ok());
        let rejection = frames[1..]
            .iter()
            .find_map(|frame| decoder.decode(frame).err());
        assert_eq!(rejection, Some(Unsupported));
    }

    /// A phone's camera comes lying down with its turn announced.
    #[test]
    fn turned_camera_is_shown_upright() {
        let frames = access_units(CB);
        let mut decoder = VideoDecoder::new(640, 640);
        let flat = decoder.decode(frames[0]).unwrap().unwrap();
        decoder.reset();
        decoder.set_turn(1);
        let tall = decoder.decode(frames[0]).unwrap().unwrap();
        assert_eq!((flat.width(), flat.height()), (640, 360));
        assert_eq!((tall.width(), tall.height()), (360, 640));
        // The top left corner ends at the top right.
        assert_eq!(tall.as_slice()[359], flat.as_slice()[0]);
        decoder.set_turn(0);
        let again = decoder.decode(frames[1]).unwrap().unwrap();
        assert_eq!((again.width(), again.height()), (640, 360));
        assert!(decoder.pool.side.is_none());
    }

    #[test]
    fn portrait_fits_the_decoder() {
        assert!(fits(1080, 1920) && fits(1920, 1080));
        assert!(!fits(1440, 2560) && !fits(1200, 1200));
        assert_eq!(picture_size(access_units(CB)[0]), Some((1280, 720)));
        assert_eq!(picture_size(access_units(CB)[1]), None);
    }

    #[test]
    fn stream_label_has_what_is_known() {
        let info = |width, height, fps| StreamInfo { width, height, fps }.label();
        assert_eq!(info(1920, 1080, 60), "1080p 60 FPS");
        assert_eq!(info(720, 1280, 0), "720p");
        assert_eq!(info(0, 0, 30), "");
        let now = Instant::now();
        let mut rate = FrameRate::new(now);
        for i in 1..=180u32 {
            rate.frame(now + Duration::from_micros(17_000) * i);
        }
        // 58.8 per second: the sender's 60.
        assert_eq!(rate.fps, 60);
    }

    #[test]
    fn trail_says_where_it_got_stuck_once() {
        let now = Instant::now();
        let late = now + NO_PICTURE;
        let mut t = Trail::new("cámara", now);
        assert_eq!(t.check(now, true), None);
        assert_eq!(t.check(late, true), Some("no llegan paquetes"));
        assert_eq!(t.check(late + NO_PICTURE, true), None);
        assert_eq!(t.picture(late), Some("primer fotograma"));
        assert_eq!(t.picture(late), None);
        (t.packets, t.frames) = (9, 2);
        let next = late + NO_PICTURE;
        assert_eq!(t.check(next, true), Some("no se puede descifrar (DAVE)"));
        assert_eq!(t.picture(next), Some("vuelve la imagen"));
        (t.packets, t.frames, t.opened) = (9, 2, 2);
        assert_eq!(
            t.check(next + NO_PICTURE, false),
            Some("el decodificador no da imágenes")
        );
    }

    #[test]
    fn two_buffers_while_displaying_one_frame() {
        let mut decoder = VideoDecoder::new(960, 540);
        let mut displayed = None;
        for frame in access_units(CB) {
            let pixels = decoder.decode(frame).unwrap().unwrap();
            assert_eq!((pixels.width(), pixels.height()), (960, 540));
            assert!(decoder.pool.slots[2].is_none());
            displayed = Some(pixels);
        }
        assert!(decoder.pool.slots[1].is_some());
        drop(displayed);
    }

    #[test]
    fn resolution_change_requests_idr_until_cooldown_expires() {
        let frames = access_units(CB);
        let mut cropped = CROPPED_CB_SPS.to_vec();
        for nal in openh264::nal_units(frames[0]).skip(1) {
            cropped.extend_from_slice(nal);
        }
        let mut decoder = VideoDecoder::new(1280, 720);
        let now = Instant::now();
        assert_eq!(
            decoder.decode_at(frames[0], now).unwrap().unwrap().width(),
            1280
        );
        assert_eq!(
            decoder.decode_at(&cropped, now).unwrap().unwrap().width(),
            1278
        );
        assert!(!decoder.needs_keyframe());
        let early = now + Duration::from_millis(999);
        assert_eq!(
            decoder.decode_at(frames[0], early).err(),
            Some(NeedsKeyframe)
        );
        assert!(decoder.needs_keyframe());
        let ready = now + Duration::from_secs(1);
        assert_eq!(
            decoder.decode_at(frames[1], ready).err(),
            Some(NeedsKeyframe)
        );
        assert_eq!(
            decoder
                .decode_at(frames[0], ready)
                .unwrap()
                .unwrap()
                .width(),
            1280
        );
        assert!(!decoder.needs_keyframe());
        assert_eq!(
            decoder.decode_at(&cropped, ready).err(),
            Some(NeedsKeyframe)
        );
        decoder.reset();
        assert!(!decoder.needs_keyframe());
        assert!(decoder.decode_at(&cropped, ready).unwrap().is_some());
    }

    #[test]
    fn early_sps_cannot_preempt_the_picture_cooldown() {
        let idr = access_units(CB)[0];
        let mut stream = StreamConfig::new();
        let now = Instant::now();
        assert_eq!(validate(idr, &mut stream, now), Ok(Picture::Idr));
        validate(CROPPED_CB_SPS, &mut stream, now).unwrap();
        let later = now + Duration::from_secs(2);
        let slice = openh264::nal_units(idr).find(|n| n[3] & 31 == 5).unwrap();
        assert_eq!(validate(slice, &mut stream, later), Ok(Picture::Idr));
        assert_eq!(validate(idr, &mut stream, later), Err(NeedsKeyframe));
    }

    #[test]
    fn cached_parameter_sets_cannot_bypass_resize_limit() {
        let frames = access_units(CB);
        let mut stream = StreamConfig::new();
        let now = Instant::now();
        assert_eq!(validate(frames[0], &mut stream, now), Ok(Picture::Idr));
        // Announce a different coded size (SPS 1, 640x360). The next P slice
        // still selects SPS 0 via PPS 0, without repeating either header.
        let small = b"\0\0\x01\x67\x42\xc0\x1f\x56\x40\x28\x0b\xfe\x54";
        assert_eq!(validate(small, &mut stream, now), Ok(Picture::Headers));
        assert_eq!(validate(frames[1], &mut stream, now), Err(NeedsKeyframe));
    }

    #[test]
    fn resize_panel_keeps_decoding_p_slices() {
        let frames = access_units(CB);
        let mut decoder = VideoDecoder::new(1280, 720);
        let first = decoder.decode(frames[0]).unwrap().unwrap();
        let image = slint::Image::from_rgb8((*first).clone());
        assert_eq!(
            image.to_rgb8().unwrap().as_bytes().as_ptr(),
            first.as_bytes().as_ptr()
        );
        for (frame, (w, h), expected) in [
            (frames[1], (800, 600), (800, 450)),
            (frames[2], (0, 0), (1, 1)),
            (frames[3], (1920, 1080), (1280, 720)),
        ] {
            decoder.set_panel(w, h);
            let pixels = decoder.decode(frame).unwrap().unwrap();
            assert_eq!((pixels.width(), pixels.height()), expected);
        }
        assert_eq!((first.width(), first.height()), (1280, 720));
    }

    #[test]
    fn buffer_pool_reuse() {
        let frames = access_units(CB);
        let mut decoder = VideoDecoder::new(400, 180);
        let mut held: Vec<_> = frames[..3]
            .iter()
            .map(|f| decoder.decode(f).unwrap().unwrap())
            .collect();
        assert_eq!((held[0].width(), held[0].height()), (320, 180));
        let ptr = |frame: &FrameRef| frame.as_bytes().as_ptr();
        let addresses = [ptr(&held[0]), ptr(&held[1]), ptr(&held[2])];
        assert_ne!(addresses[0], addresses[1]);
        assert_ne!(addresses[1], addresses[2]);
        assert_ne!(addresses[0], addresses[2]);
        // Slow UI: keep decoding references, skip presentation instead of a fourth buffer.
        assert!(decoder.decode(frames[3]).unwrap().is_none());
        held.remove(1);
        let next = decoder.decode(frames[4]).unwrap().unwrap();
        assert_eq!(ptr(&next), addresses[1]);
        held.clear();
        drop(next);
        for frame in &frames[5..] {
            assert!(addresses.contains(&ptr(&decoder.decode(frame).unwrap().unwrap())));
            assert!(decoder.pool.slots[2].is_none());
        }
        let last = decoder.decode(frames[0]).unwrap().unwrap();
        let weak = Arc::downgrade(&last);
        drop(last);
        decoder.reset();
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn scales_1080p_and_respects_padded_planes() {
        use openh264::formats::YUVSlices;
        // White padding, black visible area with a single white sample at
        // the last source coordinate selected by nearest neighbour.
        let mut y = vec![235; 1936 * 1080];
        for row in y.as_chunks_mut::<1936>().0 {
            row[..1920].fill(16);
        }
        y[1078 * 1936 + 1918] = 235;
        let uv = vec![128; 968 * 540];
        let source = YUVSlices::new((&y, &uv, &uv), (1920, 1080), (1936, 968, 968));
        let mut decoder = VideoDecoder::new(3840, 2160);
        let pixels = decoder.pool.render(&source).unwrap().unwrap();
        assert_eq!((pixels.width(), pixels.height()), (1280, 720));
        assert_eq!(pixels.as_slice()[0], Rgb8Pixel::new(0, 0, 0));
        assert_eq!(
            pixels.as_slice()[1280 * 720 - 1],
            Rgb8Pixel::new(255, 255, 255)
        );
    }

    #[test]
    fn garbage_input_no_panic() {
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut bytes = [0; 512];
        let mut decoder = VideoDecoder::new(0, 0);
        assert!(decoder.decode(&[]).is_err());
        for i in 0..2048 {
            for b in &mut bytes {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                *b = seed as u8;
            }
            if i % 2 == 0 {
                bytes[..5].copy_from_slice(&[0, 0, 1, 0x67, if i % 4 == 0 { 66 } else { 100 }]);
            }
            let _ = decoder.decode(&bytes[..seed as usize % bytes.len()]);
        }
        assert!(decoder.decode(&vec![0; 1024 * 1024 + 1]).is_err());
        let pixels = decoder.decode(access_units(CB)[0]).unwrap().unwrap();
        assert_eq!((pixels.width(), pixels.height()), (1, 1));
        // Get past framing checks too: a plausible P slice with random data.
        for len in 6..bytes.len() {
            bytes[..5].copy_from_slice(&[0, 0, 0, 1, 0x41]);
            bytes[5] = 0xe0 | (bytes[len - 1] & 31);
            let _ = decoder.decode(&bytes[..len]);
        }
        decoder.reset();
        assert!(decoder.decode(access_units(HIGH)[0]).unwrap().is_some());
    }

    // Run each in its own process so the OS high-water mark is independent.
    // cargo test -p app --release measure_720p_high -- --ignored --nocapture
    #[cfg(windows)]
    fn measure(stream: &[u8], w: u32, h: u32) {
        use windows_sys::Win32::System::ProcessStatus::{
            K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;

        fn memory() -> PROCESS_MEMORY_COUNTERS {
            let mut counters = PROCESS_MEMORY_COUNTERS::default();
            let len = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
            // SAFETY: the current process pseudo-handle is valid, and the
            // output is writable for exactly the size passed to Windows.
            let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, len) };
            assert_ne!(ok, 0);
            counters
        }

        let frames = access_units(stream);
        assert_eq!(frames.len(), 30);
        let before = memory().WorkingSetSize;
        let mut decoder = VideoDecoder::new(w, h);
        // Hold the previous Slint image and lease until the next one is ready.
        let mut displayed = None;
        let start = Instant::now();
        const COUNT: usize = 300;
        for frame in frames.iter().cycle().take(COUNT) {
            let pixels = decoder.decode(frame).unwrap().unwrap();
            assert_eq!((pixels.width(), pixels.height()), (w, h));
            let image = slint::Image::from_rgb8((*pixels).clone());
            displayed = Some((image, pixels));
        }
        let ms = start.elapsed().as_secs_f64() * 1000.0 / COUNT as f64;
        assert_eq!(decoder.pool.slots.iter().flatten().count(), 2);
        let peak = memory().PeakWorkingSetSize;
        drop(displayed);
        drop(decoder);
        let mib = |n: usize| n as f64 / (1024.0 * 1024.0);
        println!(
            "{COUNT} frames, RGB {w}x{h}, {ms:.3} ms/frame, working set (MiB) before {:.2}, peak {:.2} (+{:.2}), after drop {:.2}",
            mib(before),
            mib(peak),
            mib(peak - before),
            mib(memory().WorkingSetSize)
        );
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "run alone in release for peak process RAM and decode time"]
    fn measure_720p_high() {
        measure(HIGH, 960, 540);
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "run alone in release for peak process RAM and decode time"]
    fn measure_720p_cb() {
        measure(CB, 960, 540);
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "run alone in release to compare with a full-size panel"]
    fn measure_720p_full_panel() {
        measure(HIGH, 1280, 720);
    }

    /// Two members of one active DAVE group (E01: media only goes out
    /// under DAVE), built as the SFU would: an external add proposal, a
    /// commit and a Welcome, then the transition.
    fn dave_pair(a: u64, b: u64) -> (E2ee, E2ee) {
        use dl_voice::VoiceAction;
        use dl_voice::protocol::{DaveEvent, ProposalOperation};
        use openmls::prelude::{tls_codec::Serialize, *};
        use openmls_basic_credential::SignatureKeyPair;
        use openmls_rust_crypto::OpenMlsRustCrypto;
        const CHANNEL: u64 = 77;
        const TRANSITION: u16 = 9;
        let suite = Ciphersuite::MLS_128_DHKEMP256_AES128GCM_SHA256_P256;
        let sfu = SignatureKeyPair::new(suite.signature_algorithm()).unwrap();
        let credential = BasicCredential::new(b"test-sfu".to_vec());
        let sender = ExternalSender::new(sfu.public().into(), credential.into())
            .tls_serialize_detached()
            .unwrap();
        let member = |me: u64, peer: u64| {
            let mut e = E2ee::new(me, CHANNEL).unwrap();
            e.handle(DaveEvent::ClientsConnect {
                user_ids: vec![peer],
            });
            let package = match e
                .handle(DaveEvent::ExternalSender(sender.clone()))
                .as_slice()
            {
                [VoiceAction::SendBinary(bytes)] => bytes[1..].to_vec(),
                other => panic!("no key package: {}", other.len()),
            };
            (e, package)
        };
        let (mut x, _) = member(a, b);
        let (mut y, package) = member(b, a);
        let provider = OpenMlsRustCrypto::default();
        let joining = KeyPackageIn::tls_deserialize_exact_bytes(&package)
            .unwrap()
            .validate(provider.crypto(), ProtocolVersion::Mls10)
            .unwrap();
        let proposal = ExternalProposal::new_add::<OpenMlsRustCrypto>(
            joining,
            GroupId::from_slice(&CHANNEL.to_be_bytes()),
            GroupEpoch::from(0),
            &sfu,
            SenderExtensionIndex::new(0),
        )
        .unwrap();
        let proposals = VLBytes::new(proposal.tls_serialize_detached().unwrap())
            .tls_serialize_detached()
            .unwrap();
        let reply = match x
            .handle(DaveEvent::Proposals {
                operation: ProposalOperation::Append,
                proposals,
            })
            .as_slice()
        {
            [VoiceAction::SendBinary(bytes)] => bytes[1..].to_vec(),
            other => panic!("no commit: {}", other.len()),
        };
        let (_, welcome) = MlsMessageIn::tls_deserialize_bytes(&reply).unwrap();
        let (commit, welcome) = reply.split_at(reply.len() - welcome.len());
        x.handle(DaveEvent::AnnounceCommit {
            transition_id: TRANSITION,
            commit: commit.to_vec(),
        });
        y.handle(DaveEvent::Welcome {
            transition_id: TRANSITION,
            welcome: welcome.to_vec(),
        });
        for e in [&mut x, &mut y] {
            e.on_session_description(1);
            e.handle(DaveEvent::ExecuteTransition {
                transition_id: TRANSITION,
            });
            assert!(e.is_e2ee_active());
        }
        (x, y)
    }

    const KEY: [u8; 32] = [7; 32];
    const MODE: &str = "aead_aes256_gcm_rtpsize";
    const STREAM: VideoSsrc = VideoSsrc {
        ssrc: 500,
        rtx_ssrc: Some(501),
    };

    /// E10 (review): the decode budget and the resize cooldown belong to
    /// the call. A new receiver (another SSRC, or the Go Live beside the
    /// camera) shares them instead of starting afresh.
    #[test]
    fn new_receiver_keeps_the_call_quota() {
        let mut tx_transport = Transport::new(MODE, KEY).unwrap();
        let rx_transport = Transport::new(MODE, KEY).unwrap();
        let (mut tx_e2ee, mut rx_e2ee) = dave_pair(1, 2);
        let frames = access_units(CB);
        let mut cropped = CROPPED_CB_SPS.to_vec();
        for nal in openh264::nal_units(frames[0]).skip(1) {
            cropped.extend_from_slice(nal);
        }
        let mut ts = 0;
        let mut feed = |receiver: &mut Receiver, sender: &mut Sender, frame: &[u8]| -> bool {
            ts += 3000;
            let mut packets = Vec::new();
            assert!(
                sender.send(ts, frame, false, &mut tx_transport, &mut tx_e2ee, |p| {
                    packets.push(p.to_vec())
                })
            );
            let mut picture = false;
            for p in &packets {
                if let Some(Received::Picture(_)) =
                    receiver.on_packet(p, &rx_transport, &mut rx_e2ee)
                {
                    picture = true;
                }
            }
            picture
        };
        let ssrc = |n: u32| VideoSsrc {
            ssrc: n,
            rtx_ssrc: Some(n + 1),
        };

        // The cooldown: a resize on one receiver holds back the next
        // receiver's different size too.
        let quota = DecodeQuota::default();
        let mut a = Receiver::new(9, 1, ssrc(500), (1280, 720), quota.clone());
        let mut sa = Sender::new(ssrc(500));
        assert!(feed(&mut a, &mut sa, frames[0]));
        assert!(feed(&mut a, &mut sa, &cropped));
        drop(a);
        let mut b = Receiver::new(9, 1, ssrc(600), (1280, 720), quota.clone());
        let mut sb = Sender::new(ssrc(600));
        assert!(
            !feed(&mut b, &mut sb, frames[0]),
            "cooldown reset by a new SSRC"
        );

        // The budget: spent on one receiver, spent for the next one too.
        let quota = DecodeQuota::default();
        quota.spend_all();
        let mut c = Receiver::new(9, 1, ssrc(700), (1280, 720), quota.clone());
        let mut sc = Sender::new(ssrc(700));
        assert!(
            !feed(&mut c, &mut sc, frames[0]),
            "fresh budget for a new SSRC"
        );
    }

    /// The sender's packets, sealed, through a receiver: every frame of the
    /// fixture comes out as a picture, and a NACKed packet goes out again
    /// over RTX, which the receiver accepts in place of the lost one.
    #[test]
    fn sender_to_receiver_with_rtx_repair() {
        let mut tx_transport = Transport::new(MODE, KEY).unwrap();
        let rx_transport = Transport::new(MODE, KEY).unwrap();
        let mut sender = Sender::new(STREAM);
        let (mut tx_e2ee, mut rx_e2ee) = dave_pair(1, 2);
        // Faster than real time on purpose: no E10 budget here.
        let mut receiver = Receiver::new(9, 1, STREAM, (640, 360), DecodeQuota::unlimited());
        let mut pictures = 0;
        let mut dropped = None;
        for (i, frame) in access_units(CB).into_iter().enumerate() {
            let mut packets = Vec::new();
            assert!(sender.send(
                i as u32 * 3000,
                frame,
                false,
                &mut tx_transport,
                &mut tx_e2ee,
                |p| packets.push(p.to_vec())
            ));
            // The sealed packets never show the frame's slice data.
            assert!(packets.iter().all(|p| p.len() <= video_rtp::MTU + 2));
            if i == 3 {
                // Lose the first packet of this frame, then NACK it.
                let lost = packets.remove(0);
                let seq = u16::from_be_bytes([lost[2], lost[3]]);
                dropped = Some(seq);
                let nack = rtcp::nack(9, STREAM.ssrc, &[rtcp::Nack { pid: seq, blp: 0 }]).unwrap();
                let mut rtx = Vec::new();
                assert!(sender.on_rtcp(&nack, &mut tx_transport, |p| rtx.push(p.to_vec())));
                assert_eq!(rtx.len(), 1);
                assert_eq!(rtx[0][1] & 0x7f, dl_voice::rtp::RTX);
                packets.push(rtx.remove(0));
            }
            for p in &packets {
                assert!(receiver.owns(p));
                if let Some(Received::Picture(pixels)) =
                    receiver.on_packet(p, &rx_transport, &mut rx_e2ee)
                {
                    assert_eq!((pixels.width(), pixels.height()), (640, 360));
                    pictures += 1;
                }
            }
        }
        assert!(dropped.is_some());
        assert_eq!(pictures, 30);
        // Another stream's packets are not ours.
        assert!(!receiver.owns(&[0x80, 101, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0xf4 + 2]));
    }

    /// I2: a hostile NACK (hundreds of entries for the same packets, every
    /// mask bit set) resends each packet once, at most RTX_PER_RTCP per
    /// datagram and RTX_PER_SECOND per second.
    #[test]
    fn nack_flood_is_bounded() {
        let mut transport = Transport::new(MODE, KEY).unwrap();
        let mut sender = Sender::new(STREAM);
        let mut e2ee = dave_pair(1, 2).0;
        let mut seqs = Vec::new();
        for (i, frame) in access_units(CB).into_iter().enumerate() {
            sender.send(
                i as u32 * 3000,
                frame,
                false,
                &mut transport,
                &mut e2ee,
                |p| {
                    seqs.push(u16::from_be_bytes([p[2], p[3]]));
                },
            );
        }
        assert!(seqs.len() > 200, "{} packets", seqs.len());
        let newest = seqs[seqs.len() - 17];
        let same = vec![
            rtcp::Nack {
                pid: newest,
                blp: 0xffff
            };
            500
        ];
        let nack = rtcp::nack(9, STREAM.ssrc, &same).unwrap();
        let now = Instant::now();
        let mut rtx = Vec::new();
        sender.on_rtcp_at(&nack, now, &mut transport, |p| rtx.push(p.to_vec()));
        assert_eq!(rtx.len(), 17);
        // Every packet of the history, NACKed one by one.
        let all: Vec<_> = seqs
            .iter()
            .rev()
            .take(HISTORY)
            .map(|&pid| rtcp::Nack { pid, blp: 0 })
            .collect();
        let nack = rtcp::nack(9, STREAM.ssrc, &all).unwrap();
        let mut sent = 0;
        sender.on_rtcp_at(&nack, now, &mut transport, |_| sent += 1);
        assert_eq!(sent, RTX_PER_RTCP as usize);
        for _ in 0..20 {
            sender.on_rtcp_at(&nack, now, &mut transport, |_| sent += 1);
        }
        assert_eq!(sent, RTX_PER_SECOND as usize - 17);
        // A second later the budget is back.
        let mut later = 0;
        sender.on_rtcp_at(&nack, now + Duration::from_secs(1), &mut transport, |_| {
            later += 1
        });
        assert_eq!(later, RTX_PER_RTCP as usize);
    }

    /// H3: the UI holds the lease while Slint shows the image. Over many
    /// frames the decoder keeps writing into the same two buffers and
    /// never copies on write.
    #[test]
    fn ui_lease_no_cow() {
        let mut decoder = VideoDecoder::new(960, 540);
        let mut shown = Shown::default();
        // The window property, as the UI sets it.
        let mut property = slint::Image::default();
        let mut addresses = Vec::new();
        for frame in access_units(CB).iter().cycle().take(90) {
            let pixels = decoder.decode(frame).unwrap().unwrap();
            let ptr = pixels.as_bytes().as_ptr();
            if !addresses.contains(&ptr) {
                addresses.push(ptr);
            }
            shown.replace(pixels, |image| property = image);
            assert_eq!((property.size().width, property.size().height), (960, 540));
        }
        assert_eq!(decoder.copies(), 0);
        assert_eq!(addresses.len(), 2, "pool buffers {addresses:?}");
        shown.clear(|image| property = image);
        assert!(shown.is_empty());

        // Without the lease (the old bug) the next picture is a copy.
        let pixels = decoder.decode(access_units(CB)[0]).unwrap().unwrap();
        let kept = slint::Image::from_rgb8((*pixels).clone());
        drop(pixels);
        decoder.decode(access_units(CB)[1]).unwrap().unwrap();
        decoder.decode(access_units(CB)[2]).unwrap().unwrap();
        assert!(decoder.copies() > 0);
        drop(kept);
    }

    /// Review focus 4: switching the focused stream again and again frees
    /// each decoder; the process's private bytes come back to their level.
    /// Measured in a child process of its own, so other tests do not add
    /// noise.
    #[cfg(windows)]
    #[test]
    fn switch_stream_frees_decoder() {
        const CHILD: &str = "DL_RAM_SWITCH_CHILD";
        if std::env::var_os(CHILD).is_some() {
            return switch_streams_and_measure();
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "video::tests::switch_stream_frees_decoder",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        eprintln!("{text}");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(text.contains("RAM tras cambiar de flujo"), "{text}");
    }

    #[cfg(windows)]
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

    #[cfg(windows)]
    fn switch_streams_and_measure() {
        let mut tx_transport = Transport::new(MODE, KEY).unwrap();
        let rx_transport = Transport::new(MODE, KEY).unwrap();
        let (mut tx_e2ee, mut rx_e2ee) = dave_pair(1, 2);
        let frames = access_units(CB);
        // Every packet of the fixture once, re-timed per round.
        let mut watch = |round: u32, stream: VideoSsrc| -> usize {
            let mut sender = Sender::new(stream);
            // Faster than real time on purpose: no E10 budget here.
            let mut receiver = Receiver::new(9, 1, stream, (1280, 720), DecodeQuota::unlimited());
            let mut pictures = 0;
            let mut shown = Shown::default();
            for (i, frame) in frames.iter().enumerate() {
                let ts = (round * 30 + i as u32) * 3000;
                let mut packets = Vec::new();
                sender.send(ts, frame, false, &mut tx_transport, &mut tx_e2ee, |p| {
                    packets.push(p.to_vec())
                });
                for p in &packets {
                    if let Some(Received::Picture(px)) =
                        receiver.on_packet(p, &rx_transport, &mut rx_e2ee)
                    {
                        shown.replace(px, drop);
                        pictures += 1;
                    }
                }
            }
            assert_eq!(pictures, 30);
            assert_eq!(receiver.copies(), 0);
            let watching = private_bytes();
            // The UI lets go of the picture when the focus moves.
            shown.clear(drop);
            watching
        };
        let mib = |n: usize| n as f64 / (1024.0 * 1024.0);
        // Warm up the allocator and the codec's one-time tables.
        watch(0, STREAM);
        let before = private_bytes();
        let mut peak = before;
        for round in 1..=20 {
            let stream = VideoSsrc {
                ssrc: 600 + round * 2,
                rtx_ssrc: Some(601 + round * 2),
            };
            peak = peak.max(watch(round, stream));
        }
        let after = private_bytes();
        println!(
            "RAM tras cambiar de flujo 20 veces (MiB privados): antes {:.1}, pico viendo {:.1}, después {:.1}",
            mib(before),
            mib(peak),
            mib(after)
        );
        assert!(
            // One leaked 720p decoder alone is over 20 MiB; the rest is
            // heap fragmentation, which levels off near +3 MiB.
            after <= before + 6 * 1024 * 1024,
            "the decoders were not freed: {:.1} -> {:.1} MiB",
            mib(before),
            mib(after)
        );
    }
}
