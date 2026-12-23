use super::*;

fn index(cue: Cue) -> usize {
    match cue {
        Cue::Join | Cue::PeerJoin | Cue::Chime(_) => 2,
        Cue::PeerLeave => 3,
        Cue::Leave => 4,
        Cue::Mute => 5,
        Cue::Unmute => 6,
        Cue::Deafen => 7,
        Cue::Undeafen => 8,
    }
}

pub(crate) fn join_gain() -> f32 {
    settings()[2].gain(false)
}

/// Mezcla en la salida de la llamada, incluso al ensordecer.
pub(crate) struct Player {
    source: Option<Source>,
    gain: f32,
}

impl Player {
    pub(crate) fn new() -> Self {
        Self {
            source: None,
            gain: 0.,
        }
    }

    pub(crate) fn play(&mut self, cue: Cue) {
        let i = index(cue);
        self.gain = settings()[i].gain(false);
        self.stop();
        if self.gain == 0. {
            return;
        }
        if !matches!(cue, Cue::Chime(_) | Cue::Leave)
            && let Some(clip) = asset(i).and_then(Clip::open)
        {
            self.source = Some(Source::Clip(clip));
            return;
        }
        let mut player = CuePlayer::new();
        player.play(cue);
        self.source = Some(Source::Cue(player));
    }

    pub(crate) fn playing(&self) -> bool {
        self.source.is_some()
    }

    pub(crate) fn stop(&mut self) {
        self.source = None;
    }

    pub(crate) fn mix_into(&mut self, mix: &mut StereoFrame, gain: f32) {
        let Some(source) = self.source.as_mut() else {
            return;
        };
        let mut frame = [0.; FRAME_SAMPLES * 2];
        if !source.frame(&mut frame, self.gain * gain) {
            self.stop();
            return;
        }
        for (dst, x) in mix.iter_mut().zip(frame) {
            *dst = (*dst + x).clamp(-1., 1.);
        }
        if matches!(source, Source::Cue(player) if !player.playing()) {
            self.stop();
        }
    }
}

/// El anillo que se cierra al colgar solo admite 200 ms. Un WAV puede durar más.
pub(crate) fn hang_up(master: f32) -> bool {
    let gain = settings()[4].gain(false) * master;
    if gain == 0. {
        return true;
    }
    // En las pruebas no suena por los altavoces reales: se comprueba el anillo.
    if cfg!(test) {
        return false;
    }
    let Some(wav) = asset(4).and_then(Clip::open) else {
        return false;
    };
    spawn(gain, move || Some(Source::Clip(wav)));
    true
}

/// En el hilo del timbre, antes de entrar en el callback de audio.
pub(crate) fn ring(rate: u32) -> impl Fn(u64) -> f32 + Send + 'static {
    let gain = settings()[0].gain(false);
    let mut samples = Vec::new();
    if gain > 0.
        && let Some(mut clip) = asset(0).and_then(Clip::open)
    {
        let mut frame = [0.; FRAME_SAMPLES * 2];
        for _ in 0..MAX_SECONDS * 50 {
            if !clip.frame(&mut frame) {
                break;
            }
            samples.extend(frame.iter().step_by(2).copied());
        }
    }
    let period = (crate::call::RING_PERIOD.as_millis() as u64 * u64::from(SAMPLE_RATE) / 1000)
        .max(samples.len() as u64);
    move |i| {
        if samples.is_empty() {
            return crate::call::ring_sample(i, rate) * gain;
        }
        let at = i * u64::from(SAMPLE_RATE) / u64::from(rate.max(1)) % period;
        samples.get(at as usize).copied().unwrap_or_default() * gain
    }
}

pub(crate) fn ring_enabled() -> bool {
    settings()[0].gain(false) > 0.
}

#[cfg(test)]
mod checks {
    use super::*;

    #[test]
    fn imported_join_and_regular_join_share_controls_but_leaving_is_distinct() {
        assert_eq!(index(Cue::Chime(1)), index(Cue::PeerJoin));
        assert_eq!(index(Cue::PeerJoin), index(Cue::Join));
        assert_ne!(index(Cue::Leave), index(Cue::PeerLeave));
        for i in 2..=8 {
            assert_eq!(index(fallback(i)), i);
        }
    }
}
