use dl_voice::{
    StereoFrame,
    codec::{Decoder, Encoder},
    jitter::{JitterBuffer, Playout},
};

fn tone(i: usize) -> f32 {
    (0.5 * (std::f64::consts::TAU * 440.0 * i as f64 / 48_000.0).sin()) as f32
}

#[test]
fn opus_roundtrip_snr_over_25db() {
    let mut encoder = Encoder::new().unwrap();
    let mut decoder = Decoder::new().unwrap();
    let lookahead = encoder.lookahead();
    let mut packet = [0; 1500];
    let mut pcm = [0.; 1920];
    let mut decoded = Vec::with_capacity(48_960);
    // La trama de ceros permite medir también las últimas muestras del tono.
    for i in 0..=50 {
        let input = if i == 50 {
            [0.; 960]
        } else {
            std::array::from_fn(|n| tone(i * 960 + n))
        };
        let len = encoder.encode(&input, &mut packet).unwrap();
        assert_eq!(len, 160);
        let frame = Playout::Frame {
            seq: i as u16,
            ts: (i * 960) as u32,
            payload: &packet[..len],
        };
        assert_eq!(decoder.decode(frame, &mut pcm), Some(960));
        for &[left, right] in pcm.as_chunks::<2>().0 {
            assert_eq!(left, right);
            decoded.push(left);
        }
    }
    // En modo híbrido el retardo real puede diferir unas muestras del nominal.
    // Comparamos el mismo segundo completo para todos los retardos.
    let reference: Vec<_> = (0..48_000).map(|i| f64::from(tone(i))).collect();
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
    eprintln!("SNR {snr:.2} dB, retardo {delay} muestras (lookahead {lookahead})");
    assert!(snr.is_finite() && snr > 25.);
}

fn decode_next(decoder: &mut Decoder, jitter: &mut JitterBuffer) -> StereoFrame {
    let mut pcm = [f32::NAN; 1920];
    assert_eq!(decoder.decode(jitter.pop().unwrap(), &mut pcm), Some(960));
    assert!(pcm.iter().all(|x| x.is_finite()));
    pcm
}

#[test]
fn lost_frame_recovered_with_fec() {
    let mut encoder = Encoder::new().unwrap();
    let mut decoder = Decoder::new().unwrap();
    let mut jitter = JitterBuffer::new();
    let mut packets = [[0; 160]; 5];
    for (i, packet) in packets.iter_mut().enumerate() {
        let input = std::array::from_fn(|n| tone(i * 960 + n));
        assert_eq!(encoder.encode(&input, packet), Some(160));
        if i != 3 {
            assert!(jitter.push(i as u16, (i * 960) as u32, packet));
        }
    }

    // Mismo historial para comparar la recuperación y el PLC de libopus.
    let mut reference = opus::Decoder::new(48_000, opus::Channels::Stereo).unwrap();
    let mut plc = opus::Decoder::new(48_000, opus::Channels::Stereo).unwrap();
    let mut expected = [0.; 1920];
    let mut concealed = [0.; 1920];
    for packet in &packets[..3] {
        reference
            .decode_float(packet, &mut expected, false)
            .unwrap();
        plc.decode_float(packet, &mut concealed, false).unwrap();
        decode_next(&mut decoder, &mut jitter);
    }

    reference
        .decode_float(&packets[4], &mut expected, true)
        .unwrap();
    plc.decode_float(&[], &mut concealed, false).unwrap();
    assert!(expected != concealed, "la señal de prueba debe incluir FEC");
    assert!(
        decode_next(&mut decoder, &mut jitter) == expected,
        "la trama perdida debe usar el FEC de la siguiente"
    );

    // El mismo paquete se reproduce después con su audio normal.
    reference
        .decode_float(&packets[4], &mut expected, false)
        .unwrap();
    assert!(decode_next(&mut decoder, &mut jitter) == expected);
    assert!(jitter.pop().is_none());
}

#[test]
fn plc_on_lost() {
    let mut encoder = Encoder::new().unwrap();
    let mut decoder = Decoder::new().unwrap();
    let mut jitter = JitterBuffer::new();
    let mut reference = opus::Decoder::new(48_000, opus::Channels::Stereo).unwrap();
    let mut expected = [0.; 1920];
    let mut packet = [0; 160];
    for i in 0..2 {
        let input = std::array::from_fn(|n| tone(i * 960 + n));
        assert_eq!(encoder.encode(&input, &mut packet), Some(160));
        assert!(jitter.push(i as u16, (i * 960) as u32, &packet));
        reference
            .decode_float(&packet, &mut expected, false)
            .unwrap();
        decode_next(&mut decoder, &mut jitter);
    }
    // Para la primera pérdida falta el sucesor y para la segunda es inválido.
    assert!(jitter.push(4, 3840, &[0xff]));
    for _ in 0..2 {
        reference.decode_float(&[], &mut expected, false).unwrap();
        let pcm = decode_next(&mut decoder, &mut jitter);
        assert!(pcm == expected, "la trama perdida debe usar PLC");
        assert!(pcm.iter().any(|x| x.abs() > 0.01));
    }
    assert!(
        decoder
            .decode(jitter.pop().unwrap(), &mut expected)
            .is_none()
    );
}

#[test]
fn codec_rejects_invalid_frames_and_small_buffers() {
    let mut encoder = Encoder::new().unwrap();
    assert!(encoder.encode(&[0.; 960], &mut [0; 159]).is_none());
    let mut decoder = Decoder::new().unwrap();
    let mut pcm = [0.; 1920];
    // Un paquete vacío no es una solicitud de PLC. 0xF0 indica 10 ms.
    for payload in [&[][..], &[0xf0, 0xff, 0xfe], &[0xff], &[0; 1501]] {
        let frame = Playout::Frame {
            seq: 0,
            ts: 0,
            payload,
        };
        assert!(decoder.decode(frame, &mut pcm).is_none());
    }
    let silence = Playout::Frame {
        seq: 1,
        ts: 960,
        payload: &[0xf8, 0xff, 0xfe],
    };
    assert_eq!(decoder.decode(silence, &mut pcm), Some(960));
}
