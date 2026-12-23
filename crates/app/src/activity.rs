//! Actividad propia: el juego en marcha (por nombre de proceso) y lo que
//! suena en LilyMusic. Apagado por defecto; con los dos interruptores
//! apagados el bucle duerme y no tiene nada reservado.
//!
//! Juego: una instantánea Toolhelp cada [`EVERY`], que solo da nombres. No
//! se abre, lee ni toca ningún proceso.

use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use dl_core::activity as core;
use serde_json::Value;
use tokio::sync::Notify;

use crate::extras::{self, Game};

/// Entre comprobaciones (mínimo pedido: 15 s).
const EVERY: Duration = Duration::from_secs(20);

#[derive(Default)]
struct Shared {
    activities: Vec<Value>,
}

static SHARED: Mutex<Shared> = Mutex::new(Shared {
    activities: Vec::new(),
});
static WAKE: Notify = Notify::const_new();

fn shared() -> MutexGuard<'static, Shared> {
    SHARED.lock().unwrap_or_else(|p| p.into_inner())
}

/// Las actividades publicadas ahora (op 3).
pub fn current() -> Vec<Value> {
    shared().activities.clone()
}

/// «Jugando a …» o «Escuchando …: …», para nuestra propia ficha.
pub fn summary() -> String {
    let s = shared();
    let text = |v: &Value, k: &str| v[k].as_str().unwrap_or_default().to_owned();
    s.activities
        .first()
        .map(|a| match a["type"].as_u64() {
            Some(2) if a["state"].is_null() => {
                tf!("Escuchando LilyMusic: {}", text(a, "details"))
            }
            Some(2) => tf!(
                "Escuchando LilyMusic: {} · {}",
                text(a, "details"),
                text(a, "state")
            ),
            _ => tf!("Jugando a {}", text(a, "name")),
        })
        .unwrap_or_default()
}

/// Un interruptor o la lista de juegos cambió: se mira ya.
pub fn changed() {
    WAKE.notify_one();
}

fn redraw() {
    let _ = slint::invoke_from_event_loop(crate::ui::activity_changed);
}

/// El primer juego de `list` entre los procesos `running`.
fn pick<'a>(list: &'a [Game], running: &[String]) -> Option<&'a Game> {
    list.iter().find(|g| {
        // Cinturón y tirantes: la lista ya no puede contenerlos.
        !extras::never(&g.exe) && running.iter().any(|r| r.eq_ignore_ascii_case(&g.exe))
    })
}

/// De todos los procesos, solo los nombres que están en la lista.
#[cfg(windows)]
fn running(list: &[Game]) -> Vec<String> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    // SAFETY: pide una instantánea de la tabla de procesos; no abre ninguno.
    let h = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if h == INVALID_HANDLE_VALUE || h.is_null() {
        return Vec::new();
    }
    // SAFETY: handle recién creado, con un solo dueño.
    let h = unsafe { OwnedHandle::from_raw_handle(h) };
    let mut e = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut found = Vec::new();
    // SAFETY: la instantánea sigue abierta y `e` lleva su tamaño.
    let mut more = unsafe { Process32FirstW(h.as_raw_handle(), &mut e) } != 0;
    while more {
        let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
        let name = &e.szExeFile[..n];
        if let Some(g) = list.iter().find(|g| same_name(&g.exe, name)) {
            found.push(g.exe.clone());
        }
        // SAFETY: como arriba.
        more = unsafe { Process32NextW(h.as_raw_handle(), &mut e) } != 0;
    }
    found
}

#[cfg(not(windows))]
fn running(_: &[Game]) -> Vec<String> {
    Vec::new()
}

/// Igual sin mirar mayúsculas ASCII y sin copiar el nombre del proceso.
#[cfg_attr(not(windows), allow(dead_code))]
fn same_name(exe: &str, name: &[u16]) -> bool {
    let lower = |c: u16| {
        if (0x41..=0x5a).contains(&c) {
            c + 32
        } else {
            c
        }
    };
    exe.encode_utf16()
        .map(lower)
        .eq(name.iter().copied().map(lower))
}

/// Bucle de la sesión. `me` da nuestro id (0 antes de READY, y entonces no se publica nada); `publish` manda
/// las actividades con el estado actual y se llama en cada vuelta mientras
/// haya algo publicado, y una última vez para quitarlo.
pub async fn run(me: impl Fn() -> u64, publish: impl Fn(&[Value])) {
    let mut playing: Option<(String, u64)> = None;
    let mut published = false;
    shared().activities.clear();
    loop {
        let (games, music) = extras::with(|e| (e.game.then(|| e.games.clone()), e.music));
        let me_id = me();
        let now = crate::net::now_unix_ms();
        match &games {
            Some(list) => {
                let game = pick(list, &running(list)).map(|g| g.name.clone());
                // La hora de inicio es la de la primera vez que se vio.
                playing = game.map(|name| match playing.take() {
                    Some((n, at)) if n == name => (n, at),
                    _ => (name, now),
                });
            }
            None => playing = None,
        }
        let mut acts = Vec::new();
        if let Some((name, at)) = &playing {
            acts.push(core::game(name, *at));
        }
        if music {
            acts.extend(crate::music::listening());
        }
        if me_id != 0 && (published || !acts.is_empty()) {
            let new = shared().activities != acts;
            if new {
                shared().activities.clone_from(&acts);
                redraw();
            }
            publish(&acts);
            published = !acts.is_empty();
        }
        // La música avisa sola al cambiar; solo los juegos se miran cada poco.
        if games.is_none() {
            WAKE.notified().await;
        } else {
            let _ = tokio::time::timeout(EVERY, WAKE.notified()).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn games(list: &[(&str, &str)]) -> Vec<Game> {
        list.iter()
            .map(|(e, n)| Game {
                exe: (*e).into(),
                name: (*n).into(),
            })
            .collect()
    }

    #[test]
    fn games_are_matched_by_exact_name() {
        let list = games(&[("cs2.exe", "CS2"), ("Osu!.exe", "osu!")]);
        let run = |s: &[&str]| s.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();
        assert_eq!(pick(&list, &run(&["OSU!.EXE"])).unwrap().name, "osu!");
        assert_eq!(
            pick(&list, &run(&["osu!.exe", "cs2.exe"])).unwrap().name,
            "CS2"
        );
        assert!(pick(&list, &run(&["mycs2.exe", "cs2"])).is_none());
        // Aunque alguien lo metiera a mano en la lista.
        let bad = games(&[("RocketLeague.exe", "x"), ("EasyAntiCheat.exe", "y")]);
        assert!(pick(&bad, &run(&["RocketLeague.exe", "EasyAntiCheat.exe"])).is_none());
    }

    #[test]
    fn process_names_compare_without_case() {
        let w = |s: &str| s.encode_utf16().collect::<Vec<_>>();
        assert!(same_name("Juego.exe", &w("JUEGO.EXE")));
        assert!(!same_name("Juego.exe", &w("juego.ex")));
        assert!(!same_name("Juego.exe", &[]));
    }

    #[cfg(windows)]
    #[test]
    fn the_snapshot_sees_this_very_process() {
        let exe = std::env::current_exe().unwrap();
        let name = exe.file_name().unwrap().to_str().unwrap();
        assert_eq!(running(&games(&[(name, "yo")])), [name]);
        assert!(running(&games(&[("no-existe-de-verdad.exe", "x")])).is_empty());
    }
}
