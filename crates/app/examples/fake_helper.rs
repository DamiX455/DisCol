//! Extremo cliente para las pruebas de ShareManager. No abre cámara ni selector.
//! El modo `fixture` (app_mock y pruebas de emisión) envía en bucle un vídeo
//! H.264 de 720p30 grabado, como si fuera la pantalla o la cámara.
#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
pub use client::main;

mod client {
    #![cfg(windows)]

    use std::{
        env,
        fs::{File, OpenOptions},
        io::{Read, Write},
        os::windows::io::AsRawHandle,
        process, thread,
        time::Duration,
    };
    use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;

    fn frame(pipe: &mut File, ts: u32) {
        pipe.write_all(&[11, 0, 0, 0, 1]).unwrap();
        pipe.write_all(&ts.to_le_bytes()).unwrap();
        pipe.write_all(&[0, 0, 0, 1, 0x65, 0xb8]).unwrap();
    }

    fn end(pipe: &mut File) {
        pipe.write_all(&[5, 0, 0, 0, 2, 0, 0, 0, 0]).unwrap();
    }

    const FIXTURE: &[u8] = include_bytes!("../../../spikes/video/fixtures/cb-720p30-1s.h264");

    /// Las 30 unidades de acceso del fixture: en este flujo x264 los P
    /// empiezan por 00 00 00 01 41 y el IDR lleva SPS, PPS y SEI delante.
    fn access_units() -> Vec<&'static [u8]> {
        let mut starts = vec![0];
        starts.extend(
            FIXTURE
                .windows(5)
                .enumerate()
                .filter_map(|(i, w)| (w == [0, 0, 0, 1, 0x41]).then_some(i)),
        );
        starts.push(FIXTURE.len());
        starts.windows(2).map(|p| &FIXTURE[p[0]..p[1]]).collect()
    }

    /// 30 fps en bucle hasta Stop o el cierre del pipe. Una petición de
    /// keyframe vuelve al IDR; la pausa deja de enviar. Un pipe síncrono no
    /// admite leer y escribir a la vez: las órdenes se miran con
    /// PeekNamedPipe entre tramas. La orden 4 (otra fuente) responde que
    /// sí, salvo con una pantalla en x negativa; la 5 añade un tono de
    /// 440 Hz y la 6 lo quita.
    fn fixture(mut pipe: File, camera: bool) {
        use windows_sys::Win32::System::Pipes::PeekNamedPipe;
        let units = access_units();
        let start = std::time::Instant::now();
        let (mut n, mut at, mut paused) = (0u32, 0, false);
        let mut tone = None;
        let note = |pipe: &mut File, id| pipe.write_all(&[6, 0, 0, 0, 8, 0, 0, 0, 0, id]);
        loop {
            let mut avail = 0u32;
            // SAFETY: el pipe sigue abierto; solo se pide el número de bytes.
            let ok = unsafe {
                PeekNamedPipe(
                    pipe.as_raw_handle(),
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null_mut(),
                    &mut avail,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                return;
            }
            while avail > 0 {
                avail -= 1;
                let mut cmd = [0];
                if pipe.read_exact(&mut cmd).is_err() {
                    return;
                }
                match cmd[0] {
                    1 => at = 0,
                    3 => paused = !paused,
                    4 => {
                        let mut order = [0; 33];
                        if pipe.read_exact(&mut order).is_err() {
                            return;
                        }
                        avail = avail.saturating_sub(33);
                        let x = i64::from_le_bytes(order[1..9].try_into().unwrap());
                        let refused = order[0] & 1 == 0 && x < 0;
                        if note(&mut pipe, if refused { 2 } else { 1 }).is_err() {
                            return;
                        }
                    }
                    5 => tone = Some(n * 5 / 3),
                    6 => tone = None,
                    8..=10 => {}
                    _ => return,
                }
            }
            if !paused {
                let unit = units[at];
                let mut wire = Vec::with_capacity(9 + unit.len());
                wire.extend_from_slice(&(5 + unit.len() as u32).to_le_bytes());
                wire.push(u8::from(at == 0));
                wire.extend_from_slice(&n.wrapping_mul(3000).to_le_bytes());
                wire.extend_from_slice(unit);
                if pipe.write_all(&wire).is_err() {
                    return;
                }
                at = (at + 1) % units.len();
            }
            // La vista previa de la cámara: un degradado que se mueve.
            if camera && n.is_multiple_of(3) {
                let (w, h) = (320u32, 180u32);
                let len = w * h * 3;
                let mut wire = Vec::with_capacity(9 + len as usize);
                wire.extend_from_slice(&(5 + len).to_le_bytes());
                wire.extend_from_slice(&[16, 0, 0, 0, 0]);
                for i in 0..w * h {
                    let (x, y) = (i % w, i / w);
                    wire.extend_from_slice(&[
                        ((x + n * 4) % w * 200 / w) as u8,
                        (y * 160 / h) as u8 + 40,
                        150,
                    ]);
                }
                if pipe.write_all(&wire).is_err() {
                    return;
                }
            }
            // 50 tramas de audio por segundo entre las 30 de vídeo.
            while let Some(at) = tone
                && at * 3 <= n * 5
            {
                let mut wire = Vec::with_capacity(9 + 3840);
                wire.extend_from_slice(&(5 + 3840u32).to_le_bytes());
                wire.push(4);
                wire.extend_from_slice(&(at * 960).to_le_bytes());
                for i in at * 960..(at + 1) * 960 {
                    let phase = f64::from(i) * 440. / 48_000. * std::f64::consts::TAU;
                    let sample = ((phase.sin() * 9000.) as i16).to_le_bytes();
                    wire.extend_from_slice(&sample);
                    wire.extend_from_slice(&sample);
                }
                if pipe.write_all(&wire).is_err() {
                    return;
                }
                tone = Some(at + 1);
            }
            n += 1;
            let due = start + Duration::from_millis(u64::from(n) * 1000 / 30);
            thread::sleep(due.saturating_duration_since(std::time::Instant::now()));
        }
    }

    pub fn main() {
        let mode = env::var("DL_FAKE_HELPER").expect("solo para pruebas de share");
        let mut args = env::args().skip(1);
        if cfg!(test) {
            // El arnés de pruebas pasa los argumentos propios detrás de "--".
            assert!(args.any(|arg| arg == "--"));
        }
        let mut arg = |flag| {
            assert_eq!(args.next().as_deref(), Some(flag));
            args.next().unwrap()
        };
        let name = arg("--pipe");
        let pid = arg("--parent-pid").parse::<u32>().unwrap();
        let (source, kbps, fps) = (arg("--source"), arg("--max-bitrate"), arg("--fps"));
        if mode != "fixture" {
            assert_eq!(source, "window");
            assert_eq!(kbps, "1250");
            assert_eq!(fps, "24");
        }
        assert!(args.next().is_none());
        if mode == "early" {
            process::exit(4);
        }
        if mode == "wrong-pid" {
            // El auxiliar legítimo espera mientras otro proceso abre el pipe primero.
            let status = process::Command::new(env::current_exe().unwrap())
                .args(env::args_os().skip(1))
                .env("DL_FAKE_HELPER", "stranger")
                .status()
                .unwrap();
            assert!(status.success());
            process::exit(41);
        }
        let mut pipe = OpenOptions::new()
            .read(true)
            .write(true)
            .open(format!(r"\\.\pipe\{name}"))
            .unwrap();
        let mut server = 0;
        assert_ne!(
            // SAFETY: el pipe sigue abierto y server es un u32 de salida.
            unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut server) },
            0
        );
        assert_eq!(pid, server);
        match mode.as_str() {
            "cancel" => process::exit(6),
            "stranger" => {
                // Un cliente sin autenticar no debe recibir ni siquiera Stop.
                assert!(!matches!(pipe.read(&mut [0]), Ok(1)));
            }
            "cwd" => {
                assert_eq!(
                    env::current_dir().unwrap().canonicalize().unwrap(),
                    env::current_exe()
                        .unwrap()
                        .parent()
                        .unwrap()
                        .canonicalize()
                        .unwrap()
                );
                end(&mut pipe);
            }
            "idle" => {
                frame(&mut pipe, 1);
                let mut cmd = [0];
                pipe.read_exact(&mut cmd).unwrap();
                assert_eq!(cmd, [2]);
                // Salir solo cuando el servidor desconecte también el pipe.
                assert!(!matches!(pipe.read(&mut cmd), Ok(1)));
            }
            "end-hang" | "invalid-hang" => {
                if mode == "end-hang" {
                    end(&mut pipe);
                } else {
                    pipe.write_all(&0u32.to_le_bytes()).unwrap();
                }
                thread::sleep(Duration::from_secs(10));
            }
            "hang" => {
                frame(&mut pipe, process::id());
                thread::sleep(Duration::from_secs(10));
            }
            "flood" => {
                for ts in 0..6 {
                    frame(&mut pipe, ts);
                }
                let mut cmd = [0];
                pipe.read_exact(&mut cmd).unwrap();
                assert_eq!(cmd, [1]);
                end(&mut pipe);
            }
            "crash" => {
                frame(&mut pipe, 90_000);
                let mut cmd = [0];
                pipe.read_exact(&mut cmd).unwrap();
                assert_eq!(cmd, [1]);
                pipe.write_all(&[11, 0]).unwrap();
                process::exit(42);
            }
            "fixture" => fixture(pipe, source == "camera"),
            "commands" => loop {
                let mut cmd = [0];
                pipe.read_exact(&mut cmd).unwrap();
                match cmd[0] {
                    1 | 3 => frame(&mut pipe, cmd[0].into()),
                    2 => break,
                    _ => process::exit(2),
                }
            },
            _ => panic!("modo desconocido"),
        }
    }
}
