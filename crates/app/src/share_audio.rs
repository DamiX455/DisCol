//! El audio de lo compartido: PCM del auxiliar → volumen → Opus estéreo →
//! DAVE → RTP, en la conexión del Go Live y con su SSRC de audio. Solo
//! existe mientras llega sonido; con el audio apagado no se reserva nada.

use dl_voice::{E2ee, FRAME_SAMPLES, RtpHeader, StereoEncoder, StereoFrame, Transport};

/// Lo que manda el auxiliar en cada trama: 20 ms de 16 bits estéreo.
const PCM_BYTES: usize = FRAME_SAMPLES * 4;
/// Tramas de silencio exacto antes de dar por terminada una ráfaga.
const RELEASE: u32 = 10;
/// Cierre de ráfaga que pide Discord: cinco tramas de silencio Opus.
const SILENCE: [u8; 3] = [0xf8, 0xff, 0xfe];
const SILENCE_FRAMES: u32 = 5;

pub struct ShareAudio {
    ssrc: u32,
    seq: u16,
    encoder: StereoEncoder,
    speaking: bool,
    quiet: u32,
    /// Marca de la última trama enviada.
    last: u32,
    dave: Vec<u8>,
    wire: Vec<u8>,
    /// El primer paquete de una ráfaga espera a que salga el op 5.
    held: bool,
}

impl ShareAudio {
    pub fn new(ssrc: u32, seq: u16) -> Option<Self> {
        let mut encoder = StereoEncoder::new().ok()?;
        encoder
            .set_high_quality(crate::video_quality::hq_audio())
            .ok()?;
        Some(Self {
            ssrc,
            seq,
            encoder,
            speaking: false,
            quiet: 0,
            last: 0,
            dave: Vec::with_capacity(768),
            wire: Vec::with_capacity(768),
            held: false,
        })
    }

    pub fn update_quality(&mut self) {
        let _ = self
            .encoder
            .set_high_quality(crate::video_quality::hq_audio());
    }

    pub fn next_sequence(&self) -> u16 {
        self.seq
    }

    /// Una trama del auxiliar (`ts` en muestras). `Some(sonando)` cuando
    /// cambia el estado y hay que mandar el op 5; al empezar, el paquete
    /// espera en [`Self::flush`].
    pub fn push(
        &mut self,
        ts: u32,
        pcm: &[u8],
        volume: u8,
        transport: &mut Transport,
        e2ee: &mut E2ee,
        mut send: impl FnMut(&[u8]),
    ) -> Option<bool> {
        if pcm.len() != PCM_BYTES {
            return None;
        }
        self.flush(&mut send);
        let silent = volume == 0 || pcm.iter().all(|&b| b == 0);
        self.quiet = if silent { self.quiet + 1 } else { 0 };
        if !self.speaking && silent {
            return None;
        }
        if self.quiet > RELEASE {
            return self.finish(transport, e2ee, send);
        }
        // E01: sin DAVE no sale nada; la ráfaga empieza cuando lo haya.
        if !e2ee.is_e2ee_active() {
            return None;
        }
        let input = samples(pcm, volume);
        let mut opus = [0; 1500];
        let len = self.encoder.encode(&input, &mut opus)?;
        if !self.seal(ts, &opus[..len], transport, e2ee) {
            return None;
        }
        self.last = ts;
        if std::mem::replace(&mut self.speaking, true) {
            send(&self.wire);
            return None;
        }
        self.held = true;
        Some(true)
    }

    /// El paquete que esperaba al op 5.
    pub fn flush(&mut self, mut send: impl FnMut(&[u8])) {
        if std::mem::take(&mut self.held) {
            send(&self.wire);
        }
    }

    /// Fin de la ráfaga: cinco tramas de silencio. `Some(false)` si sonaba.
    pub fn finish(
        &mut self,
        transport: &mut Transport,
        e2ee: &mut E2ee,
        mut send: impl FnMut(&[u8]),
    ) -> Option<bool> {
        self.flush(&mut send);
        if !std::mem::take(&mut self.speaking) {
            return None;
        }
        for n in 1..=SILENCE_FRAMES {
            let ts = self.last.wrapping_add(n * FRAME_SAMPLES as u32);
            if self.seal(ts, &SILENCE, transport, e2ee) {
                send(&self.wire);
            }
        }
        Some(false)
    }

    fn seal(&mut self, ts: u32, opus: &[u8], transport: &mut Transport, e2ee: &mut E2ee) -> bool {
        if !e2ee.encrypt_opus(opus, &mut self.dave) {
            return false;
        }
        let header = RtpHeader {
            seq: self.seq,
            ts,
            ssrc: self.ssrc,
        };
        if transport.seal(header, &self.dave, &mut self.wire).is_none() {
            return false;
        }
        self.seq = self.seq.wrapping_add(1);
        true
    }
}

/// PCM de 16 bits a coma flotante, con el volumen (0–200 %) y sin pasarse.
fn samples(pcm: &[u8], volume: u8) -> StereoFrame {
    let gain = f32::from(volume) / 100. / 32_768.;
    std::array::from_fn(|i| {
        let v = i16::from_le_bytes([pcm[2 * i], pcm[2 * i + 1]]);
        (f32::from(v) * gain).clamp(-1., 1.)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_scales_and_never_clips_over_one() {
        let mut pcm = vec![0; PCM_BYTES];
        pcm[..2].copy_from_slice(&16_384i16.to_le_bytes());
        pcm[2..4].copy_from_slice(&(-30_000i16).to_le_bytes());
        assert_eq!(samples(&pcm, 100)[0], 0.5);
        assert_eq!(samples(&pcm, 50)[0], 0.25);
        assert_eq!(samples(&pcm, 200)[..2], [1., -1.]);
        assert!(samples(&pcm, 0).iter().all(|&x| x == 0.));
    }
}
