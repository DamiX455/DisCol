//! Solo se cambia el bit de silencio de las sesiones de Spotify que estaban audibles.
use super::{Command, Sender};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use windows::Win32::{Media::Audio::*, System::Com::*};
use windows::core::Interface;

fn spotify_pids() -> Vec<u32> {
    use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
    let mut ids = Vec::new();
    // SAFETY: solo leemos la instantánea, sin abrir ningún proceso.
    unsafe {
        let h = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if h == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE || h.is_null() {
            return ids;
        }
        let h = OwnedHandle::from_raw_handle(h);
        let mut e = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = Process32FirstW(h.as_raw_handle(), &mut e) != 0;
        while more {
            let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
            let exe = String::from_utf16_lossy(&e.szExeFile[..n]);
            let lower = exe.to_ascii_lowercase();
            if lower.starts_with("rocketleague") || lower.starts_with("easyanticheat") {
                return vec![];
            }
            if exe.eq_ignore_ascii_case("Spotify.exe") && !crate::extras::never(&exe) {
                ids.push(e.th32ProcessID);
            }
            more = Process32NextW(h.as_raw_handle(), &mut e) != 0;
        }
    }
    ids
}
fn marker() -> Option<std::path::PathBuf> {
    Some(super::dir().ok()?.with_file_name("spotify-muted.txt"))
}
fn session_key(id: &str) -> String {
    let hash = ring::digest::digest(&ring::digest::SHA256, id.as_bytes());
    hash.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}
fn read_marker(path: &std::path::Path) -> std::io::Result<String> {
    use std::io::Read;
    let mut data = String::new();
    std::fs::File::open(path)?
        .take(4097)
        .read_to_string(&mut data)?;
    if data.len() > 4096 {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    Ok(data)
}
fn record(path: &std::path::Path, key: &str, on: bool) -> std::io::Result<()> {
    let mut data = match read_marker(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    if on {
        if data.lines().any(|s| s == key) {
            return Ok(());
        }
        if data.len() + key.len() + 1 > 4096 {
            return Err(std::io::Error::other("spotify"));
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        data.push_str(key);
        data.push('\n');
    } else {
        data = data
            .lines()
            .filter(|s| *s != key)
            .map(|s| format!("{s}\n"))
            .collect();
        if data.is_empty() {
            return std::fs::remove_file(path);
        }
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, data)?;
    std::fs::rename(tmp, path)
}
#[test]
fn independent_mute_records() {
    let p = std::env::temp_dir().join(format!("discol-mute-{}.txt", std::process::id()));
    record(&p, "a", true).unwrap();
    record(&p, "b", true).unwrap();
    record(&p, "a", false).unwrap();
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "b\n");
    record(&p, "b", false).unwrap();
    assert!(!p.exists());
}
pub fn recover() {
    static RECOVERING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    use std::sync::atomic::Ordering;
    if marker().is_some_and(|p| p.is_file()) && !RECOVERING.swap(true, Ordering::AcqRel) {
        // El hilo de UI puede estar en STA. Enumerar en un MTA propio.
        if let Ok(worker) = std::thread::Builder::new().spawn(|| Silence::default().scan(true)) {
            let _ = worker.join();
        }
        RECOVERING.store(false, Ordering::Release);
    }
}
#[derive(Default)]
pub struct Silence {
    held: Vec<(String, ISimpleAudioVolume)>,
    com: bool,
}
impl Silence {
    pub fn set(&mut self, ad: bool) {
        // SAFETY: este objeto nunca sale del hilo MTA de DiscolFy. Se conserva el control
        // concreto hasta restaurar, sin buscar otra vez por PID.
        unsafe {
            if !ad {
                self.held.retain(|(key, v)| {
                    if v.SetMute(false, std::ptr::null()).is_err() {
                        return true;
                    }
                    if let Some(path) = marker() {
                        let _ = record(&path, key, false);
                    }
                    false
                });
                return;
            }
            if !self.held.is_empty() {
                return;
            }
        }
        self.scan(false)
    }
    fn scan(&mut self, restore: bool) {
        let Some(path) = marker() else {
            return;
        };
        // SAFETY: los controles y COM pertenecen al hilo que enumera.
        unsafe {
            let ids = spotify_pids();
            if ids.is_empty() {
                return;
            }
            if !self.com {
                self.com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
                if !self.com {
                    return;
                }
            }
            let Ok(devices): windows::core::Result<IMMDeviceEnumerator> =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            else {
                return;
            };
            let Ok(list) = devices.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) else {
                return;
            };
            for d in 0..list.GetCount().unwrap_or_default() {
                let Ok(sessions) = list
                    .Item(d)
                    .and_then(|d| d.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None))
                    .and_then(|m| m.GetSessionEnumerator())
                else {
                    continue;
                };
                for i in 0..sessions.GetCount().unwrap_or_default() {
                    if let Ok(c) = sessions
                        .GetSession(i)
                        .and_then(|s| s.cast::<IAudioSessionControl2>())
                        && ids.contains(&c.GetProcessId().unwrap_or(0))
                        && let Ok(v) = c.cast::<ISimpleAudioVolume>()
                        && let Ok(id) = c.GetSessionIdentifier()
                    {
                        let name = id.to_string();
                        CoTaskMemFree(Some(id.0 as _));
                        let Ok(name) = name else {
                            continue;
                        };
                        if name.is_empty() {
                            continue;
                        }
                        let key = session_key(&name);
                        if restore {
                            if read_marker(&path).is_ok_and(|s| s.lines().any(|l| l == key))
                                && v.SetMute(false, std::ptr::null()).is_ok()
                            {
                                let _ = record(&path, &key, false);
                            }
                        } else if v.GetMute().is_ok_and(|m| !m.as_bool())
                            && record(&path, &key, true).is_ok()
                        {
                            if v.SetMute(true, std::ptr::null()).is_ok() {
                                self.held.push((key, v));
                            } else {
                                let _ = record(&path, &key, false);
                            }
                        }
                    }
                }
            }
        }
    }
}
impl Drop for Silence {
    fn drop(&mut self) {
        self.set(false);
        if self.com {
            unsafe { CoUninitialize() }
        }
    }
}

pub struct Keys(u32);
impl Drop for Keys {
    fn drop(&mut self) {
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        unsafe {
            PostThreadMessageW(self.0, WM_QUIT, 0, 0);
        }
    }
}
impl Keys {
    pub fn start(send: Sender) -> Option<Self> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("DiscolFy teclas".into())
            .stack_size(128 * 1024)
            .spawn(move || {
                use windows_sys::Win32::UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*};
                let keys = [
                    (VK_MEDIA_PLAY_PAUSE, "toggle"),
                    (VK_MEDIA_NEXT_TRACK, "next"),
                    (VK_MEDIA_PREV_TRACK, "prev"),
                ];
                // SAFETY: el registro pertenece a la cola de mensajes de este hilo.
                unsafe {
                    let mut msg = MSG::default();
                    PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);
                    let mut count = 0;
                    for (vk, _) in keys {
                        if RegisterHotKey(std::ptr::null_mut(), count, MOD_NOREPEAT, vk as u32) == 0
                        {
                            break;
                        }
                        count += 1;
                    }
                    if count == 3
                        && tx
                            .send(windows_sys::Win32::System::Threading::GetCurrentThreadId())
                            .is_ok()
                    {
                        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                            if msg.message == WM_HOTKEY
                                && let Some((_, name)) = keys.get(msg.wParam)
                            {
                                let _ = send.try_send(Command::new(name));
                            }
                        }
                    }
                    for i in 0..count {
                        UnregisterHotKey(std::ptr::null_mut(), i);
                    }
                }
            })
            .ok()?;
        rx.recv().ok().map(Self)
    }
}
