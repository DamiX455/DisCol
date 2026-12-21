use super::*;
#[cfg(feature = "openh264")]
use crate::{ipc, stream};

fn test_desktop() -> (Desktop, std::sync::mpsc::Receiver<Event>) {
    let (tx, rx) = std::sync::mpsc::channel();
    let desktop = Desktop::from_feed(Feed {
        tx,
        latest: Latest::default(),
        fps: 30,
        max: crate::scale::DEFAULT_MAX,
        control: Arc::default(),
    });
    (desktop, rx)
}

fn failing_processor(_: &mut Desktop, _: (u32, u32)) -> Result<Option<Arc<Surface>>> {
    Err("ID3D11VideoDevice no disponible".into())
}

#[test]
fn resize_debounced() {
    let (first, a, b) = ((640, 360), (642, 360), (644, 360));
    let mut resize = Resize::default();
    let t = Instant::now();
    let at = |ms| t + Duration::from_millis(ms);
    assert_eq!(resize.select(first, t), first);
    assert_eq!(resize.select(a, t), first);
    assert_eq!(resize.select(b, at(280)), first);
    assert_eq!(resize.select(b, at(579)), first);
    assert_eq!(resize.select(b, at(580)), b);
    assert_eq!(resize.select(first, at(600)), b);
    assert_eq!(resize.select(b, at(700)), b);
    assert_eq!(resize.select(first, at(910)), b);
}

#[test]
fn resize_reuses_gpu_pool() -> Result<()> {
    use windows::Win32::Graphics::{Direct3D11::*, Dxgi::Common::*};
    let _media = mf::Media::start()?;
    let Ok(crate::wgc::Gpu { device, context }) = crate::wgc::Gpu::new() else {
        return Ok(());
    };
    let (mut desktop, _rx) = test_desktop();
    let start = Instant::now();
    let mut first = None;
    let mut nv12 = Vec::new();
    for (ms, w) in [
        (0, 640),
        (60, 960),
        (90, 640),
        (120, 384),
        (419, 384),
        (420, 384),
    ] {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: 360,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            ..Default::default()
        };
        let mut pixels = vec![0; w as usize * 360 * 4];
        for row in pixels.chunks_exact_mut(w as usize * 4) {
            row[w as usize * 2..].fill(255);
        }
        let data = D3D11_SUBRESOURCE_DATA {
            pSysMem: pixels.as_ptr().cast(),
            SysMemPitch: w * 4,
            ..Default::default()
        };
        let mut texture = None;
        // SAFETY: un solo mip con 360 filas BGRA de w * 4 bytes disponibles.
        unsafe { device.CreateTexture2D(&desc, Some(&data), Some(&mut texture))? };
        let texture = texture.ok_or("sin textura BGRA")?;
        let input = (w, 360);
        desktop.process(
            input,
            start + Duration::from_millis(ms),
            |desktop, active| {
                desktop
                    .processor(&device, &context, active)?
                    .convert(&texture, input)
            },
            |desktop, output| {
                Ok(convert_bgra(
                    &pixels,
                    w,
                    360,
                    w * 4,
                    output,
                    &mut desktop.data,
                )?)
            },
        )?;
        let mut image = Image::default();
        desktop.feed.latest.update(&mut image)?;
        let width = if ms < 420 { 640 } else { 384 };
        assert_eq!((image.width, image.height), (width, 360));
        if first.is_some() && ms < 420 {
            assert_eq!(desktop.processor.as_ref().unwrap().input, (640, 360));
        }
        if let Some(native) = image.native {
            native.download(&mut nv12)?;
            // Retener la primera superficie obliga a tomar una segunda del mismo pool.
            let pool = desktop.processor.as_ref().unwrap().allocated_surfaces();
            assert_eq!(pool, if ms == 0 || ms == 420 { 1 } else { 2 });
            first.get_or_insert(native);
        } else {
            nv12 = image.data;
        }
        // La frontera debe seguir en la mitad de la fila, sin recortes.
        assert!(nv12[width / 2 - 8] < 50 && nv12[width / 2 + 8] > 200);
    }
    Ok(())
}

fn gray_frame(desktop: &mut Desktop, width: u32, gray: u8, now: Instant) -> Result<()> {
    let height = 360;
    let bgra = vec![gray; (width * height * 4) as usize];
    desktop.process(
        (width, height),
        now,
        failing_processor,
        |desktop, output| {
            Ok(convert_bgra(
                &bgra,
                width,
                height,
                width * 4,
                output,
                &mut desktop.data,
            )?)
        },
    )
}

#[test]
fn gpu_convert_failure_keeps_hw_encoder() -> Result<()> {
    let _media = mf::Media::start()?;
    let (mut desktop, _rx) = test_desktop();
    gray_frame(&mut desktop, 640, 64, Instant::now())?;
    let mut image = Image::default();
    desktop.feed.latest.update(&mut image)?;
    assert!(image.native.is_none());
    assert_eq!(image.data.len(), 640 * 360 * 3 / 2);
    let config = Config {
        text: false,
        codec: 0,
        width: 640,
        height: 360,
        fps: 30,
        bitrate: 900_000,
    };
    let available = mf::Mft::hardware(config, None).is_ok();
    let mut encoder = crate::start_encoder(config, &image)?;
    let mut packets = Vec::new();
    for ts in [0, 3000, 6000] {
        packets.extend(encoder.push(&mut image, ts, false, &desktop.feed.control)?);
    }
    packets.extend(encoder.finish()?);
    assert_eq!(packets.len(), 3);
    assert!(packets[0].keyframe);
    if available {
        assert!(
            encoder.uses_hardware(),
            "la conversión en CPU descartó un MFT disponible"
        );
    }
    Ok(())
}

#[cfg(feature = "openh264")]
#[test]
fn resize_keeps_emitting() -> Result<()> {
    use openh264::formats::YUVSource;
    let _media = mf::Media::start()?;
    let (mut desktop, rx) = test_desktop();
    let opts = crate::Options::parse(
        [
            "--pipe",
            "a",
            "--source",
            "window",
            "--parent-pid",
            "1",
            "--window-id",
            "1:1",
        ]
        .into_iter()
        .map(std::ffi::OsString::from),
    )?;
    let start = Instant::now();
    let latest = desktop.feed.latest.clone();
    let control = desktop.feed.control.clone();
    let mut decoder = openh264::decoder::Decoder::new()?;
    let mut frames = Vec::new();
    let mut inputs = [
        (0, 640, 20),
        (50, 672, 70),
        (300, 736, 120),
        (599, 736, 170),
        (600, 736, 220),
    ]
    .into_iter();
    let mut publish = || -> Result<()> {
        if let Some((ms, width, gray)) = inputs.next() {
            gray_frame(&mut desktop, width, gray, start + Duration::from_millis(ms))
        } else {
            desktop.feed.tx.send(Event::Closed)?;
            Ok(())
        }
    };
    publish()?;
    stream(&opts, &control, rx, latest, |wire| {
        let frame = ipc::Frame::decode(&wire)?;
        if frame.flags == ipc::END {
            return Ok(());
        }
        let decoded = decoder.decode(frame.data)?.ok_or("sin imagen")?;
        let y = decoded.y()[0];
        // Un MFT asíncrono puede repetir la imagen anterior antes de entregar la nueva.
        if frames
            .last()
            .is_none_or(|&(_, last, _)| y.abs_diff(last) > 10)
        {
            frames.push((decoded.dimensions(), y, frame.flags));
            publish()?;
        }
        assert!(frame.ts < 180_000, "imagen congelada");
        Ok(())
    })?;
    assert_eq!(frames.len(), 5, "{frames:?}");
    for (i, &(size, y, flags)) in frames.iter().enumerate() {
        assert_eq!(size, if i < 4 { (640, 360) } else { (736, 360) });
        assert!(y.abs_diff([33, 76, 119, 162, 205][i]) < 5);
        assert_eq!(flags, if i == 0 || i == 4 { ipc::KEYFRAME } else { 0 });
    }
    Ok(())
}
