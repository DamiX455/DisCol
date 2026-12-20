//! MediaPlayer usa Media Foundation y la salida de audio del sistema.
//! Solo este proceso crea superficies D3D. El padre recibe RGB ya escalado.
mod http;
use crate::{Result, capture, pipe::Pipe, play_wire::*, wgc::Gpu};
use std::{
    os::windows::io::OwnedHandle,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use windows::{
    Foundation::{TimeSpan, TypedEventHandler},
    Graphics::DirectX::Direct3D11::IDirect3DSurface,
    Media::{Core::MediaSource, Playback::MediaPlayer},
    Win32::{
        Graphics::{
            Direct3D11::*,
            Dxgi::{Common::*, IDXGISurface},
        },
        System::WinRT::{
            Direct3D11::CreateDirect3D11SurfaceFromDXGISurface, RO_INIT_MULTITHREADED, RoInitialize,
        },
    },
    core::Interface,
};

struct Target {
    size: (u32, u32),
    surface: IDirect3DSurface,
    texture: ID3D11Texture2D,
    cpu: ID3D11Texture2D,
}
impl Target {
    fn new(gpu: &Gpu, size: (u32, u32)) -> Result<Self> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: size.0,
            Height: size.1,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            ..Default::default()
        };
        let mut texture = None;
        // SAFETY: descriptor acotado y salida COM inicializada.
        unsafe {
            gpu.device
                .CreateTexture2D(&desc, None, Some(&mut texture))?
        };
        let texture = texture.ok_or("sin textura")?;
        let dxgi: IDXGISurface = texture.cast()?;
        // SAFETY: la textura vive tanto como la superficie WinRT.
        let surface = unsafe { CreateDirect3D11SurfaceFromDXGISurface(&dxgi)? }.cast()?;
        let cpu = capture::staging(gpu, &texture, size)?;
        Ok(Self {
            size,
            surface,
            texture,
            cpu,
        })
    }
    fn copy(&self, player: &MediaPlayer, gpu: &Gpu, out: &mut [u8]) -> Result<()> {
        player.CopyFrameToVideoSurface(&self.surface)?;
        // SAFETY: texturas del mismo dispositivo, dimensiones y formato.
        unsafe { gpu.context.CopyResource(&self.cpu, &self.texture) };
        capture::read(gpu, &self.cpu, self.size.1, |bytes, pitch| {
            for (dst, src) in out
                .chunks_exact_mut(self.size.0 as usize * 3)
                .zip(bytes.chunks_exact(pitch))
            {
                for (rgb, bgra) in dst
                    .as_chunks_mut::<3>()
                    .0
                    .iter_mut()
                    .zip(src.as_chunks::<4>().0)
                {
                    rgb.copy_from_slice(&[bgra[2], bgra[1], bgra[0]]);
                }
            }
            Ok(())
        })
    }
}
pub fn run(pipe: Pipe, parent: OwnedHandle) -> Result<()> {
    let mut key = [0; 16];
    pipe.read_exact(&parent, &mut key);
    let mut planes = Planes::open(u128::from_le_bytes(key), false)?;
    let mut len = [0; 2];
    pipe.read_exact(&parent, &mut len);
    let n = u16::from_le_bytes(len) as usize;
    if n > MAX_URL {
        return Err("url larga".into());
    }
    let mut bytes = vec![0; n];
    pipe.read_exact(&parent, &mut bytes);
    let url = std::str::from_utf8(&bytes)?;
    if !valid_url(url) {
        return Err("url inválida".into());
    }
    // SAFETY: hilo principal del proceso dedicado, sin apartamento previo.
    unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
    let (stream, mime) = http::open(url)?;
    let source = MediaSource::CreateFromStream(&stream, &mime)?;
    let gpu = Gpu::new()?;
    let player = MediaPlayer::new()?;
    // Sin panel multimedia de Windows ni teclas de reproducción.
    player.CommandManager()?.SetIsEnabled(false)?;
    player.SetAutoPlay(false)?;
    player.SetIsVideoFrameServerEnabled(true)?;
    let failed = Arc::new(AtomicBool::new(false));
    let ended = Arc::new(AtomicBool::new(false));
    let ready = Arc::new(AtomicBool::new(false));
    let event = failed.clone();
    player.MediaFailed(&TypedEventHandler::new(move |_, _| {
        event.store(true, Ordering::Release);
        Ok(())
    }))?;
    let event = ended.clone();
    player.MediaEnded(&TypedEventHandler::new(move |_, _| {
        event.store(true, Ordering::Release);
        Ok(())
    }))?;
    let event = ready.clone();
    player.VideoFrameAvailable(&TypedEventHandler::new(move |_, _| {
        event.store(true, Ordering::Release);
        Ok(())
    }))?;
    player.SetSource(&source)?;
    let session = player.PlaybackSession()?;
    let mut last = None;
    let mut slot = 0;
    let mut target: Option<Target> = None;
    let start = Instant::now();
    loop {
        let mut request = [0; 16];
        pipe.read_exact(&parent, &mut request);
        let [flags, volume, seek, bounds] = unpack(request);
        if failed.load(Ordering::Acquire)
            || (target.is_none() && start.elapsed() > Duration::from_secs(18))
        {
            return Err("sin vídeo".into());
        }
        if ended.load(Ordering::Acquire) {
            pipe.send(&pack([END, 0, 0, 0]))?;
            return Ok(());
        }
        if last != Some((flags, volume)) {
            let gif = flags & 2 != 0;
            player.SetIsLoopingEnabled(gif)?;
            player.SetIsMuted(gif || volume == 0)?;
            player.SetVolume(f64::from(volume.min(100)) / 100.)?;
            if flags & 1 != 0 {
                player.Pause()?
            } else {
                player.Play()?
            }
            last = Some((flags, volume));
        }
        if seek != END {
            session.SetPosition(TimeSpan {
                Duration: i64::from(seek) * 10_000,
            })?;
        }
        let ms = |t: TimeSpan| (t.Duration / 10_000).clamp(0, i64::from(END - 1)) as u32;
        let mut reply = [
            0,
            0,
            ms(session.Position()?),
            ms(session.NaturalDuration()?),
        ];
        let (w, h) = (session.NaturalVideoWidth()?, session.NaturalVideoHeight()?);
        if w > 0 && h > 0 && ready.swap(false, Ordering::Acquire) {
            let max = (
                (bounds >> 16).clamp(1, 1280),
                (bounds & 65535).clamp(1, 720),
            );
            let k = (max.0 as f64 / w as f64).min(max.1 as f64 / h as f64);
            let size = (
                ((w as f64 * k).round() as u32).clamp(1, max.0),
                ((h as f64 * k).round() as u32).clamp(1, max.1),
            );
            if target.as_ref().is_none_or(|t| t.size != size) {
                target = Some(Target::new(&gpu, size)?);
            }
            let out = planes.pixels(slot, (size.0 * size.1 * 3) as usize);
            target
                .as_ref()
                .ok_or("sin superficie")?
                .copy(&player, &gpu, out)?;
            reply[0] = (size.0 << 16) | size.1;
            reply[1] = slot as u32;
            slot ^= 1;
        }
        pipe.send(&pack(reply))?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "Necesita Windows con D3D11 y DISCOL_TEST_MP4 apuntando a un MP4 de prueba"]
    fn play_local_mp4() -> Result<()> {
        use std::io::{BufRead, BufReader, Read, Write};
        fn private() -> usize {
            use windows::Win32::System::{
                ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
                Threading::GetCurrentProcess,
            };
            let mut info = PROCESS_MEMORY_COUNTERS_EX::default();
            // SAFETY: solo nuestro proceso y un contador con el tamaño indicado.
            unsafe {
                K32GetProcessMemoryInfo(
                    GetCurrentProcess(),
                    (&raw mut info).cast(),
                    size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
                )
                .unwrap();
            }
            info.PrivateUsage
        }
        let base = private();
        let bytes = std::fs::read(std::env::var("DISCOL_TEST_MP4")?)?;
        let server = std::net::TcpListener::bind("127.0.0.1:0")?;
        let url = format!("http://{}/clip.mp4", server.local_addr()?);
        std::thread::spawn(move || {
            for socket in server.incoming().flatten() {
                let mut s = BufReader::new(socket);
                let mut start = 0;
                for line in s.by_ref().lines().map_while(std::result::Result::ok) {
                    if line.is_empty() {
                        break;
                    }
                    let line = line.to_ascii_lowercase();
                    assert!(!line.starts_with("cookie:") && !line.starts_with("authorization:"));
                    if let Some(v) = line.strip_prefix("range: bytes=") {
                        start = v.split('-').next().unwrap().parse::<usize>().unwrap();
                    }
                }
                let end = (start + 256 * 1024).min(bytes.len());
                let _ = write!(
                    s.get_mut(),
                    "HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nConnection: close\r\n\r\n",
                    end - start,
                    start,
                    end - 1,
                    bytes.len()
                );
                let _ = s.get_mut().write_all(&bytes[start..end]);
            }
        });
        // SAFETY: hilo dedicado de prueba, inicialización MTA.
        unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
        let (stream, mime) = http::open(&url)?;
        let source = MediaSource::CreateFromStream(&stream, &mime)?;
        let gpu = Gpu::new()?;
        let target = Target::new(&gpu, (400, 300))?;
        let player = MediaPlayer::new()?;
        player.SetIsMuted(true)?;
        player.SetIsVideoFrameServerEnabled(true)?;
        let (tx, rx) = std::sync::mpsc::channel();
        player.VideoFrameAvailable(&TypedEventHandler::new(move |_, _| {
            let _ = tx.send(());
            Ok(())
        }))?;
        player.SetSource(&source)?;
        player.Play()?;
        rx.recv_timeout(Duration::from_secs(10))?;
        let mut out = vec![0; 400 * 300 * 3];
        target.copy(&player, &gpu, &mut out)?;
        assert!(out.iter().any(|&v| v > 10));
        player.Pause()?;
        player.PlaybackSession()?.SetPosition(TimeSpan {
            Duration: 5_000_000,
        })?;
        player.SetVolume(0.2)?;
        player.Play()?;
        println!("ayudante, privados antes {base}, con vídeo {}", private());
        player.Close()?;
        Ok(())
    }
}
