//! Voz v8. Los sockets y los temporizadores pertenecen al llamador.

#[cfg(all(
    feature = "test-server",
    not(feature = "test-server-release"),
    not(dl_dev_profile)
))]
compile_error!("test-server solo se permite en el perfil de desarrollo");

pub mod clip;
pub mod codec;
pub mod crypto;
pub mod cue;
pub mod device;
pub mod e2ee;
pub mod eq;
pub mod gateway;
pub mod jitter;
pub mod loss;
pub mod mixer;
pub mod ogg;
pub mod processing;
pub mod protocol;
pub mod resample;
pub mod rtcp;
pub mod rtp;
pub mod stream;
pub mod stretch;
pub mod udp;
pub mod vad;
pub mod video_rtp;

pub use clip::Clip;
pub use codec::{Decoder, Encoder, StereoEncoder};
pub use crypto::Transport;
pub use cue::{CHIMES, Cue, CuePlayer};
pub use device::{AudioIo, DeviceLost, FakeAudio};
pub use e2ee::E2ee;
pub use eq::{Bands, Eq};
pub use gateway::{RetryBudget, VoiceAction, VoiceFatal, VoiceSession};
pub use jitter::{JitterBuffer, Playout};
pub use loss::{LossWindow, SeqLoss};
pub use mixer::Mixer;
pub use ogg::{OggReader, OggWriter};
pub use protocol::{DaveEvent, ProposalOperation};
pub use resample::{CaptureBuffer, Resampler};
pub use rtp::{RtpHeader, parse_rtp};
pub use stretch::Stretch;
pub use udp::{ip_discovery_request, parse_ip_discovery};
pub use vad::{Vad, VadAction};

/// Formato interno de una trama de voz de 20 ms. Estéreo intercalado L, R.
pub const SAMPLE_RATE: u32 = 48_000;
pub const FRAME_SAMPLES: usize = SAMPLE_RATE as usize / 50;
pub type MonoFrame = [f32; FRAME_SAMPLES];
pub type StereoFrame = [f32; 2 * FRAME_SAMPLES];
