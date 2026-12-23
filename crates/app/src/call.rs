//! Voice on the UI side, without Slint: the voice panel's state, the
//! ringing of an incoming private call, the ring tone and the window's
//! keyboard shortcuts. The tone plays on its own short-lived «timbre»
//! thread, only while a call rings.
//!
//! The DAVE privacy code only reaches the panel's tooltip: nothing here
//! prints it (`PrivacyCode`'s `Debug` hides it too).

use std::sync::mpsc as std_mpsc;
use std::time::{Duration, Instant};

use crate::bridge::{PrivacyCode, UiCommand, UiUpdate};

/// A private call rings at most this long.
pub const RING_MAX: Duration = Duration::from_secs(30);
/// One ring: a tone of [`RING_ON`] and then silence, every [`RING_PERIOD`].
pub const RING_PERIOD: Duration = Duration::from_millis(2000);
pub const RING_ON: Duration = Duration::from_millis(800);
/// Highest sample value of the tone (quiet: it is a notice, not an alarm).
pub const RING_PEAK: f32 = 0.2;
/// The «double sine»: two notes a major third apart.
const RING_FREQS: [f32; 2] = [659.25, 830.61];
/// Envelope: linear attack, then an exponential fade to the end of the tone.
const RING_ATTACK: f32 = 0.015;
const RING_DECAY: f32 = 4.0;

// ------------------------------------------------------------- voice panel

/// What the voice panel shows. Mute and deafen are local choices sent to
/// the network thread; the rest comes from `UiUpdate`s.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VoicePanel {
    /// Channel of the call being joined or joined.
    pub channel: Option<u64>,
    /// Reached Session Description (`VoiceConnected`).
    pub connected: bool,
    pub ping_ms: u32,
    pub privacy: Option<PrivacyCode>,
    pub mute: bool,
    pub deaf: bool,
    /// The user hung up: the «you left» notice is not shown.
    hanging_up: bool,
    /// «Llamar» while joining: ring once the call is connected.
    ring_pending: bool,
    watch_pending: Option<u64>,
    /// The connection dropped and is being set up again (C3).
    pub reconnecting: bool,
}

impl VoicePanel {
    /// The user asked to join `channel` (a voice channel or a DM call).
    pub fn join(&mut self, guild: Option<u64>, channel: u64) -> UiCommand {
        self.channel = Some(channel);
        self.connected = false;
        // A1 review N10: a new call starts plain «Conectando…».
        self.reconnecting = false;
        self.ping_ms = 0;
        self.privacy = None;
        self.hanging_up = false;
        self.ring_pending = false;
        self.watch_pending = None;
        UiCommand::JoinVoice { guild, channel }
    }

    /// A2-02: the join command could not be queued: the panel goes back
    /// to what it was (the call in progress, if any, keeps its controls).
    pub fn restore(&mut self, before: VoicePanel) {
        *self = before;
    }

    /// «Llamar» on the private call `channel` (joined or being joined):
    /// rings the other side now if the call is connected, else once it is
    /// (see `take_ring`). Nothing for another channel.
    pub fn ring(&mut self, channel: u64) -> Option<UiCommand> {
        if self.channel != Some(channel) {
            return None;
        }
        if self.connected {
            return Some(ring_call(channel));
        }
        self.ring_pending = true;
        None
    }

    pub fn watch(&mut self, user: u64) -> Option<u64> {
        self.channel?;
        if self.connected {
            return Some(user);
        }
        self.watch_pending = Some(user);
        None
    }

    pub fn cancel_watch(&mut self) -> bool {
        self.watch_pending.take().is_some()
    }

    pub fn take_watch(&mut self) -> Option<u64> {
        if !self.connected {
            return None;
        }
        self.watch_pending.take()
    }

    /// After `VoiceConnected`: the ring «Llamar» left pending, if any.
    pub fn take_ring(&mut self) -> Option<UiCommand> {
        let channel = self.channel.filter(|_| self.connected)?;
        std::mem::take(&mut self.ring_pending).then(|| ring_call(channel))
    }

    /// The user hung up.
    pub fn hang_up(&mut self) -> Option<UiCommand> {
        self.channel.take()?;
        self.connected = false;
        self.reconnecting = false;
        self.ping_ms = 0;
        self.privacy = None;
        self.hanging_up = true;
        self.ring_pending = false;
        self.watch_pending = None;
        Some(UiCommand::LeaveVoice)
    }

    /// Applies a voice update. Returns the reason to show when the call
    /// ended without the user hanging up.
    pub fn apply(&mut self, update: &UiUpdate) -> Option<String> {
        match update {
            UiUpdate::VoiceConnected {
                channel,
                ping_ms,
                privacy_code,
            } => {
                // A move by a moderator also arrives here, with the new channel.
                if self.channel != Some(*channel) {
                    self.ring_pending = false;
                    self.watch_pending = None;
                }
                self.channel = Some(*channel);
                self.connected = true;
                self.ping_ms = *ping_ms;
                self.privacy = privacy_code.clone();
                self.hanging_up = false;
                self.reconnecting = false;
                None
            }
            UiUpdate::VoiceReconnecting { channel } => {
                if self.channel == Some(*channel) {
                    self.connected = false;
                    self.reconnecting = true;
                    self.ping_ms = 0;
                    self.privacy = None;
                }
                None
            }
            UiUpdate::VoiceDisconnected { reason } => {
                let mine = std::mem::take(&mut self.hanging_up);
                let was = self.channel.take().is_some();
                self.connected = false;
                self.reconnecting = false;
                self.ring_pending = false;
                self.watch_pending = None;
                self.ping_ms = 0;
                self.privacy = None;
                (was && !mine).then(|| reason.clone())
            }
            _ => None,
        }
    }

    /// Mute button or Ctrl+Shift+M. Unmuting while deafened also undeafens,
    /// as Discord does.
    pub fn toggle_mute(&mut self) -> Vec<UiCommand> {
        if self.deaf {
            self.deaf = false;
            self.mute = false;
            return vec![UiCommand::SetDeaf(false), UiCommand::SetMute(false)];
        }
        self.mute = !self.mute;
        vec![UiCommand::SetMute(self.mute)]
    }

    /// Deafen button or Ctrl+Shift+D.
    pub fn toggle_deaf(&mut self) -> Vec<UiCommand> {
        self.deaf = !self.deaf;
        vec![UiCommand::SetDeaf(self.deaf)]
    }

    /// The microphone is off (muted, or deafened, which mutes too).
    pub fn mic_off(&self) -> bool {
        self.mute || self.deaf
    }

    /// Second line of the panel.
    pub fn status(&self) -> String {
        if self.connected && self.ping_ms > 0 {
            tf!("Conectado · {} ms", self.ping_ms)
        } else if self.connected {
            t!("Conectado").to_owned()
        } else if self.reconnecting {
            t!("Reconectando…").to_owned()
        } else {
            t!("Conectando…").to_owned()
        }
    }

    /// The 30-digit code in six groups of five, on two lines.
    pub fn privacy_text(&self) -> String {
        self.privacy.as_ref().map_or_else(String::new, |c| {
            let digits: Vec<char> = c.0.chars().filter(char::is_ascii_digit).collect();
            let groups: Vec<String> = digits.chunks(5).map(|g| g.iter().collect()).collect();
            groups
                .chunks(3)
                .map(|line| line.join(" "))
                .collect::<Vec<_>>()
                .join("\n")
        })
    }
}

// ------------------------------------------------------------------ ringing

/// A private call ringing for us.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ring {
    pub channel: u64,
    pub from: Option<u64>,
    pub since: Instant,
    /// Play the tone (not in Do Not Disturb).
    pub sound: bool,
}

/// A ring that starts, and the one it replaces (to close first).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RingStart {
    pub ring: Ring,
    pub replaced: Option<u64>,
}

/// At most one call rings at a time, for at most [`RING_MAX`].
#[derive(Debug, Default)]
pub struct Ringer {
    ring: Option<Ring>,
}

impl Ringer {
    /// `IncomingCall`: returns the ring to start (window, balloon and tone),
    /// or `None` when it already rings or we are in that call. A call to
    /// another conversation replaces the current one: [`RingStart::replaced`]
    /// says whose window and tone must go first. `dnd`: the user is in Do
    /// Not Disturb (no tone; the window still shows).
    pub fn incoming(
        &mut self,
        channel: u64,
        from: Option<u64>,
        in_call: Option<u64>,
        dnd: bool,
        now: Instant,
    ) -> Option<RingStart> {
        if in_call == Some(channel) || self.ring.is_some_and(|r| r.channel == channel) {
            return None;
        }
        let ring = Ring {
            channel,
            from,
            since: now,
            sound: !dnd,
        };
        let replaced = self.ring.replace(ring).map(|r| r.channel);
        Some(RingStart { ring, replaced })
    }

    pub fn current(&self) -> Option<Ring> {
        self.ring
    }

    /// Accepted, declined, answered elsewhere or ended: stops the ring of
    /// `channel` (any ring with `None`). `true` if one stopped.
    pub fn stop(&mut self, channel: Option<u64>) -> bool {
        if self
            .ring
            .is_some_and(|r| channel.is_none_or(|c| c == r.channel))
        {
            self.ring = None;
            return true;
        }
        false
    }

    /// Time left before the ring gives up (zero once it should stop).
    pub fn remaining(&self, now: Instant) -> Option<Duration> {
        self.ring
            .map(|r| RING_MAX.saturating_sub(now.saturating_duration_since(r.since)))
    }

    /// The ring timer fired: stops a ring that reached [`RING_MAX`].
    pub fn expire(&mut self, now: Instant) -> bool {
        if self.remaining(now).is_some_and(|left| left.is_zero()) {
            self.ring = None;
            return true;
        }
        false
    }
}

// ---------------------------------------------------------------- ring tone

/// Sample `i` of the ring tone at `rate` Hz: a double sine with an
/// envelope, repeated every [`RING_PERIOD`]; silent from [`RING_MAX`] on.
pub fn ring_sample(i: u64, rate: u32) -> f32 {
    let rate = u64::from(rate.max(1));
    if i >= RING_MAX.as_secs() * rate {
        return 0.;
    }
    let period = RING_PERIOD.as_millis() as u64 * rate / 1000;
    let on = RING_ON.as_millis() as u64 * rate / 1000;
    let k = i % period.max(1);
    if k >= on {
        return 0.;
    }
    let t = k as f32 / rate as f32;
    let len = on as f32 / rate as f32;
    let attack = (t / RING_ATTACK).min(1.);
    // Fades to exactly zero at the end of the tone (no click).
    let fade = (-RING_DECAY * t).exp() * (1. - t / len);
    let tone: f32 = RING_FREQS
        .iter()
        .map(|f| (std::f32::consts::TAU * f * t).sin())
        .sum::<f32>()
        / RING_FREQS.len() as f32;
    RING_PEAK * attack * fade * tone
}

/// Plays the ring tone on the default output device while it lives (at
/// most [`RING_MAX`]). The device is opened on a «timbre» thread and closed
/// with it; dropping the player stops the sound at once.
pub struct RingPlayer {
    _stop: std_mpsc::Sender<()>,
}

impl RingPlayer {
    pub fn start() -> Option<Self> {
        if !crate::sounds::events::calls::ring_enabled() {
            return None;
        }
        let (tx, rx) = std_mpsc::channel::<()>();
        std::thread::Builder::new()
            .name("timbre".into())
            .spawn(move || {
                let stream = tone::open();
                // Returns when the player is dropped or after RING_MAX.
                let _ = rx.recv_timeout(RING_MAX);
                drop(stream);
            })
            .ok()?;
        Some(Self { _stop: tx })
    }
}

mod tone {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    use cpal::{FromSample, SampleFormat, SizedSample, StreamConfig};

    pub fn open() -> Option<cpal::Stream> {
        let device = cpal::default_host().default_output_device()?;
        let supported = device.default_output_config().ok()?;
        let config = supported.config();
        let stream = match supported.sample_format() {
            SampleFormat::F32 => build::<f32>(&device, &config),
            SampleFormat::I16 => build::<i16>(&device, &config),
            SampleFormat::U16 => build::<u16>(&device, &config),
            SampleFormat::I32 => build::<i32>(&device, &config),
            _ => return None,
        }
        .ok()?;
        stream.play().ok()?;
        Some(stream)
    }

    fn build<T: SizedSample + FromSample<f32>>(
        device: &cpal::Device,
        config: &StreamConfig,
    ) -> Result<cpal::Stream, cpal::BuildStreamError> {
        let channels = usize::from(config.channels.max(1));
        let rate = config.sample_rate;
        let sample = crate::sounds::events::calls::ring(rate);
        let mut i = 0u64;
        device.build_output_stream::<T, _, _>(
            config,
            // Computed sample by sample: no buffer, no allocation.
            move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
                for frame in data.chunks_exact_mut(channels) {
                    let s = T::from_sample(sample(i));
                    frame.fill(s);
                    i += 1;
                }
            },
            |_| {},
            None,
        )
    }
}

// ---------------------------------------------------------------- shortcuts

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shortcut {
    Mute,
    Deaf,
}

/// Ctrl+Shift+M and Ctrl+Shift+D from the main window's own key events
/// (no global hook). Fed with its focus, modifier and key events; acts
/// only while the window has the focus, and losing it forgets the held
/// modifiers, so a key pressed elsewhere never completes a shortcut.
#[derive(Debug, Default)]
pub struct ShortcutKeys {
    focused: bool,
    ctrl: bool,
    shift: bool,
    alt: bool,
}

impl ShortcutKeys {
    pub fn focus(&mut self, focused: bool) {
        *self = Self {
            focused,
            ..Self::default()
        };
    }

    pub fn modifiers(&mut self, ctrl: bool, shift: bool, alt: bool) {
        (self.ctrl, self.shift, self.alt) = (ctrl, shift, alt);
    }

    /// A key press (not a repeat). `key`: the physical key's letter, so it
    /// works with any keyboard layout.
    pub fn key(&self, key: char) -> Option<Shortcut> {
        if !self.focused || !self.ctrl || !self.shift || self.alt {
            return None;
        }
        match key.to_ascii_lowercase() {
            'm' => Some(Shortcut::Mute),
            'd' => Some(Shortcut::Deaf),
            _ => None,
        }
    }
}

fn ring_call(channel: u64) -> UiCommand {
    UiCommand::RingCall {
        channel,
        recipients: None,
        generation: 0,
    }
}

/// «Rechazar» or the ring window's close button: stop the ring for us only; the caller keeps ringing the rest.
pub fn decline(channel: u64, me: u64) -> UiCommand {
    UiCommand::StopRinging {
        channel,
        recipients: Some(vec![me]),
    }
}

/// `VoiceConnected` for `channel` while the panel was on `before`: the
/// channel we were moved out of, whose speaking rings must go (its member
/// list will not be sent again by our session).
pub fn moved_from(before: Option<u64>, channel: u64) -> Option<u64> {
    before.filter(|&old| old != channel)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DM: u64 = 40;
    const VOICE: u64 = 21;

    /// A2-02: a join the network thread refused (full wish list) puts the
    /// call in progress back whole: channel, state and hang-up.
    #[test]
    fn refused_join_keeps_the_current_call() {
        let mut p = VoicePanel::default();
        p.join(Some(1), VOICE);
        p.apply(&UiUpdate::VoiceConnected {
            channel: VOICE,
            ping_ms: 30,
            privacy_code: None,
        });
        let before = p.clone();
        p.join(None, DM);
        p.restore(before.clone());
        assert_eq!(p, before);
        assert_eq!(p.channel, Some(VOICE));
        assert!(p.connected);
        assert_eq!(p.hang_up(), Some(UiCommand::LeaveVoice));
    }

    #[test]
    fn call_create_rings() {
        let mut ringer = Ringer::default();
        let t0 = Instant::now();
        // CALL_CREATE that rings for us arrives as IncomingCall.
        let update = UiUpdate::IncomingCall {
            channel: DM,
            from: Some(7),
        };
        let UiUpdate::IncomingCall { channel, from } = update else {
            unreachable!()
        };
        let start = ringer.incoming(channel, from, None, false, t0).unwrap();
        let ring = start.ring;
        assert_eq!((ring.channel, ring.from, ring.sound), (DM, Some(7), true));
        assert_eq!(start.replaced, None);
        // A repeated CALL_UPDATE with the same ring does not restart it.
        assert!(ringer.incoming(DM, Some(7), None, false, t0).is_none());
        assert_eq!(ringer.current().unwrap().since, t0);
        // Already in that call: no ring.
        let mut other = Ringer::default();
        assert!(other.incoming(DM, None, Some(DM), false, t0).is_none());
        // Do Not Disturb: rings without sound.
        assert!(!other.incoming(DM, None, None, true, t0).unwrap().ring.sound);
        // Accepting (or the call ending) stops it; another call does not.
        assert!(!ringer.stop(Some(DM + 1)));
        assert!(ringer.stop(Some(DM)));
        assert!(ringer.current().is_none());
    }

    /// I-2: a second call replaces the first one, which must be closed
    /// (window and tone) before the new one opens.
    #[test]
    fn second_call_replaces_first_ring() {
        let mut ringer = Ringer::default();
        let t0 = Instant::now();
        ringer.incoming(DM, None, None, false, t0).unwrap();
        let start = ringer.incoming(DM + 1, None, None, false, t0).unwrap();
        assert_eq!(start.replaced, Some(DM));
        assert_eq!(ringer.current().unwrap().channel, DM + 1);
        // Declining the old one (its window) no longer touches the new ring.
        assert!(!ringer.stop(Some(DM)));
        assert!(ringer.current().is_some());
    }

    #[test]
    fn moved_from_only_on_another_channel() {
        assert_eq!(moved_from(Some(VOICE), VOICE + 1), Some(VOICE));
        assert_eq!(moved_from(Some(VOICE), VOICE), None);
        assert_eq!(moved_from(None, VOICE), None);
    }

    #[test]
    fn ring_stops_after_30s() {
        let mut ringer = Ringer::default();
        let t0 = Instant::now();
        ringer.incoming(DM, None, None, false, t0).unwrap();
        assert_eq!(ringer.remaining(t0), Some(RING_MAX));
        assert!(!ringer.expire(t0 + Duration::from_secs(29)));
        assert!(ringer.current().is_some());
        assert!(ringer.expire(t0 + RING_MAX));
        assert!(ringer.current().is_none());
        assert_eq!(RING_MAX, Duration::from_secs(30));
        // The tone itself is silent from 30 s on, even if nobody stops it.
        for rate in [44_100, 48_000] {
            let end = RING_MAX.as_secs() * u64::from(rate);
            assert!((end..end + 2 * u64::from(rate)).all(|i| ring_sample(i, rate) == 0.));
        }
    }

    #[test]
    fn ring_tone_is_bounded() {
        let rate = 48_000u32;
        let period = u64::from(rate) * RING_PERIOD.as_millis() as u64 / 1000;
        let on = u64::from(rate) * RING_ON.as_millis() as u64 / 1000;
        let samples: Vec<f32> = (0..period).map(|i| ring_sample(i, rate)).collect();
        assert!(
            samples
                .iter()
                .all(|s| s.is_finite() && s.abs() <= RING_PEAK)
        );
        // Audible, starts and ends at silence (no clicks), then a pause.
        let peak = samples.iter().fold(0f32, |m, s| m.max(s.abs()));
        assert!(peak > RING_PEAK * 0.3, "peak {peak}");
        assert!(samples[0].abs() < 1e-6);
        assert!(samples[on as usize - 1].abs() < 1e-3);
        assert!(samples[on as usize..].iter().all(|&s| s == 0.));
        // Repeats every period.
        assert_eq!(ring_sample(5, rate), ring_sample(period + 5, rate));
    }

    fn connected(channel: u64) -> UiUpdate {
        UiUpdate::VoiceConnected {
            channel,
            ping_ms: 0,
            privacy_code: None,
        }
    }

    #[test]
    fn regression_watch_once_connected() {
        let mut p = VoicePanel::default();
        p.join(Some(1), 7);
        assert_eq!(p.watch(42), None);
        assert_eq!(p.take_watch(), None);
        p.apply(&connected(7));
        assert_eq!(p.take_watch(), Some(42));
        assert_eq!(p.take_watch(), None);
        assert_eq!(p.watch(43), Some(43));
        p.join(Some(1), 8);
        p.watch(44);
        p.apply(&connected(9));
        assert_eq!(p.take_watch(), None);
        p.join(Some(1), 10);
        p.watch(45);
        assert!(p.cancel_watch());
        p.apply(&connected(10));
        assert_eq!(p.take_watch(), None);
    }

    #[test]
    fn call_button_rings_once_connected() {
        let mut p = VoicePanel::default();
        assert_eq!(p.ring(7), None);
        assert_eq!(p.take_ring(), None);
        p.join(None, 7);
        // Joining: nothing is sent before the call is confirmed.
        assert_eq!(p.ring(7), None);
        assert_eq!(p.take_ring(), None);
        p.apply(&connected(7));
        assert_eq!(p.take_ring(), Some(ring_call(7)));
        // Only once.
        assert_eq!(p.take_ring(), None);
        // Another channel never rings.
        assert_eq!(p.ring(8), None);
        // A join that fails or ends forgets the pending ring.
        p.join(None, 9);
        p.ring(9);
        p.apply(&UiUpdate::VoiceDisconnected {
            reason: String::new(),
        });
        p.join(None, 9);
        p.apply(&connected(9));
        assert_eq!(p.take_ring(), None);
    }

    #[test]
    fn call_button_rings_again_in_open_call() {
        let mut p = VoicePanel::default();
        p.join(None, 7);
        p.apply(&connected(7));
        assert_eq!(p.ring(7), Some(ring_call(7)));
        assert_eq!(p.ring(7), Some(ring_call(7)));
        assert_eq!(p.take_ring(), None);
    }

    #[test]
    fn decline_stops_only_our_ring() {
        assert_eq!(
            decline(7, 1),
            UiCommand::StopRinging {
                channel: 7,
                recipients: Some(vec![1])
            }
        );
    }

    #[test]
    fn voice_panel_state_from_updates() {
        let mut panel = VoicePanel::default();
        assert_eq!(
            panel.join(Some(9), VOICE),
            UiCommand::JoinVoice {
                guild: Some(9),
                channel: VOICE
            }
        );
        assert_eq!((panel.channel, panel.connected), (Some(VOICE), false));
        assert_eq!(panel.status(), "Conectando…");
        // C3: a lost connection says so, until it is back.
        let mut lost = panel.clone();
        lost.apply(&UiUpdate::VoiceConnected {
            channel: lost.channel.unwrap(),
            ping_ms: 30,
            privacy_code: None,
        });
        lost.apply(&UiUpdate::VoiceReconnecting {
            channel: lost.channel.unwrap(),
        });
        assert_eq!(lost.status(), "Reconectando…");
        assert!(!lost.connected);
        // N10: joining another call from there starts fresh.
        lost.join(None, 77);
        assert_eq!(lost.status(), "Conectando…");
        let code = "123456789012345678901234567890";
        let connected = UiUpdate::VoiceConnected {
            channel: VOICE,
            ping_ms: 42,
            privacy_code: Some(PrivacyCode(code.into())),
        };
        assert_eq!(panel.apply(&connected), None);
        assert!(panel.connected);
        assert_eq!(panel.status(), "Conectado · 42 ms");
        assert_eq!(panel.privacy_text(), "12345 67890 12345\n67890 12345 67890");
        // Mute, deafen (which shows the mic off) and unmute (undeafens).
        assert_eq!(panel.toggle_mute(), vec![UiCommand::SetMute(true)]);
        assert!(panel.mic_off());
        panel.toggle_mute();
        assert_eq!(panel.toggle_deaf(), vec![UiCommand::SetDeaf(true)]);
        assert!(panel.mic_off() && panel.deaf);
        assert_eq!(
            panel.toggle_mute(),
            vec![UiCommand::SetDeaf(false), UiCommand::SetMute(false)]
        );
        assert!(!panel.mic_off());
        // Moved by a moderator: the panel follows.
        let moved = UiUpdate::VoiceConnected {
            channel: VOICE + 1,
            ping_ms: 40,
            privacy_code: None,
        };
        panel.apply(&moved);
        assert_eq!(panel.channel, Some(VOICE + 1));
        assert_eq!(panel.privacy_text(), "");
        // Kicked: the reason shows.
        let kicked = UiUpdate::VoiceDisconnected {
            reason: "Te desconectaron del canal de voz.".into(),
        };
        assert_eq!(
            panel.apply(&kicked).as_deref(),
            Some("Te desconectaron del canal de voz.")
        );
        assert_eq!(panel.channel, None);
        // Our own hang up: no notice.
        panel.join(None, VOICE);
        assert_eq!(panel.hang_up(), Some(UiCommand::LeaveVoice));
        assert_eq!(panel.channel, None);
        let left = UiUpdate::VoiceDisconnected {
            reason: "Has salido de la llamada.".into(),
        };
        assert_eq!(panel.apply(&left), None);
        assert_eq!(panel.hang_up(), None);
    }

    #[test]
    fn shortcuts_only_in_window() {
        let mut keys = ShortcutKeys::default();
        keys.modifiers(true, true, false);
        // Before the window has the focus: nothing.
        assert_eq!(keys.key('m'), None);
        keys.focus(true);
        keys.modifiers(true, true, false);
        assert_eq!(keys.key('M'), Some(Shortcut::Mute));
        assert_eq!(keys.key('d'), Some(Shortcut::Deaf));
        assert_eq!(keys.key('x'), None);
        // Focus lost: the keys and the held modifiers no longer count.
        keys.focus(false);
        assert_eq!(keys.key('m'), None);
        keys.modifiers(true, true, false);
        assert_eq!(keys.key('m'), None);
        // Focus back: the modifiers held elsewhere are forgotten.
        keys.focus(true);
        assert_eq!(keys.key('m'), None);
        // Other combinations are not ours.
        for (ctrl, shift, alt) in [
            (true, false, false),
            (false, true, false),
            (true, true, true),
        ] {
            keys.modifiers(ctrl, shift, alt);
            assert_eq!(keys.key('m'), None);
        }
    }
}
