//! Opus en tramas de 20 ms. Los búferes de PCM y de red son del llamador.

use opus::{Application, Bitrate, Channels};

use crate::{
    FRAME_SAMPLES, MonoFrame, SAMPLE_RATE, StereoFrame,
    jitter::{MAX_PAYLOAD, Playout},
};

const BITRATE: i32 = 64_000;
pub(crate) const ENCODED_BYTES: usize = BITRATE as usize / 8 / 50;

pub struct Encoder {
    inner: opus::Encoder,
    lookahead: usize,
}

impl Encoder {
    pub fn new() -> Result<Self, opus::Error> {
        let mut inner = opus::Encoder::new(SAMPLE_RATE, Channels::Mono, Application::Audio)?;
        inner.set_bitrate(Bitrate::Bits(BITRATE))?;
        inner.set_vbr(false)?;
        inner.set_complexity(9)?;
        inner.set_inband_fec(true)?;
        inner.set_packet_loss_perc(10)?;
        let lookahead = inner.get_lookahead()? as usize;
        Ok(Self { inner, lookahead })
    }

    /// Para un mensaje de voz: 32 kbps variables, sin FEC (nada se pierde).
    pub fn note() -> Result<Self, opus::Error> {
        let mut inner = opus::Encoder::new(SAMPLE_RATE, Channels::Mono, Application::Audio)?;
        inner.set_bitrate(Bitrate::Bits(32_000))?;
        inner.set_vbr(true)?;
        let lookahead = inner.get_lookahead()? as usize;
        Ok(Self { inner, lookahead })
    }

    /// Retardo inicial del códec en muestras a 48 kHz.
    pub fn lookahead(&self) -> usize {
        self.lookahead
    }

    /// Devuelve los bytes escritos. Un búfer de menos de 160 bytes haría que
    /// Opus redujera la tasa, por lo que se rechaza sin consumir la trama.
    pub fn encode(&mut self, input: &MonoFrame, out: &mut [u8]) -> Option<usize> {
        self.inner
            .encode_float(input, out.get_mut(..ENCODED_BYTES)?)
            .ok()
    }
}

const STEREO_BITRATE: i32 = 192_000;

/// El audio de una pantalla compartida: música y películas, en estéreo.
pub struct StereoEncoder(opus::Encoder);

impl StereoEncoder {
    pub fn new() -> Result<Self, opus::Error> {
        let mut inner = opus::Encoder::new(SAMPLE_RATE, Channels::Stereo, Application::Audio)?;
        inner.set_bitrate(Bitrate::Bits(STEREO_BITRATE))?;
        // Corre en el hilo de red de la app: 5 suena igual a esta tasa.
        inner.set_complexity(5)?;
        inner.set_inband_fec(true)?;
        inner.set_packet_loss_perc(5)?;
        Ok(Self(inner))
    }

    /// Cambia la tasa sin reiniciar el estado ni la secuencia RTP del directo.
    pub fn set_high_quality(&mut self, high: bool) -> Result<(), opus::Error> {
        self.0
            .set_bitrate(Bitrate::Bits(if high { STEREO_BITRATE } else { 128_000 }))
    }

    /// Una trama de 20 ms intercalada; devuelve los bytes escritos.
    pub fn encode(&mut self, input: &StereoFrame, out: &mut [u8]) -> Option<usize> {
        self.0.encode_float(input, out).ok()
    }
}

/// Un decodificador por SSRC para mantener separado el historial de PLC.
pub struct Decoder(opus::Decoder);

impl Decoder {
    pub fn new() -> Result<Self, opus::Error> {
        opus::Decoder::new(SAMPLE_RATE, Channels::Stereo).map(Self)
    }

    /// Devuelve muestras por canal o `None` ante una carga inválida. En una
    /// pérdida, libopus usa FEC si está disponible y PLC en caso contrario.
    pub fn decode(&mut self, frame: Playout<'_>, pcm: &mut StereoFrame) -> Option<usize> {
        match frame {
            Playout::Frame { payload, .. } => self.decode_packet(payload, pcm, false),
            Playout::Lost { next } => next
                .and_then(|packet| self.decode_packet(packet, pcm, true))
                .or_else(|| self.0.decode_float(&[], pcm, false).ok()),
        }
    }

    /// Un paquete de un archivo, de cualquier duración (hasta 120 ms, que
    /// es lo que cabe en `pcm`). Devuelve muestras por canal.
    pub fn decode_any(&mut self, packet: &[u8], pcm: &mut [f32]) -> Option<usize> {
        if packet.is_empty() {
            return None;
        }
        self.0.decode_float(packet, pcm, false).ok()
    }

    fn decode_packet(&mut self, packet: &[u8], pcm: &mut StereoFrame, fec: bool) -> Option<usize> {
        if packet.is_empty()
            || packet.len() > MAX_PAYLOAD
            || self.0.get_nb_samples(packet).ok()? != FRAME_SAMPLES
        {
            return None;
        }
        self.0.decode_float(packet, pcm, fec).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_bitrate_can_change_without_recreating_the_encoder() {
        let mut encoder = StereoEncoder::new().unwrap();
        assert_eq!(encoder.0.get_bitrate().unwrap(), Bitrate::Bits(192_000));
        encoder.set_high_quality(false).unwrap();
        assert_eq!(encoder.0.get_bitrate().unwrap(), Bitrate::Bits(128_000));
        encoder.set_high_quality(true).unwrap();
        assert_eq!(encoder.0.get_bitrate().unwrap(), Bitrate::Bits(192_000));
    }

    #[test]
    fn stereo_channels_stay_apart() {
        let mut encoder = StereoEncoder::new().unwrap();
        let mut decoder = Decoder::new().unwrap();
        let mut packet = [0; 1500];
        let mut pcm = [0.; 2 * FRAME_SAMPLES];
        let (mut left, mut right) = (0., 0.);
        for n in 0..10 {
            let input: StereoFrame = std::array::from_fn(|i| {
                let t = (n * FRAME_SAMPLES + i / 2) as f32 / SAMPLE_RATE as f32;
                if i % 2 == 0 {
                    0.3 * (t * 2765.).sin()
                } else {
                    0.
                }
            });
            let len = encoder.encode(&input, &mut packet).unwrap();
            assert!(
                decoder
                    .decode_packet(&packet[..len], &mut pcm, false)
                    .is_some()
            );
            left = pcm.iter().step_by(2).map(|x| x.abs()).sum::<f32>();
            right = pcm.iter().skip(1).step_by(2).map(|x| x.abs()).sum();
        }
        assert!(left > 50. && right < left / 10., "{left} {right}");
    }

    #[test]
    fn encoder_requests_inband_fec_for_ten_percent_loss() {
        let mut encoder = Encoder::new().unwrap();
        assert!(encoder.inner.get_inband_fec().unwrap());
        assert_eq!(encoder.inner.get_packet_loss_perc().unwrap(), 10);
    }
}
