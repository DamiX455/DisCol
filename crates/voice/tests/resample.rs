use dl_voice::resample::{CaptureBuffer, Resampler};

#[test]
fn capture_ring_keeps_two_complete_frames_across_callbacks() {
    let mut ring = CaptureBuffer::new(192_000, 2).unwrap();
    let mut input = vec![0.25; 7680];
    input.extend([0.5; 7680]);
    input.extend([0.75; 7680]);
    assert_eq!(ring.push(&input[..510]), 510);
    assert!(ring.pop().is_none());
    assert_eq!(ring.push(&input[510..]), 15_360 - 510);
    assert_eq!(ring.push(&input[15_360..]), 0);
    assert_eq!(ring.pop(), Some(&[0.25; 960]));
    assert_eq!(ring.push(&input[15_360..]), 7680);
    assert_eq!(ring.pop(), Some(&[0.5; 960]));
    assert_eq!(ring.pop(), Some(&[0.75; 960]));
    assert!(ring.pop().is_none());
}

#[test]
fn resample_192k_stereo_to_48k_mono() {
    let mut resampler = Resampler::input(192_000, 2).unwrap();
    // Promediar ambos canales y los cuatro instantes, incluso entre callbacks.
    let input = [1., 0., 0.5, -0.5, 1., 1., 0., -0.5].repeat(960);
    let mut out = [0.; 960];
    assert_eq!(resampler.process(&input[..6], &mut out), (6, 0));
    assert_eq!(resampler.process(&input[6..], &mut out), (7674, 960));
    assert_eq!(out, [0.3125; 960]);
    let mut half = Resampler::input(96_000, 1).unwrap();
    assert_eq!(half.process(&[0., 1., -1., 0.], &mut out), (4, 2));
    assert_eq!(out[..2], [0.5, -0.5]);
}

#[test]
fn resample_fractional_continuous_across_callbacks() {
    let ramp: Vec<_> = (0..882).map(|i| i as f32 / 882.).collect();
    let mut r = Resampler::input(44_100, 1).unwrap();
    let mut mono = [0.; 960];
    let (read, written) = r.process(&ramp[..413], &mut mono);
    assert_eq!(read, 413);
    assert_eq!(
        r.process(&ramp[read..], &mut mono[written..]),
        (469, 960 - written)
    );
    assert!((mono[480] - 0.5).abs() < 0.001);
    for pair in mono[1..].windows(2) {
        assert!((pair[1] - pair[0] - 1. / 960.).abs() < 1e-6);
    }
    let stereo: Vec<_> = mono.iter().flat_map(|&s| [s, -s]).collect();
    let mut output = Resampler::output(44_100, 2).unwrap();
    let mut device = [0.; 1764];
    assert_eq!(output.process(&stereo, &mut device), (1920, 1764));
    assert!((device[882] - 0.5).abs() < 0.001);
    assert_eq!(device[883], -device[882]);
}

#[test]
fn resample_output_handles_short_buffers_and_mono() {
    let mut up = Resampler::output(192_000, 1).unwrap();
    let mut out = [0.; 8];
    let (read, written) = up.process(&[1., -1., 1., 1.], &mut out[..5]);
    assert_eq!((read, written), (4, 5));
    assert_eq!(up.process(&[], &mut out[written..]), (0, 3));
    assert_eq!(out, [0., 0., 0., 0., 0.25, 0.5, 0.75, 1.]);
    assert!(Resampler::input(0, 1).is_none());
    assert!(Resampler::output(48_000, 0).is_none());
}
