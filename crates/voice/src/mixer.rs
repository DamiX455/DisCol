use crate::StereoFrame;

/// Una mezcla de 20 ms. La ganancia de cada participante se aplica antes de sumar.
pub struct Mixer {
    mix: StereoFrame,
}

impl Mixer {
    pub fn new() -> Self {
        Self {
            mix: [0.; 2 * crate::FRAME_SAMPLES],
        }
    }

    pub fn add(&mut self, samples: &StereoFrame, gain: f32) {
        if !gain.is_finite() || gain <= 0. {
            return;
        }
        let gain = gain.min(2.);
        for (dst, src) in self.mix.iter_mut().zip(samples) {
            if src.is_finite() {
                *dst += src * gain;
            }
        }
    }

    pub fn take(&mut self) -> StereoFrame {
        std::mem::replace(&mut self.mix, [0.; 2 * crate::FRAME_SAMPLES]).map(|x| x.clamp(-1., 1.))
    }

    /// La mezcla con el volumen general (`gain`, de 0 a 2) y un limitador
    /// suave: lineal hasta 0,9 y, por encima, una curva que nunca pasa de 1.
    /// Así el 200 % no distorsiona con recortes duros.
    pub fn take_scaled(&mut self, gain: f32) -> StereoFrame {
        let gain = if gain.is_finite() {
            gain.clamp(0., 2.)
        } else {
            1.
        };
        std::mem::replace(&mut self.mix, [0.; 2 * crate::FRAME_SAMPLES])
            .map(|x| soft_clip(x * gain))
    }
}

/// Lineal hasta ±0,9; por encima se acerca a ±1 sin llegar a recortar.
pub fn soft_clip(x: f32) -> f32 {
    const KNEE: f32 = 0.9;
    let a = x.abs();
    if a <= KNEE {
        return x;
    }
    let over = (a - KNEE) / (1. - KNEE);
    (KNEE + (1. - KNEE) * over.tanh()).copysign(x)
}

impl Default for Mixer {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaled_mix_applies_the_master_volume() {
        let mut m = Mixer::new();
        let frame = [0.2; 2 * crate::FRAME_SAMPLES];
        m.add(&frame, 1.);
        assert!(m.take_scaled(0.5).iter().all(|&v| (v - 0.1).abs() < 1e-6));
        m.add(&frame, 1.);
        assert!(m.take_scaled(2.).iter().all(|&v| (v - 0.4).abs() < 1e-6));
        m.add(&frame, 1.);
        assert!(m.take_scaled(0.).iter().all(|&v| v == 0.));
        m.add(&frame, 1.);
        assert!(
            m.take_scaled(f32::NAN)
                .iter()
                .all(|&v| (v - 0.2).abs() < 1e-6)
        );
    }

    #[test]
    fn soft_clip_never_exceeds_one_and_is_monotonic() {
        assert_eq!(soft_clip(0.5), 0.5);
        assert_eq!(soft_clip(-0.9), -0.9);
        let mut last = 0.;
        for i in 0..=400 {
            let x = i as f32 / 100.;
            let y = soft_clip(x);
            assert!(y <= 1. && y >= last, "{x} → {y}");
            assert_eq!(soft_clip(-x), -y);
            last = y;
        }
        assert!(soft_clip(1.2) > 0.99);
    }
}
