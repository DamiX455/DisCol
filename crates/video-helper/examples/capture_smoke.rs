//! cargo run --release --manifest-path crates/video-helper/Cargo.toml --example capture_smoke
//! Captura la pantalla principal. El padre mide ambos procesos por separado.
#![deny(clippy::undocumented_unsafe_blocks)]
#[cfg_attr(
    test,
    expect(
        dead_code,
        reason = "Server::duplicate solo se usa en las pruebas de pipe de la biblioteca"
    )
)]
mod support;

use dl_video_helper::{Result, ipc};
use std::{
    env,
    fs::File,
    io::Read,
    os::windows::io::AsRawHandle,
    process::Command,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

fn count(mut server: File) -> Result<(u32, u32)> {
    let mut frames = 0;
    let mut keyframes = 0;
    let mut first = None;
    let mut last = None;
    let mut wire = Vec::new();
    loop {
        let mut prefix = [0; 4];
        server.read_exact(&mut prefix)?;
        let len = ipc::body_len(prefix)?;
        wire.resize(len + 4, 0);
        wire[..4].copy_from_slice(&prefix);
        server.read_exact(&mut wire[4..])?;
        let frame = ipc::Frame::decode(&wire)?;
        if frame.flags == ipc::END {
            return Err("captura finalizada antes de los tres segundos".into());
        }
        if last.is_some_and(|ts| frame.ts <= ts) {
            return Err("reloj no creciente".into());
        }
        last = Some(frame.ts);
        let start = first.get_or_insert_with(Instant::now);
        if start.elapsed() >= Duration::from_secs(3) {
            break;
        }
        frames += 1;
        if frame.flags & ipc::KEYFRAME != 0 {
            keyframes += 1;
        }
        if frames == 1 && keyframes != 1 {
            return Err("el primer fotograma no es IDR".into());
        }
    }
    Ok((frames, keyframes))
}

use windows::Win32::{
    Foundation::HANDLE,
    System::{
        ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
        Threading::GetCurrentProcess,
    },
};

fn memory(handle: HANDLE) -> Result<PROCESS_MEMORY_COUNTERS_EX> {
    let mut info = PROCESS_MEMORY_COUNTERS_EX::default();
    let size = size_of_val(&info) as u32;
    info.cb = size;
    // SAFETY: el proceso sigue abierto y EX comparte el prefijo del tipo base.
    unsafe { GetProcessMemoryInfo(handle, std::ptr::from_mut(&mut info).cast(), size)? };
    Ok(info)
}

fn main() -> Result<()> {
    // El hijo es este mismo ejemplo con los argumentos del auxiliar.
    if env::args_os().nth(1).is_some() {
        return dl_video_helper::run();
    }
    let server = support::Server::new()?;
    let mut cmd = Command::new(env::current_exe()?);
    let mut child = cmd
        .args([
            "--source",
            "screen",
            "--monitor-at",
            "0:0",
            "--parent-pid",
            &std::process::id().to_string(),
            "--pipe",
            &server.name,
            "--fps",
            "30",
            "--max-bitrate",
            "2500",
        ])
        .spawn()?;
    let result = (|| -> Result<()> {
        let pipe = server.accept(&mut child)?;
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let _ = tx.send(count(pipe));
        });
        let start = Instant::now();
        let mut peaks = [0usize; 5];
        // SAFETY: pseudohandle propio, válido mientras se mide el proceso.
        let parent = unsafe { GetCurrentProcess() };
        let (frames, keyframes) = loop {
            let helper = memory(HANDLE(child.as_raw_handle()))?;
            let example = memory(parent)?;
            let values = [
                helper.PeakWorkingSetSize,
                helper.PrivateUsage,
                helper.PeakPagefileUsage,
                example.WorkingSetSize + helper.WorkingSetSize,
                example.PrivateUsage + helper.PrivateUsage,
            ];
            for (peak, value) in peaks.iter_mut().zip(values) {
                *peak = (*peak).max(value);
            }
            match rx.recv_timeout(Duration::from_millis(10)) {
                Ok(result) => break result?,
                Err(mpsc::RecvTimeoutError::Timeout)
                    if start.elapsed() < Duration::from_secs(12) =>
                {
                    continue;
                }
                Err(e) => return Err(e.into()),
            }
        };
        let [ws, private, commit, total_ws, total_private] = peaks.map(|n| n as f64 / 1_048_576.);
        println!(
            "Auxiliar | pico working set {ws:.2} MiB | privada {private:.2} MiB | pico de compromiso {commit:.2} MiB"
        );
        println!(
            "Ejemplo + auxiliar | picos muestreados working set {total_ws:.2} MiB | privada {total_private:.2} MiB"
        );
        let elapsed = support::wait_exit(&mut child)?;
        println!(
            "3 s | {frames} fotogramas | {keyframes} keyframes | salida tras cierre del pipe en {elapsed:.1?}"
        );
        Ok(())
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}
