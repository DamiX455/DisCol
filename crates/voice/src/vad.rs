use crate::{FRAME_SAMPLES, MonoFrame, codec::ENCODED_BYTES};

const ATTACK: u8 = 3;
const RELEASE: u8 = 15;
const SILENCE_FRAMES: u8 = 5;
const OPUS_SILENCE_PACKET: [u8; 3] = [0xf8, 0xff, 0xfe];

/// Acción de envío para este intervalo de 20 ms.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VadAction {
    Idle,
    Voice,
    Silence([u8; 3]),
}

pub struct Vad {
    threshold: f32,
    speaking: bool,
    consecutive: u8,
    silence_left: u8,
    preroll: [Vec<u8>; 2],
}

impl Vad {
    /// Umbral RMS en amplitud lineal del PCM normalizado.
    pub fn new(threshold: f32) -> Self {
        Self {
            threshold: threshold.max(0.),
            speaking: false,
            consecutive: 0,
            silence_left: 0,
            preroll: std::array::from_fn(|_| Vec::with_capacity(ENCODED_BYTES)),
        }
    }

    pub fn set_threshold(&mut self, threshold: f32) {
        self.threshold = threshold.max(0.);
    }

    /// Los cambios de este estado indican cuándo emitir Speaking (op 5).
    pub fn is_speaking(&self) -> bool {
        self.speaking
    }

    /// Solo detección. Para transmitir con pre-roll, usar `process_encoded`.
    pub fn process(&mut self, pcm: &MonoFrame) -> VadAction {
        self.process_encoded(pcm, &[], |_| {})
    }

    /// Procesa el PCM y su paquete Opus juntos. Al abrir el micrófono,
    /// `send` recibe las dos tramas anteriores y luego la actual, en orden.
    pub fn process_encoded(
        &mut self,
        pcm: &MonoFrame,
        packet: &[u8],
        mut send: impl FnMut(&[u8]),
    ) -> VadAction {
        let action = self.detect(pcm);
        match action {
            VadAction::Idle => {
                self.preroll.swap(0, 1);
                let newest = &mut self.preroll[1];
                newest.clear();
                newest.extend_from_slice(packet);
            }
            VadAction::Voice => {
                for previous in &mut self.preroll {
                    if !previous.is_empty() {
                        send(previous);
                        previous.clear();
                    }
                }
                send(packet);
            }
            VadAction::Silence(silence) => send(&silence),
        }
        action
    }

    fn detect(&mut self, pcm: &MonoFrame) -> VadAction {
        let energy = pcm.iter().map(|x| x * x).sum::<f32>() / FRAME_SAMPLES as f32;
        let loud = energy.sqrt() > self.threshold;
        if loud == self.speaking {
            self.consecutive = 0;
        } else {
            self.consecutive += 1;
            let required = if loud { ATTACK } else { RELEASE };
            // Durante la cola de silencio se puede reanudar sin otro ataque.
            if self.consecutive >= required || self.silence_left > 0 {
                self.speaking = loud;
                self.consecutive = 0;
                self.silence_left = if loud { 0 } else { SILENCE_FRAMES };
            }
        }

        if self.speaking {
            VadAction::Voice
        } else if self.silence_left > 0 {
            self.silence_left -= 1;
            VadAction::Silence(OPUS_SILENCE_PACKET)
        } else {
            VadAction::Idle
        }
    }
}
