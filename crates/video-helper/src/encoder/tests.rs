use super::*;
use crate::mf::Media;

const CONFIG: Config = Config {
    text: false,
    codec: 0,
    width: 1280,
    height: 720,
    fps: 30,
    bitrate: 2_500_000,
};

fn gradient(mut encoder: Encoder) -> Result<()> {
    let backend = std::mem::discriminant(encoder.backend.as_ref().unwrap());
    let mut image = Image {
        width: 1280,
        height: 720,
        data: vec![128; 1280 * 720 * 3 / 2],
        native: None,
    };
    let ctl = Control::default();
    let mut packets = Vec::new();
    for i in 0..30 {
        for (x, y) in image.data[..1280 * 720].iter_mut().enumerate() {
            *y = 16 + ((x % 1280 + x / 1280 + i * 3) % 220) as u8;
        }
        packets.extend(encoder.push(&mut image, i as u64 * 3000, i == 15, &ctl)?);
    }
    packets.extend(encoder.finish()?);
    assert_eq!(
        std::mem::discriminant(encoder.backend.as_ref().unwrap()),
        backend,
        "cambio de codificador inesperado"
    );
    assert_eq!(packets.len(), 30);
    for (i, p) in packets.iter().enumerate() {
        assert_eq!(p.ts, i as u32 * 3000);
        let units: Vec<_> = units(&p.data).collect();
        let kinds: Vec<_> = units.iter().map(|n| n[0] & 31).collect();
        let idr = kinds.contains(&5);
        assert_eq!(p.keyframe, idr);
        if i == 0 || i == 15 {
            assert!(idr, "falta IDR en {i}: {kinds:?}");
        }
        if idr {
            let sps = kinds.iter().position(|&k| k == 7).unwrap();
            let pps = kinds.iter().position(|&k| k == 8).unwrap();
            assert!(sps < pps && pps < kinds.iter().position(|&k| k == 5).unwrap());
            let s = units[sps];
            assert!(
                s[1] == 100 || (s[1] == 66 && s[2] & 0x40 != 0),
                "perfil {:?}",
                &s[..4]
            );
        }
        for n in units.iter().filter(|n| matches!(n[0] & 31, 1 | 5)) {
            assert_ne!(slice_type(n).unwrap() % 5, 1, "slice B en {i}");
        }
    }
    Ok(())
}

#[test]
fn encoder_emits_sps_pps_idr() -> Result<()> {
    let _media = Media::start()?;
    let enc = Encoder::new(CONFIG, None)?;
    #[cfg(feature = "openh264")]
    assert!(!matches!(enc.backend, Some(Backend::Open(_))));
    gradient(enc)
}

#[test]
fn two_second_gop_and_clock_wrap() -> Result<()> {
    let _media = Media::start()?;
    let c = Config {
        text: false,
        codec: 0,
        width: 640,
        height: 360,
        fps: 15,
        bitrate: 900_000,
    };
    let mut enc = Encoder::new(c, None)?;
    let mut frame = Image {
        width: 640,
        height: 360,
        data: vec![128; 640 * 360 * 3 / 2],
        native: None,
    };
    let ctl = Control::default();
    let mut packets = Vec::new();
    let origin = (1u64 << 32) - 6000;
    for n in 0..32 {
        packets.extend(enc.push(&mut frame, origin + n * 6000, false, &ctl)?);
    }
    packets.extend(enc.finish()?);
    assert_eq!(packets.len(), 32);
    assert_eq!(packets[0].ts, u32::MAX - 5999);
    assert_eq!(packets[1].ts, 0);
    assert!(packets[0].keyframe && packets[30].keyframe);
    assert!(packets[1..30].iter().all(|p| !p.keyframe));
    Ok(())
}

#[test]
fn microsoft_software_gradient() -> Result<()> {
    let _media = Media::start()?;
    gradient(Encoder::software(CONFIG)?)
}

#[cfg(feature = "openh264")]
#[test]
fn openh264_gradient() -> Result<()> {
    gradient(Encoder::open(CONFIG)?)
}

#[test]
fn repeats_headers_and_rejects_b_slices() {
    let mut headers = Headers::default();
    headers.remember(&[0, 0, 1, 0x67, 100, 0x28, 0, 0, 1, 0x68, 5]);
    for _ in 0..2 {
        let packet = headers.packet(&[0, 0, 1, 0x65, 0xb8], 42).unwrap().unwrap();
        assert_eq!(
            packet.data,
            [
                0, 0, 0, 1, 0x67, 100, 0x28, 0, 0, 0, 1, 0x68, 5, 0, 0, 0, 1, 0x65, 0xb8
            ]
        );
    }
    // first_mb_in_slice=0, slice_type=1 (010) o 6 (00111).
    for byte in [0xa0, 0x9c] {
        assert!(headers.packet(&[0, 0, 1, 0x41, byte], 0).is_err());
    }
    assert!(headers.packet(&[0, 0, 1, 0x41], 0).is_err());
}

#[test]
fn oversized_frame_drops_and_requests_idr() -> Result<()> {
    let mut headers = Headers::default();
    headers.remember(&[0, 0, 1, 0x67, 100, 0x28, 0, 0, 1, 0x68, 5]);
    let mut data = vec![1; ipc::MAX_PAYLOAD + 1];
    data[..5].copy_from_slice(&[0, 0, 1, 0x65, 0xb8]);
    for len in [ipc::MAX_PAYLOAD + 1, ipc::MAX_PAYLOAD] {
        // La segunda AU solo se pasa del límite al anteponer SPS/PPS.
        assert!(headers.packet(&data[..len], 0)?.is_none());
        assert!(headers.take_request());
        assert!(!headers.take_request());
        assert!(headers.packet(&[0, 0, 1, 0x41, 0xc0], 1)?.is_none());
        assert!(headers.packet(&[0, 0, 1, 0x65, 0xb8], 2)?.unwrap().keyframe);
    }
    Ok(())
}

#[test]
fn gpu_timeout_retries_once() {
    let mut retry = Retry::default();
    let timeout: Error = std::io::Error::from(std::io::ErrorKind::TimedOut).into();
    assert!(!retry.hardware(&"error de formato".into()));
    assert!(retry.hardware(&timeout));
    assert!(!retry.hardware(&timeout));
}

#[test]
fn pause_skips_encoder_input() -> Result<()> {
    let _media = Media::start()?;
    let mut enc = Encoder::software(CONFIG)?;
    let ctl = Control::default();
    ctl.command(ipc::Command::TogglePause);
    let mut empty = Image::default();
    assert!(enc.push(&mut empty, 0, false, &ctl)?.is_empty());
    ctl.command(ipc::Command::TogglePause);
    assert!(enc.push(&mut empty, 0, false, &ctl).is_err());
    Ok(())
}

#[test]
fn annex_b_handles_mixed_prefixes_and_padding() {
    let input = [
        0, 0, 0, 1, 0x67, 66, 0, 0, 1, 0x68, 7, 0, 0, 0, 0, 1, 0x65, 0xb8, 0, 0,
    ];
    assert_eq!(
        units(&input).collect::<Vec<_>>(),
        [&[0x67, 66][..], &[0x68, 7], &[0x65, 0xb8]]
    );
    assert!(units(&[0, 0, 1, 0, 0, 1]).next().is_none());
}

#[test]
fn hevc_sync_repeats_parameter_sets() -> Result<()> {
    let mut h = Headers::default();
    let idr = [0, 0, 1, 38, 1, 7];
    assert!(h.hevc(&idr, 0)?.is_none());
    h.hevc_headers(&[0, 0, 1, 64, 1, 8, 0, 0, 1, 66, 1, 9, 0, 0, 1, 68, 1, 10]);
    let p = h.hevc(&idr, 90)?.unwrap();
    assert!(p.keyframe);
    assert_eq!(
        units(&p.data).map(|n| n[0] >> 1).collect::<Vec<_>>(),
        [32, 33, 34, 19]
    );
    Ok(())
}
