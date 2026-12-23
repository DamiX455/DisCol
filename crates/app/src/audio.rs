//! Audio of a call: cpal devices on their own thread and the 20 ms pipeline.
//!
//! [`Devices`] owns an «audio» thread that opens and closes the WASAPI
//! streams (cpal streams cannot leave the thread that built them). The
//! callbacks only move samples through lock-free `rtrb` rings: no locks and
//! no allocation inside them. The thread, the rings and the streams exist
//! only while a call has a device open; outside a call nothing is reserved.
//!
//! The voice task does the rest at 48 kHz in 20 ms frames, reusing dl-voice:
//! [`Outgoing`] (resampled capture → noise suppression → Opus → VAD → DAVE
//! → transport) and
//! [`Incoming`] (transport → DAVE → jitter buffer → Opus → mixer).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample, StreamConfig, StreamError};
use dl_voice::eq::BANDS;
use dl_voice::processing::{Echo, Gain};
use dl_voice::rtp::RtpHeader;
use dl_voice::{
    CaptureBuffer, Decoder, DeviceLost, E2ee, Encoder, Eq, FRAME_SAMPLES, JitterBuffer, LossWindow,
    Mixer, MonoFrame, Resampler, SeqLoss, StereoFrame, Transport, Vad,
};
use rtrb::{Consumer, Producer, RingBuffer};
use tokio::sync::oneshot;

use crate::audio_prefs;
use crate::call_stats;
use crate::denoise::Stage;
#[cfg(windows)]
#[path = "audio_wasapi.rs"]
mod wasapi;

// Una sola captura de llamada. La prueba de micrófono y las notas de voz
// abren CPAL directamente y no publican un estado de cancelación.
static NATIVE_ECHO: AtomicBool = AtomicBool::new(false);
pub fn native_echo() -> bool {
    NATIVE_ECHO.load(Ordering::Relaxed)
}

/// Longest wait for the audio thread to open a device.
const OPEN_TIMEOUT: Duration = Duration::from_secs(3);
/// Longest the speakers stay open for a call sound after closing.
const LINGER_MAX: Duration = Duration::from_millis(400);
/// Remote participants with audio state (decoder and jitter buffer).
pub const MAX_PEERS: usize = 25;
/// Frames a peer must have queued before playback starts.
const PREBUFFER: u8 = 3;
/// A peer counts as speaking for this many frames after its last voice packet.
const SPEAKING_FRAMES: u8 = 15;
/// Playback kept queued in the output ring, in 20 ms frames.
pub const PLAYBACK_FRAMES: usize = 3;
const OPUS_SILENCE: [u8; 3] = [0xf8, 0xff, 0xfe];
/// Sealed packets one `pull` can hold back: a 200 ms ring read (10 frames)
/// plus the VAD pre-roll (2), with room to spare.
const HELD_PACKETS: usize = 16;

// ------------------------------------------------------------------ prefs

/// A chosen device: its CPAL id (stable, unlike the name, which several
/// devices may share) and the label shown for it (A2-01).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub id: String,
    pub label: String,
}

/// Feature 17: the user's device choices. The UI writes them; the audio
/// threads read them when a call opens a device (R31, never in the middle
/// of one). Volumes, local mutes and the call sounds live in
/// `crate::audio_prefs` (saved); the voice task rereads them only after
/// they changed.
struct Prefs {
    input: Option<Choice>,
    output: Option<Choice>,
}

static PREFS: Mutex<Prefs> = Mutex::new(Prefs {
    input: None,
    output: None,
});
/// The chosen device was not there at the last open (A2-01).
static INPUT_MISSING: AtomicBool = AtomicBool::new(false);
static OUTPUT_MISSING: AtomicBool = AtomicBool::new(false);

fn prefs() -> MutexGuard<'static, Prefs> {
    PREFS.lock().unwrap_or_else(|p| p.into_inner())
}

/// The chosen microphone and speakers (`None`: the system's default).
pub fn chosen_devices() -> (Option<Choice>, Option<Choice>) {
    let p = prefs();
    (p.input.clone(), p.output.clone())
}

/// Chooses the microphone (`None`: the default). The speakers keep
/// theirs. A call in progress keeps its devices: it applies from the next
/// one (R31).
pub fn set_input(choice: Option<Choice>) {
    prefs().input = choice;
}

/// Chooses the speakers (`None`: the default); the microphone keeps its.
pub fn set_output(choice: Option<Choice>) {
    prefs().output = choice;
}

/// Whether the chosen microphone was missing at the last open (and
/// forgets it).
pub fn take_input_missing() -> bool {
    INPUT_MISSING.swap(false, Ordering::Relaxed)
}

/// Whether the chosen speakers were missing at the last open.
pub fn take_output_missing() -> bool {
    OUTPUT_MISSING.swap(false, Ordering::Relaxed)
}

/// One device as the settings list it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceEntry {
    pub id: String,
    pub label: String,
}

/// Names shared by several devices get « (2)», « (3)»… from the second on.
fn numbered(names: &[String]) -> Vec<String> {
    names
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let seen = names[..i].iter().filter(|n| *n == name).count();
            if seen == 0 {
                name.clone()
            } else {
                format!("{name} ({})", seen + 1)
            }
        })
        .collect()
}

/// The microphones and the speakers, with ids and distinct labels. Call
/// it off the UI thread (A2-04): it blocks on WASAPI. It runs on a
/// short-lived thread of its own, as WASAPI wants its own COM setup.
pub fn list_devices() -> (Vec<DeviceEntry>, Vec<DeviceEntry>) {
    fn entries(devices: Option<impl Iterator<Item = cpal::Device>>) -> Vec<DeviceEntry> {
        let found: Vec<(String, String)> = devices
            .into_iter()
            .flatten()
            .filter_map(|d| {
                let id = d.id().ok()?.to_string();
                let name = d.description().ok()?.name().to_owned();
                Some((id, name))
            })
            .collect();
        let names: Vec<String> = found.iter().map(|(_, n)| n.clone()).collect();
        found
            .into_iter()
            .zip(numbered(&names))
            .map(|((id, _), label)| DeviceEntry { id, label })
            .collect()
    }
    std::thread::Builder::new()
        .name("audio-devices".into())
        .spawn(|| {
            let host = cpal::default_host();
            (
                entries(host.input_devices().ok()),
                entries(host.output_devices().ok()),
            )
        })
        .ok()
        .and_then(|t| t.join().ok())
        .unwrap_or_default()
}

/// One direction of the settings: the labels shown («Predeterminado»
/// first), the choice behind each row and the row selected now. A chosen
/// device that is not connected keeps its row, marked, so opening the
/// settings never changes the choice (A2-01).
pub fn settings_rows(
    entries: &[DeviceEntry],
    chosen: Option<&Choice>,
) -> (Vec<String>, Vec<Option<Choice>>, usize) {
    let mut labels = vec![t!("Predeterminado").to_owned()];
    let mut choices = vec![None];
    for e in entries {
        labels.push(e.label.clone());
        choices.push(Some(Choice {
            id: e.id.clone(),
            label: e.label.clone(),
        }));
    }
    let index = match chosen {
        None => 0,
        Some(c) => match entries.iter().position(|e| e.id == c.id) {
            Some(i) => i + 1,
            None => {
                labels.push(tf!("{} (no conectado)", c.label));
                choices.push(Some(c.clone()));
                labels.len() - 1
            }
        },
    };
    (labels, choices, index)
}

#[derive(Debug, PartialEq, Eq)]
enum Pick {
    /// Nothing chosen: the system's default.
    Default,
    Index(usize),
    /// Chosen but not connected: nothing opens (A2-01).
    Missing,
}

fn pick_device(ids: &[String], wanted: Option<&str>) -> Pick {
    match wanted {
        None => Pick::Default,
        Some(w) => ids
            .iter()
            .position(|id| id == w)
            .map_or(Pick::Missing, Pick::Index),
    }
}

/// The chosen device by id, the default if none is chosen, or `None`
/// (with `missing` set) if the chosen one is gone: never another device.
pub(crate) fn choose_device(
    devices: Option<impl Iterator<Item = cpal::Device>>,
    wanted: Option<Choice>,
    default: impl FnOnce() -> Option<cpal::Device>,
    missing: &AtomicBool,
) -> Option<cpal::Device> {
    missing.store(false, Ordering::Relaxed);
    let devices: Vec<cpal::Device> = match wanted {
        None => return default(),
        Some(_) => devices.into_iter().flatten().collect(),
    };
    let ids: Vec<String> = devices
        .iter()
        .map(|d| d.id().map(|i| i.to_string()).unwrap_or_default())
        .collect();
    match pick_device(&ids, wanted.as_ref().map(|c| c.id.as_str())) {
        Pick::Index(i) => devices.into_iter().nth(i),
        Pick::Default => default(),
        Pick::Missing => {
            missing.store(true, Ordering::Relaxed);
            None
        }
    }
}

// ------------------------------------------------------------------ devices

/// Device-side end of the capture ring: interleaved f32, at most stereo.
pub struct Capture {
    pub ring: Consumer<f32>,
    pub rate: u32,
    pub channels: u16,
}

/// Device-side end of the playback ring: interleaved f32, at most stereo.
pub struct Playback {
    pub ring: Producer<f32>,
    pub rate: u32,
    pub channels: u16,
}

#[derive(Default)]
struct Lost {
    input: AtomicBool,
    output: AtomicBool,
}

type Reply<T> = oneshot::Sender<Result<T, DeviceLost>>;

enum Command {
    OpenInput(Reply<Capture>),
    CloseInput,
    OpenOutput(Reply<Playback>),
    CloseOutput,
    /// Keep the speakers playing what is already queued (a call sound)
    /// this long before the next command or the end of the thread.
    Linger(Duration),
}

/// Opens the system's streams on the audio thread. A trait so tests can
/// use a fake (slow) device.
trait Backend {
    type Stream;
    fn service(_stream: &mut Self::Stream) -> Result<bool, DeviceLost> {
        Ok(false)
    }
    fn open_input(&mut self, lost: &Arc<Lost>) -> Result<(Self::Stream, Capture), DeviceLost>;
    fn open_output(&mut self, lost: &Arc<Lost>) -> Result<(Self::Stream, Playback), DeviceLost>;
}

struct Cpal(cpal::Host);

enum CallStream {
    Ordinary {
        _stream: cpal::Stream,
    },
    #[cfg(windows)]
    Communications(wasapi::Input),
}

impl Backend for Cpal {
    type Stream = CallStream;

    fn service(_stream: &mut Self::Stream) -> Result<bool, DeviceLost> {
        #[cfg(windows)]
        if let CallStream::Communications(input) = _stream {
            input.read().map_err(|_| DeviceLost::Input)?;
            return Ok(true);
        }
        Ok(false)
    }

    fn open_input(&mut self, lost: &Arc<Lost>) -> Result<(Self::Stream, Capture), DeviceLost> {
        #[cfg(windows)]
        if audio_prefs::processing().0
            && let Some((input, capture)) = wasapi::Input::open(&self.0)
        {
            INPUT_MISSING.store(false, Ordering::Relaxed);
            return Ok((CallStream::Communications(input), capture));
        }
        open_input(&self.0, lost)
            .map(|(_stream, capture)| (CallStream::Ordinary { _stream }, capture))
    }

    fn open_output(&mut self, lost: &Arc<Lost>) -> Result<(Self::Stream, Playback), DeviceLost> {
        open_output(&self.0, lost)
            .map(|(_stream, playback)| (CallStream::Ordinary { _stream }, playback))
    }
}

type Starter = Arc<dyn Fn(std_mpsc::Receiver<Command>, Arc<Lost>) + Send + Sync>;

/// The default input and output devices of the system.
///
/// Opening waits on a `oneshot` with a timeout, so the network runtime
/// (one thread) never blocks on WASAPI. Dropping it never joins the audio
/// threads either: each ends by itself, closing its stream, once its
/// command channel is gone. Input and output have a thread each (A2-03):
/// a stuck speaker open never keeps the microphone alive after hang-up.
pub struct Devices {
    input_commands: Option<std_mpsc::Sender<Command>>,
    output_commands: Option<std_mpsc::Sender<Command>>,
    start: Starter,
    open_timeout: Duration,
    lost: Arc<Lost>,
    pub capture: Option<Capture>,
    pub playback: Option<Playback>,
    echo_requested: bool,
    processing_generation: u64,
}

impl Default for Devices {
    fn default() -> Self {
        Self::with_backend(OPEN_TIMEOUT, || Cpal(cpal::default_host()))
    }
}

impl Devices {
    /// `make` runs on the audio thread (cpal hosts may not leave it).
    fn with_backend<B: Backend + 'static>(
        open_timeout: Duration,
        make: impl Fn() -> B + Send + Sync + 'static,
    ) -> Self {
        Self {
            input_commands: None,
            output_commands: None,
            start: Arc::new(move |rx, lost| device_thread(make(), rx, lost)),
            open_timeout,
            lost: Arc::default(),
            capture: None,
            playback: None,
            echo_requested: false,
            processing_generation: 0,
        }
    }

    fn send(&mut self, command: Command) -> bool {
        let input = matches!(command, Command::OpenInput(_) | Command::CloseInput);
        let slot = if input {
            &mut self.input_commands
        } else {
            &mut self.output_commands
        };
        if slot.is_none() {
            let (tx, rx) = std_mpsc::channel();
            let lost = Arc::clone(&self.lost);
            let start = Arc::clone(&self.start);
            let spawned = std::thread::Builder::new()
                .name(if input { "audio-in" } else { "audio-out" }.into())
                .spawn(move || start(rx, lost));
            if spawned.is_err() {
                return false;
            }
            *slot = Some(tx);
        }
        slot.as_ref().is_some_and(|tx| tx.send(command).is_ok())
    }

    async fn open<T>(
        &mut self,
        command: impl FnOnce(Reply<T>) -> Command,
        lost: DeviceLost,
    ) -> Result<T, DeviceLost> {
        let (tx, rx) = oneshot::channel();
        if !self.send(command(tx)) {
            return Err(lost);
        }
        // On timeout `rx` is dropped: the audio thread sees its reply fail
        // and closes the stream it was opening.
        match tokio::time::timeout(self.open_timeout, rx).await {
            Ok(Ok(result)) => result,
            _ => Err(lost),
        }
    }

    pub async fn open_input(&mut self) -> Result<(), DeviceLost> {
        self.processing_generation = audio_prefs::generation();
        self.echo_requested = audio_prefs::processing().0;
        self.lost.input.store(false, Ordering::Relaxed);
        self.capture = Some(self.open(Command::OpenInput, DeviceLost::Input).await?);
        Ok(())
    }

    pub fn reopen_for_echo(&mut self) -> bool {
        let generation = audio_prefs::generation();
        if self.capture.is_none() || self.processing_generation == generation {
            return false;
        }
        self.processing_generation = generation;
        self.echo_requested != audio_prefs::processing().0
    }

    pub fn close_input(&mut self) {
        if self.capture.take().is_some() {
            self.send(Command::CloseInput);
        }
    }

    pub async fn open_output(&mut self) -> Result<(), DeviceLost> {
        self.lost.output.store(false, Ordering::Relaxed);
        self.playback = Some(self.open(Command::OpenOutput, DeviceLost::Output).await?);
        Ok(())
    }

    pub fn close_output(&mut self) {
        if self.playback.take().is_some() {
            self.send(Command::CloseOutput);
        }
    }

    /// Closes the speakers after `linger`, so the sound queued in the ring
    /// (at most 200 ms) still plays. Only the output thread waits.
    pub fn close_output_after(&mut self, linger: Duration) {
        if self.playback.take().is_some() {
            self.send(Command::Linger(linger.min(LINGER_MAX)));
            self.send(Command::CloseOutput);
        }
    }

    /// Each device loss once; the lost device is closed.
    pub fn poll_lost(&mut self) -> Option<DeviceLost> {
        if self.lost.input.swap(false, Ordering::Relaxed) {
            self.close_input();
            Some(DeviceLost::Input)
        } else if self.lost.output.swap(false, Ordering::Relaxed) {
            self.close_output();
            Some(DeviceLost::Output)
        } else {
            None
        }
    }
}

fn device_thread<B: Backend>(
    mut backend: B,
    commands: std_mpsc::Receiver<Command>,
    lost: Arc<Lost>,
) {
    let mut input: Option<B::Stream> = None;
    let mut output: Option<B::Stream> = None;
    loop {
        // WASAPI sin callbacks: consumir paquetes solo con captura activa.
        // El mismo hilo posee las interfaces COM hasta cerrar el dispositivo.
        let polling = match input.as_mut().map(B::service) {
            Some(Ok(polling)) => polling,
            Some(Err(_)) => {
                input = None;
                lost.input.store(true, Ordering::Relaxed);
                false
            }
            None => false,
        };
        let command = if polling {
            match commands.recv_timeout(Duration::from_millis(8)) {
                Ok(command) => command,
                Err(std_mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std_mpsc::RecvTimeoutError::Disconnected) => break,
            }
        } else if let Ok(command) = commands.recv() {
            command
        } else {
            break;
        };
        match command {
            Command::OpenInput(reply) => {
                input = None;
                // Given up (timeout or hang-up) before its turn: never open.
                if reply.is_closed() {
                    continue;
                }
                match backend.open_input(&lost) {
                    // Keep the stream only if someone still waits for it;
                    // otherwise it is dropped (closed) right here.
                    Ok((stream, capture)) => {
                        if reply.send(Ok(capture)).is_ok() {
                            input = Some(stream);
                        }
                    }
                    Err(e) => {
                        let _ = reply.send(Err(e));
                    }
                }
            }
            Command::CloseInput => input = None,
            Command::OpenOutput(reply) => {
                output = None;
                if reply.is_closed() {
                    continue;
                }
                match backend.open_output(&lost) {
                    Ok((stream, playback)) => {
                        if reply.send(Ok(playback)).is_ok() {
                            output = Some(stream);
                        }
                    }
                    Err(e) => {
                        let _ = reply.send(Err(e));
                    }
                }
            }
            Command::CloseOutput => output = None,
            Command::Linger(wait) => std::thread::sleep(wait.min(LINGER_MAX)),
        }
    }
    drop((input, output));
}

/// 200 ms of interleaved samples.
fn ring_len(rate: u32, channels: u16) -> usize {
    (rate as usize * usize::from(channels) / 5).max(2 * FRAME_SAMPLES)
}

fn open_input(host: &cpal::Host, lost: &Arc<Lost>) -> Result<(cpal::Stream, Capture), DeviceLost> {
    let err = DeviceLost::Input;
    let device = choose_device(
        host.input_devices().ok(),
        chosen_devices().0,
        || host.default_input_device(),
        &INPUT_MISSING,
    )
    .ok_or(err)?;
    let supported = device.default_input_config().map_err(|_| err)?;
    let config = supported.config();
    let channels = config.channels.clamp(1, 2);
    let (producer, ring) = RingBuffer::new(ring_len(config.sample_rate, channels));
    let lost = Arc::clone(lost);
    let stream = match supported.sample_format() {
        SampleFormat::F32 => build_input::<f32>(&device, &config, producer, lost),
        SampleFormat::I16 => build_input::<i16>(&device, &config, producer, lost),
        SampleFormat::U16 => build_input::<u16>(&device, &config, producer, lost),
        SampleFormat::I32 => build_input::<i32>(&device, &config, producer, lost),
        _ => return Err(err),
    }
    .map_err(|_| err)?;
    stream.play().map_err(|_| err)?;
    Ok((
        stream,
        Capture {
            ring,
            rate: config.sample_rate,
            channels,
        },
    ))
}

fn build_input<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    mut ring: Producer<f32>,
    lost: Arc<Lost>,
) -> Result<cpal::Stream, cpal::BuildStreamError>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let channels = usize::from(config.channels.max(1));
    let keep = channels.min(2);
    device.build_input_stream::<T, _, _>(
        config,
        move |data: &[T], _: &cpal::InputCallbackInfo| {
            for frame in data.chunks_exact(channels) {
                // Whole frames only, so L and R never swap after an overrun.
                if ring.slots() < keep {
                    break;
                }
                for &sample in &frame[..keep] {
                    let _ = ring.push(f32::from_sample(sample));
                }
            }
        },
        move |error| {
            if matches!(error, StreamError::DeviceNotAvailable) {
                lost.input.store(true, Ordering::Relaxed);
            }
        },
        None,
    )
}

fn open_output(
    host: &cpal::Host,
    lost: &Arc<Lost>,
) -> Result<(cpal::Stream, Playback), DeviceLost> {
    let err = DeviceLost::Output;
    let device = choose_device(
        host.output_devices().ok(),
        chosen_devices().1,
        || host.default_output_device(),
        &OUTPUT_MISSING,
    )
    .ok_or(err)?;
    let supported = device.default_output_config().map_err(|_| err)?;
    let config = supported.config();
    let channels = config.channels.clamp(1, 2);
    let (ring, consumer) = RingBuffer::new(ring_len(config.sample_rate, channels));
    let lost = Arc::clone(lost);
    let stream = match supported.sample_format() {
        SampleFormat::F32 => build_output::<f32>(&device, &config, consumer, lost),
        SampleFormat::I16 => build_output::<i16>(&device, &config, consumer, lost),
        SampleFormat::U16 => build_output::<u16>(&device, &config, consumer, lost),
        SampleFormat::I32 => build_output::<i32>(&device, &config, consumer, lost),
        _ => return Err(err),
    }
    .map_err(|_| err)?;
    stream.play().map_err(|_| err)?;
    Ok((
        stream,
        Playback {
            ring,
            rate: config.sample_rate,
            channels,
        },
    ))
}

fn build_output<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    mut ring: Consumer<f32>,
    lost: Arc<Lost>,
) -> Result<cpal::Stream, cpal::BuildStreamError>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = usize::from(config.channels.max(1));
    let keep = channels.min(2);
    device.build_output_stream::<T, _, _>(
        config,
        move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
            for frame in data.chunks_exact_mut(channels) {
                let whole = ring.slots() >= keep;
                for (i, out) in frame.iter_mut().enumerate() {
                    let sample = if whole && i < keep {
                        ring.pop().unwrap_or(0.)
                    } else {
                        0.
                    };
                    *out = T::from_sample(sample);
                }
            }
        },
        move |error| {
            if matches!(error, StreamError::DeviceNotAvailable) {
                lost.output.store(true, Ordering::Relaxed);
            }
        },
        None,
    )
}

// ----------------------------------------------------------------- pipeline

/// Our microphone: device samples in, sealed RTP packets out.
pub struct Outgoing {
    ssrc: u32,
    seq: u16,
    ts: u32,
    encoder: Encoder,
    vad: Vad,
    /// RNNoise and the voice threshold (`crate::denoise`).
    denoise: Stage,
    echo: Option<Echo>,
    gain: Option<Gain>,
    processing_generation: Option<u64>,
    local_echo: bool,
    capture: Option<CaptureBuffer>,
    /// Device samples not yet consumed (an incomplete L/R pair).
    pending: Vec<f32>,
    opus: [u8; 1500],
    dave: Vec<u8>,
    /// Sealed packets waiting to go out, reserved once per call.
    held: Vec<Vec<u8>>,
    held_len: usize,
    /// Loudest frame since [`Self::take_level`] (mean power).
    power: f32,
}

impl Outgoing {
    /// Creates the Opus encoder (only at call start).
    pub fn new(ssrc: u32) -> Option<Self> {
        let denoise = Stage::new();
        Some(Self {
            ssrc,
            seq: 0,
            ts: 0,
            encoder: Encoder::new().ok()?,
            vad: Vad::new(denoise.threshold()),
            denoise,
            echo: None,
            gain: None,
            processing_generation: None,
            local_echo: false,
            capture: None,
            pending: Vec::new(),
            opus: [0; 1500],
            dave: Vec::with_capacity(1500),
            held: (0..HELD_PACKETS)
                .map(|_| Vec::with_capacity(1500))
                .collect(),
            held_len: 0,
            power: 0.,
        })
    }

    pub fn speaking(&self) -> bool {
        self.vad.is_speaking()
    }

    /// Our volume step since the last call (see [`call_stats::step`]).
    pub fn take_level(&mut self) -> u8 {
        call_stats::step(std::mem::take(&mut self.power))
    }

    /// The capture device changed (or closed): start a fresh resampler and
    /// VAD. Returns whether we were speaking (send op 5 off).
    pub fn set_format(&mut self, format: Option<(u32, u16)>) -> bool {
        let was = self.vad.is_speaking();
        self.denoise.reset();
        self.echo = None;
        self.gain = None;
        self.processing_generation = None;
        self.held_len = 0;
        self.vad = Vad::new(self.denoise.threshold());
        self.capture = format.and_then(|(rate, channels)| CaptureBuffer::new(rate, channels));
        self.pending.clear();
        if let Some((rate, channels)) = format {
            // Enough for a whole ring read (`pending` is empty here).
            self.pending.reserve(ring_len(rate, channels));
        }
        was
    }

    /// Takes every sample the device ring holds and seals the frames it
    /// completes. Returns `Some(speaking)` when the VAD state changed.
    ///
    /// On `Some(true)` nothing is sent yet: Discord needs op 5 (Speaking)
    /// before any audio, so the caller sends it and then calls
    /// [`Self::flush`]. Otherwise the packets already went through `send`.
    pub fn pull(
        &mut self,
        ring: &mut Consumer<f32>,
        transport: &mut Transport,
        e2ee: Option<&mut E2ee>,
        mut send: impl FnMut(&[u8]),
    ) -> Option<bool> {
        let available = ring
            .slots()
            .min(self.pending.capacity() - self.pending.len());
        if let Ok(chunk) = ring.read_chunk(available) {
            let (a, b) = chunk.as_slices();
            self.pending.extend_from_slice(a);
            self.pending.extend_from_slice(b);
            chunk.commit_all();
        }
        let before = self.vad.is_speaking();
        if HELD.load(Ordering::Relaxed) != 0 {
            // A voice message is being recorded: the call hears nothing.
            self.pending.clear();
            self.held_len = 0;
            if before {
                self.vad = Vad::new(self.denoise.threshold());
            }
            return before.then_some(false);
        }
        let mut samples = std::mem::take(&mut self.pending);
        let used = self.push(&samples, transport, e2ee);
        samples.drain(..used);
        self.pending = samples;
        let after = self.vad.is_speaking();
        if !(after && !before) {
            self.flush(&mut send);
        }
        (before != after).then_some(after)
    }

    /// Sends the packets held back by [`Self::pull`], in order.
    pub fn flush(&mut self, mut send: impl FnMut(&[u8])) {
        for packet in &self.held[..self.held_len] {
            send(packet);
        }
        self.held_len = 0;
    }

    /// Feeds device samples; returns how many were consumed.
    fn push(
        &mut self,
        mut input: &[f32],
        transport: &mut Transport,
        mut e2ee: Option<&mut E2ee>,
    ) -> usize {
        let Some(mut capture) = self.capture.take() else {
            return input.len();
        };
        let total = input.len();
        loop {
            let used = capture.push(input);
            input = &input[used..];
            let mut popped = false;
            while let Some(frame) = capture.pop() {
                popped = true;
                self.frame(frame, transport, e2ee.as_deref_mut());
            }
            if input.is_empty() || (used == 0 && !popped) {
                break;
            }
        }
        self.capture = Some(capture);
        total - input.len()
    }

    pub fn reference(&mut self, mix: &StereoFrame) {
        if let Some(echo) = &mut self.echo {
            echo.reference(mix);
        }
    }

    fn refresh_processing(&mut self) {
        let generation = audio_prefs::generation();
        if self.processing_generation != Some(generation) {
            let (echo, agc) = audio_prefs::processing();
            self.local_echo = echo;
            if agc != self.gain.is_some() {
                self.gain = agc.then(Gain::default);
            }
            self.processing_generation = Some(generation);
        }
        let active = self.local_echo && !native_echo();
        if active != self.echo.is_some() {
            self.echo = active.then(Echo::default);
        }
    }

    /// One 20 ms frame at 48 kHz mono; its packets are held until
    /// [`Self::flush`]. Over [`HELD_PACKETS`] they are dropped.
    fn frame(&mut self, pcm: &MonoFrame, transport: &mut Transport, mut e2ee: Option<&mut E2ee>) {
        // The settings changed: the threshold applies at once; RNNoise is
        // created or released by `apply`/`refresh`.
        if let Some(threshold) = self.denoise.refresh() {
            self.vad.set_threshold(threshold);
        }
        self.refresh_processing();
        let mut clean;
        let pcm = if let Some(echo) = &mut self.echo {
            clean = *pcm;
            echo.cancel(&mut clean);
            &clean
        } else {
            pcm
        };
        let threshold = self.denoise.threshold();
        let detected = self.denoise.apply(pcm);
        let mut adjusted;
        let pcm = if let Some(gain) = &mut self.gain {
            adjusted = *detected;
            gain.apply(&mut adjusted, threshold);
            &adjusted
        } else {
            detected
        };
        self.power = self.power.max(power(pcm));
        let Some(len) = self.encoder.encode(pcm, &mut self.opus) else {
            self.ts = self.ts.wrapping_add(FRAME_SAMPLES as u32);
            return;
        };
        let (ssrc, seq, ts) = (self.ssrc, &mut self.seq, &mut self.ts);
        let (dave, held, held_len) = (&mut self.dave, &mut self.held, &mut self.held_len);
        let mut sent = false;
        self.vad
            .process_encoded(detected, &self.opus[..len], |opus| {
                let payload: &[u8] = match e2ee.as_deref_mut() {
                    Some(e2ee) => {
                        if !e2ee.encrypt_opus(opus, dave) {
                            return;
                        }
                        dave
                    }
                    None => opus,
                };
                let header = RtpHeader {
                    seq: *seq,
                    ts: *ts,
                    ssrc,
                };
                if let Some(slot) = held.get_mut(*held_len)
                    && transport.seal(header, payload, slot).is_some()
                {
                    *held_len += 1;
                }
                *seq = seq.wrapping_add(1);
                *ts = ts.wrapping_add(FRAME_SAMPLES as u32);
                sent = true;
            });
        if !sent {
            // Time passes for the receivers even when nothing is sent.
            self.ts = self.ts.wrapping_add(FRAME_SAMPLES as u32);
        }
    }
}

struct Peer {
    ssrc: u32,
    user: u64,
    jitter: JitterBuffer,
    decoder: Decoder,
    queued: u8,
    playing: bool,
    speaking: u8,
    /// This person's volume (feature 17).
    gain: f32,
    /// Their equalizer (their own or the general one); `None` when flat.
    eq: Option<Box<Eq>>,
    /// Packets lost on the way to us (gaps in the RTP sequence).
    loss: SeqLoss,
    /// Loudest frame since [`Incoming::take_levels`] (mean power).
    power: f32,
}

/// Mean power of a frame (1 = full scale).
fn power(pcm: &[f32]) -> f32 {
    pcm.iter().map(|s| s * s).sum::<f32>() / pcm.len().max(1) as f32
}

/// Everyone else: sealed RTP packets in, one mixed stereo frame out.
pub struct Incoming {
    peers: Vec<Peer>,
    plain: Vec<u8>,
    opus: Vec<u8>,
    pcm: StereoFrame,
    mixer: Mixer,
    /// The volumes last applied (see [`audio_prefs::generation`]).
    volumes: u64,
    /// The general volume of the call (0–2).
    master: f32,
    /// Packet loss of everyone in the last 10 s.
    loss: LossWindow,
    /// A Go Live's sound: the volume of its streamer's voice is not its own.
    flat: bool,
}

/// Volume of the Go Live we watch, in % (0 while muted).
static STREAM_VOLUME: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(100);

pub fn set_stream_volume(percent: u16) {
    STREAM_VOLUME.store(
        percent.min(audio_prefs::MAX_VOLUME),
        std::sync::atomic::Ordering::Relaxed,
    );
}

fn stream_gain() -> f32 {
    f32::from(STREAM_VOLUME.load(std::sync::atomic::Ordering::Relaxed)) / 100.
}

impl Default for Incoming {
    fn default() -> Self {
        Self {
            peers: Vec::new(),
            plain: Vec::with_capacity(1500),
            opus: Vec::with_capacity(1500),
            pcm: [0.; 2 * FRAME_SAMPLES],
            mixer: Mixer::new(),
            volumes: audio_prefs::generation(),
            master: audio_prefs::output_gain(),
            loss: LossWindow::default(),
            flat: false,
        }
    }
}

impl Incoming {
    /// The sound of a Go Live.
    pub fn of_stream() -> Self {
        Self {
            flat: true,
            ..Self::default()
        }
    }

    fn gain_of(&self, user: u64) -> f32 {
        if self.flat {
            1.
        } else {
            audio_prefs::user_gain(user)
        }
    }

    /// Adds the next 20 ms of a Go Live to the call, at its own volume.
    pub fn mix_stream_into(&mut self, mix: &mut StereoFrame, deaf: bool) {
        let sound = self.mix(deaf);
        let gain = stream_gain();
        if gain > 0. {
            for (out, sample) in mix.iter_mut().zip(sound) {
                *out = (*out + sample * gain).clamp(-1., 1.);
            }
        }
    }

    /// Speaking (op 5) maps `ssrc` to `user`. Creates the decoder.
    pub fn add(&mut self, ssrc: u32, user: u64) {
        if self.peers.iter().any(|p| p.ssrc == ssrc && p.user == user) {
            return;
        }
        // M5: a reassigned SSRC must not inherit another user's jitter
        // buffer and decoder, and a user keeps a single mapping.
        self.peers.retain(|p| p.ssrc != ssrc && p.user != user);
        if self.peers.len() >= MAX_PEERS {
            return;
        }
        let gain = self.gain_of(user);
        if let Ok(decoder) = Decoder::new() {
            self.peers.push(Peer {
                ssrc,
                user,
                jitter: JitterBuffer::new(),
                decoder,
                queued: 0,
                playing: false,
                speaking: 0,
                gain,
                eq: Eq::new(audio_prefs::user_bands(user)).map(Box::new),
                loss: SeqLoss::default(),
                power: 0.,
            });
        }
    }

    /// Someone else's audio is mapped (op 5): there is another member.
    pub fn has_peers(&self) -> bool {
        !self.peers.is_empty()
    }

    /// Once a second: packet loss of the last 10 s, in per mille (`None`:
    /// nobody sent anything).
    pub fn loss_second(&mut self) -> Option<u32> {
        let (mut expected, mut received) = (0, 0);
        for peer in &mut self.peers {
            let (e, r) = peer.loss.take();
            expected += e;
            received += r;
        }
        self.loss.push(expected, received);
        self.loss.permille()
    }

    /// Forgets the sequences: while deafened the server may stop sending,
    /// and that gap is not loss.
    pub fn restart_loss(&mut self) {
        self.loss = LossWindow::default();
        for peer in &mut self.peers {
            peer.loss = SeqLoss::default();
        }
    }

    /// The user left: its buffers and decoder are freed.
    pub fn remove_user(&mut self, user: u64) {
        self.peers.retain(|p| p.user != user);
    }

    /// A datagram from the voice server. Unknown SSRCs, RTCP and anything
    /// that fails authentication are dropped without touching state.
    pub fn packet(
        &mut self,
        packet: &[u8],
        transport: &Transport,
        e2ee: Option<&mut E2ee>,
    ) -> bool {
        let peers = &self.peers;
        let Some(header) = transport.open_known(packet, &mut self.plain, |ssrc| {
            peers.iter().any(|p| p.ssrc == ssrc)
        }) else {
            return false;
        };
        let Some(peer) = self.peers.iter_mut().find(|p| p.ssrc == header.ssrc) else {
            return false;
        };
        peer.loss.on_packet(header.seq);
        let payload: &[u8] = match e2ee {
            Some(e2ee) => {
                if !e2ee.decrypt(peer.user, &self.plain, &mut self.opus) {
                    return false;
                }
                &self.opus
            }
            None => &self.plain,
        };
        // Repeated packets (same seq and ts) are refused by the jitter buffer.
        if !peer.jitter.push(header.seq, header.ts, payload) {
            return false;
        }
        if payload != OPUS_SILENCE {
            peer.speaking = SPEAKING_FRAMES;
        }
        peer.queued = peer.queued.saturating_add(1);
        peer.playing |= peer.queued >= PREBUFFER;
        true
    }

    /// The next 20 ms of everyone mixed, at the call's general volume.
    /// Deafened: buffers still drain. A person muted locally (gain 0) is
    /// decoded but not mixed.
    pub fn mix(&mut self, deaf: bool) -> StereoFrame {
        let volumes = audio_prefs::generation();
        if volumes != self.volumes {
            self.volumes = volumes;
            self.master = audio_prefs::output_gain();
            for peer in self.peers.iter_mut().filter(|_| !self.flat) {
                peer.gain = audio_prefs::user_gain(peer.user);
                // Kept when the bands are the same: its memory avoids a click.
                let bands = audio_prefs::user_bands(peer.user);
                if peer.eq.as_ref().map_or([0; BANDS], |e| e.bands()) != bands {
                    peer.eq = Eq::new(bands).map(Box::new);
                }
            }
        }
        for peer in &mut self.peers {
            peer.speaking = peer.speaking.saturating_sub(1);
            if !peer.playing {
                continue;
            }
            match peer.jitter.pop() {
                Some(frame) => {
                    peer.queued = peer.queued.saturating_sub(1);
                    if peer.decoder.decode(frame, &mut self.pcm).is_some() {
                        peer.power = peer.power.max(power(&self.pcm));
                        if !deaf {
                            if let Some(eq) = &mut peer.eq {
                                eq.process(&mut self.pcm);
                            }
                            self.mixer.add(&self.pcm, peer.gain);
                        }
                    }
                }
                None => {
                    peer.playing = false;
                    peer.queued = 0;
                }
            }
        }
        self.mixer.take_scaled(self.master)
    }

    /// Each person's volume step since the last call.
    pub fn take_levels(&mut self, out: &mut Vec<(u64, u8)>) {
        out.extend(self.peers.iter_mut().map(|p| {
            let power = std::mem::take(&mut p.power);
            (p.user, call_stats::step(power))
        }));
    }

    /// Users heard in the last 300 ms.
    pub fn speaking(&self) -> impl Iterator<Item = u64> + '_ {
        self.peers.iter().filter(|p| p.speaking > 0).map(|p| p.user)
    }
}

/// Mixed 48 kHz stereo frames to the playback ring at the device format.
pub struct Output {
    resampler: Resampler,
    buf: Vec<f32>,
}

impl Output {
    pub fn new(rate: u32, channels: u16) -> Option<Self> {
        // 20 ms at the device rate, with room for the resampler's rounding.
        let len = (rate as usize / 50 + 2) * usize::from(channels);
        Some(Self {
            resampler: Resampler::output(rate, channels)?,
            buf: vec![0.; len],
        })
    }

    /// Frames to mix now so the ring holds about [`PLAYBACK_FRAMES`].
    pub fn wanted(&self, playback: &Playback) -> usize {
        let frame = (playback.rate as usize / 50) * usize::from(playback.channels);
        let queued = playback.ring.buffer().capacity() - playback.ring.slots();
        PLAYBACK_FRAMES.saturating_sub(queued / frame.max(1))
    }

    pub fn push(&mut self, mix: &StereoFrame, playback: &mut Playback) {
        let mut input: &[f32] = mix;
        while !input.is_empty() {
            let (read, written) = self.resampler.process(input, &mut self.buf);
            input = &input[read..];
            let free = playback.ring.slots().min(written);
            if let Ok(mut chunk) = playback.ring.write_chunk(free) {
                let (a, b) = chunk.as_mut_slices();
                let split = a.len();
                a.copy_from_slice(&self.buf[..split]);
                b.copy_from_slice(&self.buf[split..free]);
                chunk.commit_all();
            }
            if read == 0 {
                break;
            }
        }
    }
}

// ------------------------------------------------------------ voice messages

/// A stream of its own, beside the call's [`Devices`]: recording or playing
/// a voice message. WASAPI shared mode lets both run at once. It stays on
/// the thread that opened it.
pub struct Solo {
    _stream: cpal::Stream,
    lost: Arc<Lost>,
}

impl Solo {
    pub fn input() -> Result<(Self, Capture), DeviceLost> {
        let lost = Arc::default();
        let (_stream, capture) = open_input(&cpal::default_host(), &lost)?;
        Ok((Self { _stream, lost }, capture))
    }

    pub fn output() -> Result<(Self, Playback), DeviceLost> {
        let lost = Arc::default();
        let (_stream, playback) = open_output(&cpal::default_host(), &lost)?;
        Ok((Self { _stream, lost }, playback))
    }

    /// The device went away.
    pub fn lost(&self) -> bool {
        self.lost.input.load(Ordering::Relaxed) || self.lost.output.load(Ordering::Relaxed)
    }
}

/// [`MicHold`]s alive.
static HELD: AtomicUsize = AtomicUsize::new(0);

/// While it lives, the call in progress sends silence (its stream stays
/// open): the others do not hear a voice message being recorded.
pub struct MicHold(());

impl MicHold {
    pub fn new() -> Self {
        HELD.fetch_add(1, Ordering::Relaxed);
        Self(())
    }
}

impl Drop for MicHold {
    fn drop(&mut self) {
        HELD.fetch_sub(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::denoise::Level;
    use zeroize::Zeroizing;

    const RATE: u32 = 192_000;
    const SSRC: u32 = 0x1234;

    #[test]
    fn astra2_mic_change_and_mute_drop_old_audio() {
        let mut out = Outgoing::new(SSRC).unwrap();
        out.denoise = Stage::fixed(Level::Low);
        for format in [None, Some((48_000, 1))] {
            out.denoise.apply(&[0.8; dl_voice::FRAME_SAMPLES]);
            out.set_format(format);
            assert!(!out.denoise.allocated());
            assert!(
                out.denoise
                    .apply(&[0.; dl_voice::FRAME_SAMPLES])
                    .iter()
                    .all(|v| v.abs() < 1e-6)
            );
        }
    }

    fn tone(i: usize) -> f32 {
        (0.5 * (std::f64::consts::TAU * 440.0 * i as f64 / f64::from(RATE)).sin()) as f32
    }

    /// The user's microphone: 192 kHz stereo F32. A sine goes through the
    /// device ring, resampling, Opus, VAD, transport sealing and opening,
    /// the jitter buffer, Opus decoding and the mixer.
    #[test]
    fn audio_pipeline_synthetic() {
        let key = Zeroizing::new([7u8; 32]);
        let mut send_side = Transport::new("aead_xchacha20_poly1305_rtpsize", key.clone()).unwrap();
        let recv_side = Transport::new("aead_xchacha20_poly1305_rtpsize", key).unwrap();
        let mut out = Outgoing::new(SSRC).unwrap();
        // This test measures the codec path; suppression has its own.
        out.denoise = Stage::fixed(Level::Off);
        out.set_format(Some((RATE, 2)));
        let lookahead = out.encoder.lookahead();
        let mut incoming = Incoming::default();
        incoming.add(SSRC, 42);

        let (mut device, mut ring) = RingBuffer::new(ring_len(RATE, 2));
        // One second of tone, then silence to flush the codec delay.
        let seconds = RATE as usize;
        let total = seconds + RATE as usize / 10;
        let mut decoded = Vec::new();
        let mut packets = Vec::new();
        let mut spoke = false;
        // 10 ms device callbacks.
        for start in (0..total).step_by(RATE as usize / 100) {
            for i in start..start + RATE as usize / 100 {
                let s = if i < seconds { tone(i) } else { 0. };
                device.push(s).unwrap();
                device.push(s).unwrap();
            }
            let changed = out.pull(&mut ring, &mut send_side, None, |p| {
                packets.push(p.to_vec())
            });
            spoke |= changed == Some(true);
            out.flush(|p| packets.push(p.to_vec()));
            for packet in packets.drain(..) {
                assert!(incoming.packet(&packet, &recv_side, None));
                // Replays are dropped.
                assert!(!incoming.packet(&packet, &recv_side, None));
            }
            // Mix only what is queued: an empty buffer would add silence.
            while incoming.peers[0].playing && incoming.peers[0].queued > 0 {
                let mix = incoming.mix(false);
                decoded.extend(mix.as_chunks::<2>().0.iter().map(|&[l, r]| {
                    assert_eq!(l, r);
                    l
                }));
            }
        }
        assert!(spoke);
        assert_eq!(incoming.speaking().collect::<Vec<_>>(), [42]);

        // What the capture resampler feeds the encoder: 4:1 averages.
        let reference: Vec<f64> = (0..48_000)
            .map(|n| (0..4).map(|k| f64::from(tone(4 * n + k))).sum::<f64>() / 4.)
            .collect();
        let signal = reference.iter().map(|x| x * x).sum::<f64>();
        let (delay, noise) = (lookahead.saturating_sub(8)..=lookahead + 8)
            .map(|delay| {
                let noise = reference
                    .iter()
                    .zip(&decoded[delay..delay + reference.len()])
                    .map(|(x, &y)| (x - f64::from(y)).powi(2))
                    .sum::<f64>();
                (delay, noise)
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap();
        let snr = 10. * (signal / noise).log10();
        eprintln!("SNR {snr:.2} dB, retardo {delay} muestras");
        assert!(snr.is_finite() && snr >= 25., "SNR {snr:.2} dB");
    }

    /// Feature 17: each person's volume (0–200 %) reaches its peer, also
    /// for a peer mapped later; a value out of range is clamped.
    #[test]
    fn per_user_volume_reaches_the_mix() {
        const USER: u64 = 0xF17_0001;
        let _guard = audio_prefs::TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut inc = Incoming::default();
        inc.add(1, USER);
        audio_prefs::set_user_volume(USER, 50);
        inc.mix(true);
        assert!((inc.peers[0].gain - 0.5).abs() < 1e-6);
        audio_prefs::set_user_volume(USER, 900);
        inc.mix(true);
        assert!((inc.peers[0].gain - 2.0).abs() < 1e-6);
        inc.remove_user(USER);
        inc.add(2, USER);
        assert!((inc.peers[0].gain - 2.0).abs() < 1e-6);
        // Muted locally: gain 0, the volume is kept for later.
        audio_prefs::set_user_muted(USER, true);
        inc.mix(true);
        assert_eq!(inc.peers[0].gain, 0.);
        audio_prefs::set_user_muted(USER, false);
        inc.mix(true);
        assert!((inc.peers[0].gain - 2.0).abs() < 1e-6);
        audio_prefs::set_user_volume(USER, 100);
    }

    /// Muting a person does not mute their Go Live, which has a volume of
    /// its own.
    #[test]
    fn stream_sound_ignores_the_voice_volume() {
        const USER: u64 = 0xF17_0002;
        let _guard = audio_prefs::TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        audio_prefs::set_user_muted(USER, true);
        let mut stream = Incoming::of_stream();
        stream.add(1, USER);
        assert_eq!(stream.peers[0].gain, 1.);
        audio_prefs::set_user_muted(USER, false);
        audio_prefs::set_user_volume(USER, 30);
        stream.mix(false);
        assert_eq!(stream.peers[0].gain, 1.);
        audio_prefs::set_user_volume(USER, 100);
        set_stream_volume(900);
        assert_eq!(stream_gain(), 2.);
        set_stream_volume(0);
        // Muted or not, the call's own sound passes untouched.
        let mut mix = [0.25; 2 * FRAME_SAMPLES];
        stream.mix_stream_into(&mut mix, false);
        assert!(mix.iter().all(|&s| s == 0.25));
        set_stream_volume(100);
    }

    /// The ring of who speaks: the step is of the loudest frame and starts
    /// again once read.
    #[test]
    fn levels_are_taken_once() {
        let mut inc = Incoming::default();
        inc.add(1, 7);
        inc.peers[0].power = power(&[0.5; 64]);
        let mut out = Vec::new();
        inc.take_levels(&mut out);
        assert_eq!(out, [(7, call_stats::LEVELS)]);
        out.clear();
        inc.take_levels(&mut out);
        assert_eq!(out, [(7, 0)]);
    }

    /// A2-01: a chosen device is found by its id, never by a name another
    /// device shares; a chosen device that is gone is reported as missing
    /// (nothing opens), and only «Predeterminado» means the default.
    #[test]
    fn chosen_device_is_found_by_id_or_missing() {
        let ids = ["wasapi:{a}".to_owned(), "wasapi:{b}".to_owned()];
        assert_eq!(pick_device(&ids, Some("wasapi:{b}")), Pick::Index(1));
        assert_eq!(pick_device(&ids, Some("wasapi:{gone}")), Pick::Missing);
        assert_eq!(pick_device(&ids, None), Pick::Default);
    }

    /// A2-01: a chosen device that is unplugged keeps its row (marked)
    /// and stays selected, so the choice is not lost by opening the panel.
    #[test]
    fn missing_choice_keeps_its_row() {
        let entries = [DeviceEntry {
            id: "a".into(),
            label: "Altavoces".into(),
        }];
        let gone = Choice {
            id: "b".into(),
            label: "USB (2)".into(),
        };
        let (labels, choices, index) = settings_rows(&entries, Some(&gone));
        assert_eq!(
            labels,
            ["Predeterminado", "Altavoces", "USB (2) (no conectado)"]
        );
        assert_eq!(index, 2);
        assert_eq!(choices[index], Some(gone));
        let (_, choices, index) = settings_rows(&entries, None);
        assert_eq!(
            (index, &choices[1].as_ref().unwrap().id),
            (0, &"a".to_owned())
        );
    }

    /// A2-01: devices with the same name are shown apart.
    #[test]
    fn same_name_devices_are_numbered() {
        let names = ["USB", "Altavoces", "USB", "USB"].map(String::from);
        assert_eq!(
            numbered(&names),
            ["USB", "Altavoces", "USB (2)", "USB (3)"].map(String::from)
        );
    }

    /// A2-01: choosing the speakers leaves the microphone choice alone.
    #[test]
    fn one_direction_keeps_the_other() {
        let mic = Choice {
            id: "wasapi:{mic-f17}".into(),
            label: "USB (2)".into(),
        };
        set_input(Some(mic.clone()));
        set_output(None);
        assert_eq!(chosen_devices().0, Some(mic));
        set_input(None);
    }

    /// M5: an SSRC handed to another user starts from a clean jitter
    /// buffer and decoder, and the user keeps a single mapping.
    #[test]
    fn reassigned_ssrc_starts_clean() {
        let mut inc = Incoming::default();
        inc.add(1, 10);
        inc.add(2, 20);
        inc.peers[0].queued = 5;
        inc.peers[0].playing = true;
        inc.add(1, 20);
        assert_eq!(inc.peers.len(), 1);
        let peer = &inc.peers[0];
        assert_eq!((peer.ssrc, peer.user), (1, 20));
        assert_eq!((peer.queued, peer.playing), (0, false));
        // The same mapping again changes nothing.
        inc.peers[0].queued = 3;
        inc.add(1, 20);
        assert_eq!(inc.peers[0].queued, 3);
    }

    #[test]
    fn speaking_onset_waits_for_op5() {
        let key = Zeroizing::new([5u8; 32]);
        let mut tx = Transport::new("aead_xchacha20_poly1305_rtpsize", key).unwrap();
        let mut out = Outgoing::new(1).unwrap();
        out.denoise = Stage::fixed(Level::Off);
        out.set_format(Some((48_000, 1)));
        let (mut device, mut ring) = RingBuffer::new(ring_len(48_000, 1));
        for frame in 0..10 {
            for i in 0..FRAME_SAMPLES {
                let n = (frame * FRAME_SAMPLES + i) as f64;
                device
                    .push((0.5 * (std::f64::consts::TAU * 440.0 * n / 48_000.0).sin()) as f32)
                    .unwrap();
            }
            let mut sent = 0;
            let changed = out.pull(&mut ring, &mut tx, None, |_| sent += 1);
            if changed == Some(true) {
                // No audio may leave before op 5.
                assert_eq!(sent, 0);
                let mut held = 0;
                out.flush(|_| held += 1);
                // The two pre-roll frames and the current one.
                assert_eq!(held, 3);
                return;
            }
        }
        panic!("the VAD never opened");
    }

    /// Packets sent for 3 s of hiss at -30 dBFS (above the voice threshold),
    /// counting only the last 2 s.
    fn hiss_packets(denoise: Stage) -> usize {
        let key = Zeroizing::new([9u8; 32]);
        let mut tx = Transport::new("aead_xchacha20_poly1305_rtpsize", key).unwrap();
        let mut out = Outgoing::new(1).unwrap();
        out.denoise = denoise;
        out.set_format(Some((48_000, 1)));
        let (mut device, mut ring) = RingBuffer::new(ring_len(48_000, 1));
        let mut seed = 0x2545_F491_u32;
        let mut sent = 0;
        for frame in 0..150 {
            for _ in 0..FRAME_SAMPLES {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                let x = (seed as f32 / u32::MAX as f32) * 2. - 1.;
                device.push(0.055 * x).unwrap();
            }
            let mut n = 0;
            out.pull(&mut ring, &mut tx, None, |_| n += 1);
            out.flush(|_| n += 1);
            if frame >= 50 {
                sent += n;
            }
        }
        sent
    }

    /// With suppression on (medium or high), steady hiss stops opening the
    /// microphone; off, it is sent as voice (the old behaviour).
    #[test]
    fn suppression_keeps_hiss_off_the_call() {
        for level in [Level::Medium, Level::High] {
            assert_eq!(hiss_packets(Stage::fixed(level)), 0, "{level:?}");
        }
        // Low keeps 35 % of the original: a loud hiss may open the VAD for
        // a packet or two out of 100, never a steady stream.
        assert!(hiss_packets(Stage::fixed(Level::Low)) <= 5);
        assert!(hiss_packets(Stage::fixed(Level::Off)) >= 90);
    }

    #[test]
    fn unknown_ssrc_and_garbage_are_dropped() {
        let key = Zeroizing::new([3u8; 32]);
        let mut tx = Transport::new("aead_aes256_gcm_rtpsize", key.clone()).unwrap();
        let rx = Transport::new("aead_aes256_gcm_rtpsize", key).unwrap();
        let mut incoming = Incoming::default();
        let mut sealed = Vec::new();
        let header = RtpHeader {
            seq: 1,
            ts: 960,
            ssrc: 99,
        };
        tx.seal(header, &[0xf8, 1, 2], &mut sealed).unwrap();
        assert!(!incoming.packet(&sealed, &rx, None));
        incoming.add(99, 5);
        for len in 0..sealed.len() {
            assert!(!incoming.packet(&sealed[..len], &rx, None));
        }
        assert!(incoming.packet(&sealed, &rx, None));
        incoming.remove_user(5);
        assert!(incoming.peers.is_empty());
    }

    #[test]
    fn devices_are_lazy() {
        // Nothing is opened or spawned until a call asks for a device.
        let devices = Devices::default();
        assert!(
            devices.input_commands.is_none()
                && devices.output_commands.is_none()
                && devices.capture.is_none()
        );
    }

    /// A fake device that takes `delay` to open (the output `out_delay`);
    /// counts live streams.
    #[derive(Clone)]
    struct Slow {
        delay: Duration,
        out_delay: Duration,
        live: Arc<std::sync::atomic::AtomicUsize>,
    }

    struct Live(Arc<std::sync::atomic::AtomicUsize>);

    impl Drop for Live {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    impl Slow {
        fn stream(&self, delay: Duration) -> Live {
            std::thread::sleep(delay);
            self.live.fetch_add(1, Ordering::SeqCst);
            Live(Arc::clone(&self.live))
        }
    }

    impl Backend for Slow {
        type Stream = Live;

        fn open_input(&mut self, _: &Arc<Lost>) -> Result<(Live, Capture), DeviceLost> {
            let (_, ring) = RingBuffer::new(8);
            Ok((
                self.stream(self.delay),
                Capture {
                    ring,
                    rate: 48_000,
                    channels: 1,
                },
            ))
        }

        fn open_output(&mut self, _: &Arc<Lost>) -> Result<(Live, Playback), DeviceLost> {
            let (ring, _) = RingBuffer::new(8);
            Ok((
                self.stream(self.out_delay),
                Playback {
                    ring,
                    rate: 48_000,
                    channels: 1,
                },
            ))
        }
    }

    #[tokio::test]
    async fn slow_open_closes_the_late_stream() {
        let live = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let fake = Slow {
            delay: Duration::from_millis(300),
            out_delay: Duration::from_millis(300),
            live: Arc::clone(&live),
        };
        let mut devices = Devices::with_backend(Duration::from_millis(50), move || fake.clone());
        // The open gives up after 50 ms without blocking the runtime.
        let started = std::time::Instant::now();
        assert_eq!(devices.open_input().await, Err(DeviceLost::Input));
        assert_eq!(devices.open_output().await, Err(DeviceLost::Output));
        assert!(started.elapsed() < Duration::from_millis(250));
        assert!(devices.capture.is_none() && devices.playback.is_none());
        // When the device finally opens, nobody waits: the stream is closed.
        tokio::time::sleep(Duration::from_millis(900)).await;
        assert_eq!(live.load(Ordering::SeqCst), 0);
        drop(devices);
    }

    /// A2-03: hanging up closes the microphone even while the speakers
    /// are stuck opening: input and output never wait on each other.
    #[tokio::test]
    async fn stuck_output_never_holds_the_input() {
        let live = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let fake = Slow {
            delay: Duration::ZERO,
            out_delay: Duration::from_millis(1500),
            live: Arc::clone(&live),
        };
        let mut devices = Devices::with_backend(Duration::from_millis(50), move || fake.clone());
        assert_eq!(devices.open_input().await, Ok(()));
        assert_eq!(live.load(Ordering::SeqCst), 1);
        assert_eq!(devices.open_output().await, Err(DeviceLost::Output));
        // Hang up while the output is still opening.
        drop(devices);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(
            live.load(Ordering::SeqCst),
            0,
            "the microphone is still open"
        );
        // The late output is closed too once it opens.
        tokio::time::sleep(Duration::from_millis(1600)).await;
        assert_eq!(live.load(Ordering::SeqCst), 0);
    }

    /// The leave sound: closing the speakers «after» keeps them playing
    /// for the linger, while the microphone closes at once; the linger is
    /// capped.
    #[tokio::test]
    async fn speakers_linger_for_the_leave_sound() {
        let live = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let fake = Slow {
            delay: Duration::ZERO,
            out_delay: Duration::ZERO,
            live: Arc::clone(&live),
        };
        let mut devices = Devices::with_backend(Duration::from_secs(1), move || fake.clone());
        assert_eq!(devices.open_input().await, Ok(()));
        assert_eq!(devices.open_output().await, Ok(()));
        assert_eq!(live.load(Ordering::SeqCst), 2);
        devices.close_output_after(Duration::from_millis(250));
        assert!(devices.playback.is_none());
        drop(devices);
        tokio::time::sleep(Duration::from_millis(100)).await;
        // The microphone is gone; the speakers still play.
        assert_eq!(live.load(Ordering::SeqCst), 1);
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(live.load(Ordering::SeqCst), 0);
    }
}
