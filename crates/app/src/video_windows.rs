//! Ventanas que se pueden compartir, para el diálogo de «Compartir
//! pantalla». Solo lectura: se listan títulos y nombres de proceso, sin
//! abrir los procesos, sin mensajes y sin activar ninguna ventana.
//!
//! El nombre del ejecutable sale de una instantánea de procesos, no de un
//! handle: los juegos protegidos y su antitrampas no se tocan, y además
//! quedan fuera de la lista ([`excluded`]).

/// Una ventana normal: visible, sin minimizar y con título.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppWindow {
    pub label: String,
    pub exe: String,
    pub hwnd: isize,
    /// El dueño al listarla: Windows reutiliza los HWND, y el auxiliar
    /// comprueba que sigue siendo el mismo.
    pub pid: u32,
}

/// Como mucho estas líneas.
const MAX: usize = 40;
/// Título recortado a estos caracteres.
const MAX_TITLE: usize = 80;

/// Epic Games, Rocket League y EasyAntiCheat no se listan nunca.
pub fn excluded(exe: &str) -> bool {
    let name: String = exe
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    [
        "epic",
        "rocketleague",
        "easyanticheat",
        "startprotectedgame",
        "eosoverlay",
    ]
    .iter()
    .any(|bad| name.contains(bad))
}

/// «chrome · Título»: el proceso delante, porque el título se recorta.
pub fn window_label(exe: &str, title: &str) -> String {
    let name = exe
        .get(exe.len().saturating_sub(4)..)
        .filter(|ext| ext.eq_ignore_ascii_case(".exe"))
        .map_or(exe, |_| &exe[..exe.len() - 4]);
    let mut title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some((cut, _)) = title.char_indices().nth(MAX_TITLE) {
        title.truncate(cut);
        title.push('…');
    }
    format!("{name} · {title}")
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::collections::HashMap;
    use windows_sys::Win32::Foundation::{CloseHandle, HWND, INVALID_HANDLE_VALUE, LPARAM, RECT};
    use windows_sys::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GW_OWNER, GWL_EXSTYLE, GetWindow, GetWindowLongPtrW, GetWindowRect,
        GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible,
        WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    };

    /// Nombre del ejecutable de cada proceso, sin abrir ninguno.
    fn processes() -> HashMap<u32, String> {
        let mut out = HashMap::new();
        // SAFETY: instantánea de procesos; el handle se cierra abajo.
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snap == INVALID_HANDLE_VALUE {
            return out;
        }
        let mut e = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        // SAFETY: instantánea viva y entrada con su tamaño.
        let mut more = unsafe { Process32FirstW(snap, &mut e) } != 0;
        while more {
            let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
            out.insert(
                e.th32ProcessID,
                String::from_utf16_lossy(&e.szExeFile[..len]),
            );
            // SAFETY: los mismos que en la primera llamada.
            more = unsafe { Process32NextW(snap, &mut e) } != 0;
        }
        // SAFETY: handle propio, cerrado una sola vez.
        unsafe { CloseHandle(snap) };
        out
    }

    fn pid_of(hwnd: HWND) -> u32 {
        let mut pid = 0;
        // SAFETY: consulta de un HWND (vale 0 si ya no existe) y salida u32.
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        pid
    }

    /// Ventana principal de una app, como en Alt+Tab.
    fn normal(hwnd: HWND) -> bool {
        // SAFETY: consultas de solo lectura; con un HWND caducado devuelven 0.
        unsafe {
            if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
                return false;
            }
            let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            if style & (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE) != 0 {
                return false;
            }
            if !GetWindow(hwnd, GW_OWNER).is_null() && style & WS_EX_APPWINDOW == 0 {
                return false;
            }
            let mut cloaked = 0u32;
            let hr = DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED as u32,
                (&raw mut cloaked).cast(),
                size_of::<u32>() as u32,
            );
            if hr == 0 && cloaked != 0 {
                return false;
            }
            let mut r = RECT::default();
            GetWindowRect(hwnd, &mut r) != 0 && r.right - r.left >= 32 && r.bottom - r.top >= 32
        }
    }

    unsafe extern "system" fn each(hwnd: HWND, data: LPARAM) -> i32 {
        // SAFETY: `data` es el `Vec` de `windows`, vivo durante la
        // enumeración, que es síncrona y en este mismo hilo.
        unsafe { &mut *(data as *mut Vec<HWND>) }.push(hwnd);
        1
    }

    pub fn windows() -> Vec<AppWindow> {
        let mut all: Vec<HWND> = Vec::new();
        // SAFETY: el callback solo usa `all`, vivo hasta que vuelve.
        unsafe { EnumWindows(Some(each), &raw mut all as LPARAM) };
        let names = processes();
        let me = std::process::id();
        let mut out = Vec::new();
        for hwnd in all {
            let pid = pid_of(hwnd);
            // Primero el dueño: de las excluidas no se lee nada más. Sin
            // nombre no se sabe qué es, y tampoco se lista.
            let Some(exe) = names.get(&pid) else {
                continue;
            };
            if pid == me || excluded(exe) || !normal(hwnd) {
                continue;
            }
            let mut text = [0u16; 256];
            // SAFETY: búfer y longitud reales. De otro proceso devuelve el
            // título guardado por Windows, sin enviarle mensajes.
            let len = unsafe { GetWindowTextW(hwnd, text.as_mut_ptr(), text.len() as i32) };
            let title = String::from_utf16_lossy(&text[..len.max(0) as usize]);
            if title.trim().is_empty() {
                continue;
            }
            out.push(AppWindow {
                label: window_label(exe, &title),
                exe: exe.to_lowercase(),
                hwnd: hwnd as isize,
                pid,
            });
            if out.len() == MAX {
                break;
            }
        }
        out
    }

    /// Minimizada: Windows deja de dibujarla y la captura se congela.
    pub fn minimized(hwnd: isize, pid: u32) -> bool {
        let hwnd = hwnd as HWND;
        // SAFETY: consultas de solo lectura sobre un HWND que puede caducar.
        unsafe { IsWindow(hwnd) != 0 && pid_of(hwnd) == pid && IsIconic(hwnd) != 0 }
    }
}

#[cfg(windows)]
pub use win::{minimized, windows};

#[cfg(not(windows))]
pub fn windows() -> Vec<AppWindow> {
    Vec::new()
}

#[cfg(not(windows))]
pub fn minimized(_: isize, _: u32) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protected_games_are_never_listed() {
        for exe in [
            "EpicGamesLauncher.exe",
            "EpicWebHelper.exe",
            "RocketLeague.exe",
            "EasyAntiCheat_EOS.exe",
            "EasyAntiCheat.exe",
            "start_protected_game.exe",
            "EOSOverlayRenderer-Win64-Shipping.exe",
        ] {
            assert!(excluded(exe), "{exe}");
        }
        for exe in ["chrome.exe", "Code.exe", "explorer.exe", "Notepad.exe"] {
            assert!(!excluded(exe), "{exe}");
        }
    }

    #[test]
    fn labels_are_one_short_line() {
        assert_eq!(window_label("Code.exe", "a\n b"), "Code · a b");
        assert_eq!(window_label("raro", "x"), "raro · x");
        assert_eq!(window_label("ñé", "x"), "ñé · x");
        let long = window_label("a.EXE", &"ñ".repeat(200));
        assert_eq!(long.chars().count(), 4 + MAX_TITLE + 1);
        assert!(long.ends_with('…'));
    }

    #[cfg(windows)]
    #[test]
    fn real_list_leaves_out_this_process() {
        let all = windows();
        assert!(all.len() <= MAX);
        assert!(all.iter().all(|w| w.pid != std::process::id()));
        assert!(!minimized(0, 0));
    }
}
