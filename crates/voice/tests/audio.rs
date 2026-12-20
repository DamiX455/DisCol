use dl_voice::{
    device::{AudioIo, DeviceLost, FakeAudio},
    mixer::Mixer,
    vad::{Vad, VadAction},
};

#[test]
fn mixer_saturates() {
    let mut mixer = Mixer::new();
    let mut samples = [0.0; 1920];
    samples[..4].copy_from_slice(&[0.75, -0.75, 0.125, -0.125]);
    mixer.add(&samples, 0.5);
    mixer.add(&samples, 3.0);
    mixer.add(&samples, -1.0);
    assert_eq!(mixer.take()[..4], [1.0, -1.0, 0.3125, -0.3125]);
    assert_eq!(mixer.take(), [0.0; 1920]);
}

#[test]
fn mixer_order_independent() {
    let mut mixer = Mixer::new();
    for voices in [[0.75, 0.75, -0.75], [0.75, -0.75, 0.75]] {
        for voice in voices {
            let mut samples = [0.; 1920];
            samples[..2].copy_from_slice(&[voice, -voice]);
            mixer.add(&samples, 1.);
        }
        assert_eq!(mixer.take()[..2], [0.75, -0.75]);
    }
}

#[test]
fn mixer_nan_is_silence() {
    let mut mixer = Mixer::new();
    let mut samples = [0.; 1920];
    samples[..4].copy_from_slice(&[f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.25]);
    mixer.add(&[0.25; 1920], 1.);
    mixer.add(&samples, 1.);
    assert_eq!(mixer.take()[..4], [0.25, 0.25, 0.25, 0.5]);
}

#[test]
fn mixer_invalid_gain_does_not_poison_other_voices() {
    let mut mixer = Mixer::new();
    mixer.add(&[0.25; 1920], 1.);
    mixer.add(&[0.5; 1920], f32::NAN);
    mixer.add(&[0.25; 1920], 1.);
    assert_eq!(mixer.take()[0], 0.5);
}

const VOICE: [f32; 960] = [0.5; 960];
const QUIET: [f32; 960] = [0.0; 960];

#[test]
fn vad_hysteresis() {
    let mut vad = Vad::new(0.3);
    // RMS ≈ 0,354, media absoluta 0,25, pico 0,5.
    let mut pulse = QUIET;
    pulse[..480].fill(0.5);
    assert_eq!(vad.process(&pulse), VadAction::Idle);
    assert_eq!(vad.process(&pulse), VadAction::Idle);
    assert_eq!(vad.process(&QUIET), VadAction::Idle);
    assert_eq!(vad.process(&pulse), VadAction::Idle);
    assert_eq!(vad.process(&pulse), VadAction::Idle);
    assert_eq!(vad.process(&pulse), VadAction::Voice);
    assert!(vad.is_speaking());
    for _ in 0..14 {
        assert_eq!(vad.process(&QUIET), VadAction::Voice);
    }
    assert_eq!(vad.process(&VOICE), VadAction::Voice);
    vad.set_threshold(0.4);
    for _ in 0..14 {
        assert_eq!(vad.process(&pulse), VadAction::Voice);
    }
    assert!(matches!(vad.process(&pulse), VadAction::Silence(_)));
    assert!(!vad.is_speaking());
}

#[test]
fn vad_emits_5_silence_frames() {
    let mut vad = Vad::new(0.1);
    for _ in 0..3 {
        vad.process(&VOICE);
    }
    for _ in 0..14 {
        assert_eq!(vad.process(&QUIET), VadAction::Voice);
    }
    for _ in 0..5 {
        assert_eq!(vad.process(&QUIET), VadAction::Silence([0xf8, 0xff, 0xfe]));
    }
    for _ in 0..20 {
        assert_eq!(vad.process(&QUIET), VadAction::Idle);
    }
}

#[test]
fn vad_preroll_sends_first_frames() {
    let mut vad = Vad::new(0.1);
    let mut sent = Vec::new();
    let frames = [&VOICE, &QUIET, &VOICE, &VOICE, &VOICE, &VOICE];
    for (i, pcm) in frames.into_iter().enumerate() {
        vad.process_encoded(pcm, &[i as u8; 160], |packet| sent.push(packet.to_vec()));
        if i < 4 {
            assert!(sent.is_empty());
        } else if i == 4 {
            assert_eq!(sent, [[2; 160], [3; 160], [4; 160]]);
        }
    }
    assert_eq!(sent, [[2; 160], [3; 160], [4; 160], [5; 160]]);
}

#[test]
fn vad_resume_during_silence_tail() {
    let mut vad = Vad::new(0.1);
    for _ in 0..3 {
        vad.process(&VOICE);
    }
    for _ in 0..14 {
        vad.process(&QUIET);
    }
    let mut sent = Vec::new();
    vad.process_encoded(&QUIET, &[0], |packet| sent.push(packet.to_vec()));
    assert!(!vad.is_speaking());
    let action = vad.process_encoded(&VOICE, &[1], |packet| sent.push(packet.to_vec()));
    assert_eq!(action, VadAction::Voice);
    assert!(vad.is_speaking());
    assert_eq!(sent, [vec![0xf8, 0xff, 0xfe], vec![1]]);
    assert_eq!(vad.process(&QUIET), VadAction::Voice);
}

#[test]
fn device_lost_keeps_call() {
    let mut audio = FakeAudio::default();
    audio.open_output().unwrap();
    audio.open_input().unwrap();
    assert!(audio.input_open() && audio.output_open());
    audio.lose(DeviceLost::Input);
    let event = audio.poll_lost().unwrap();
    assert_eq!(event, DeviceLost::Input);
    assert!(event.to_string().contains("micrófono"));
    assert!(!audio.input_open());
    assert!(audio.output_open());
    assert!(audio.poll_lost().is_none());
    audio.open_input().unwrap();
    audio.lose(DeviceLost::Output);
    assert_eq!(audio.poll_lost(), Some(DeviceLost::Output));
    assert!(audio.input_open() && !audio.output_open());
    audio.close_input();
    audio.close_output();
    assert!(!audio.input_open() && !audio.output_open());
}
