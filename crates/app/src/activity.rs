//! Actividad propia: el juego en marcha (por nombre de proceso) y lo que
//! suena en Spotify. Apagado por defecto; con los dos interruptores
//! apagados el bucle duerme y no tiene nada reservado.
//!
//! Juego: una instantánea Toolhelp cada [`EVERY`], que solo da nombres. No
//! se abre, lee ni toca ningún proceso.
//!
//! Spotify: la conexión ya vinculada a la cuenta de Discord da un token de
//! una hora (en memoria, nunca se escribe) y con él se pregunta qué suena.

use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use dl_core::activity::{self as core, Track};
use dl_core::rest::Request;
use serde_json::Value;
use tokio::sync::Notify;

use crate::extras::{self, Game};

/// Entre comprobaciones (mínimo pedido: 15 s).
const EVERY: Duration = Duration::from_secs(20);
/// Tras un fallo de red o de límite sin plazo.
const BACKOFF: Duration = Duration::from_secs(120);
const PLAYING: &str = "https://api.spotify.com/v1/me/player/currently-playing";

/// Por qué falló una petición a Discord.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fail {
    /// Discord dijo que no: no se insiste.
    Refused,
    /// Red, límite o error suyo: más tarde.
    Later,
}

#[derive(Default)]
struct Shared {
    activities: Vec<Value>,
    /// Aviso para la página de ajustes ("" si todo va bien).
    note: &'static str,
}

static SHARED: Mutex<Shared> = Mutex::new(Shared {
    activities: Vec::new(),
    note: "",
});
static WAKE: Notify = Notify::const_new();
/// El app mock pregunta a su servidor local en vez de a Spotify.
static SPOTIFY: std::sync::OnceLock<String> = std::sync::OnceLock::new();

#[allow(dead_code, reason = "solo lo usa el app mock")]
pub fn use_server(url: String) {
    let _ = SPOTIFY.set(url);
}

fn shared() -> MutexGuard<'static, Shared> {
    SHARED.lock().unwrap_or_else(|p| p.into_inner())
}

/// Las actividades publicadas ahora (op 3).
pub fn current() -> Vec<Value> {
    shared().activities.clone()
}

pub fn note() -> &'static str {
    shared().note
}

/// «Jugando a …» o «Escuchando …: …», para nuestra propia ficha.
pub fn summary() -> String {
    let s = shared();
    let text = |v: &Value, k: &str| v[k].as_str().unwrap_or_default().to_owned();
    s.activities
        .first()
        .map(|a| match a["type"].as_u64() {
            Some(2) => tf!(
                "Escuchando Spotify: {} · {}",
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

fn set_note(note: &'static str) {
    let mut s = shared();
    if s.note != note {
        s.note = note;
        drop(s);
        redraw();
    }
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

/// Lo que se sabe de Spotify mientras el interruptor está puesto.
#[derive(Default)]
struct Spotify {
    http: Option<reqwest::Client>,
    account: Option<String>,
    /// Secreto: se borra de la memoria al soltarlo.
    token: Option<zeroize::Zeroizing<String>>,
    track: Option<Track>,
    /// No preguntar antes de este momento.
    wait: Option<tokio::time::Instant>,
    /// Algo que solo el usuario puede arreglar: no se insiste.
    stopped: bool,
}

const NO_ACCOUNT: &str = "No hay una cuenta de Spotify vinculada. Vincúlala en Discord (Ajustes › Conexiones) y vuelve a activar esto.";
const REFUSED: &str = "Discord no dio acceso a la cuenta de Spotify vinculada. Vuelve a vincularla en Discord y activa esto otra vez.";
const LATER: &str = "Spotify no responde ahora. Se vuelve a intentar en unos minutos.";

impl Spotify {
    fn fail(&mut self, f: Fail, refused: &'static str) {
        match f {
            Fail::Refused => {
                self.stopped = true;
                self.track = None;
                set_note(refused);
            }
            Fail::Later => self.pause(BACKOFF),
        }
    }

    fn pause(&mut self, time: Duration) {
        self.wait = Some(tokio::time::Instant::now() + time);
        self.track = None;
        set_note(t!(LATER));
    }

    async fn poll(
        &mut self,
        now_ms: u64,
        discord: &mut impl AsyncFnMut(Request) -> Result<Vec<u8>, Fail>,
    ) {
        if self.stopped || self.wait.is_some_and(|w| tokio::time::Instant::now() < w) {
            return;
        }
        self.wait = None;
        if self.account.is_none() {
            match discord(core::connections()).await {
                Ok(body) => self.account = core::spotify_id(&body),
                Err(e) => return self.fail(e, t!(REFUSED)),
            }
        }
        let Some(account) = self.account.clone() else {
            return self.fail(Fail::Refused, t!(NO_ACCOUNT));
        };
        // Un token caducado se cambia una vez por vuelta.
        for fresh in [false, true] {
            if self.token.is_none() {
                match discord(core::spotify_token(&account)).await {
                    Ok(body) => {
                        let body = zeroize::Zeroizing::new(body);
                        match core::parse_token(&body) {
                            Some(t) => self.token = Some(zeroize::Zeroizing::new(t)),
                            None => return self.fail(Fail::Later, t!(REFUSED)),
                        }
                    }
                    Err(e) => return self.fail(e, t!(REFUSED)),
                }
            }
            let Some((status, retry, body)) = self.ask().await else {
                return self.pause(BACKOFF);
            };
            match status {
                200 => {
                    let new = core::parse_track(&body, now_ms);
                    // Misma canción y mismo punto: no se publica otra vez.
                    if !matches!((&self.track, &new), (Some(a), Some(b)) if a.same(b)) {
                        self.track = new;
                    }
                    return set_note("");
                }
                204 => {
                    self.track = None;
                    return set_note("");
                }
                401 if !fresh => self.token = None,
                429 => return self.pause(Duration::from_secs(retry.clamp(20, 3600))),
                401 | 403 => {
                    self.token = None;
                    return self.fail(Fail::Refused, t!(REFUSED));
                }
                _ => return self.pause(BACKOFF),
            }
        }
    }

    /// (código, segundos de espera, cuerpo).
    async fn ask(&mut self) -> Option<(u16, u64, Vec<u8>)> {
        let url = SPOTIFY.get().map_or(PLAYING, String::as_str);
        if self.http.is_none() {
            self.http = crate::tls::client()
                .https_only(url.starts_with("https://"))
                .redirect(reqwest::redirect::Policy::none())
                // Entre vueltas no queda ninguna conexión abierta.
                .pool_max_idle_per_host(0)
                .timeout(Duration::from_secs(10))
                .build()
                .ok();
        }
        let token = self.token.as_ref()?;
        let mut r = self
            .http
            .as_ref()?
            .get(url)
            .bearer_auth(token.as_str())
            .send()
            .await
            .ok()?;
        let status = r.status().as_u16();
        let retry = r
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok()?.parse().ok())
            .unwrap_or(0);
        let mut body = Vec::new();
        while let Some(part) = r.chunk().await.ok()? {
            if body.len() + part.len() > 256 * 1024 {
                return None;
            }
            body.extend_from_slice(&part);
        }
        Some((status, retry, body))
    }
}

/// Bucle de la sesión. `discord` hace una petición a la API; `me` da nuestro
/// id (0 antes de READY, y entonces no se publica nada); `publish` manda
/// las actividades con el estado actual y se llama en cada vuelta mientras
/// haya algo publicado, y una última vez para quitarlo.
pub async fn run(
    mut discord: impl AsyncFnMut(Request) -> Result<Vec<u8>, Fail>,
    me: impl Fn() -> u64,
    publish: impl Fn(&[Value]),
) {
    let mut spotify: Option<Spotify> = None;
    let mut playing: Option<(String, u64)> = None;
    let mut published = false;
    shared().activities.clear();
    loop {
        let (games, music) = extras::with(|e| (e.game.then(|| e.games.clone()), e.spotify));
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
        let listening = crate::music::listening();
        if !music || listening.is_some() {
            spotify = None;
            set_note("");
        } else if me_id != 0 {
            spotify
                .get_or_insert_default()
                .poll(now, &mut discord)
                .await;
        }
        let mut acts = Vec::new();
        if let Some((name, at)) = &playing {
            acts.push(core::game(name, *at));
        }
        if let Some(track) = listening {
            acts.push(track);
        } else if let Some(t) = spotify.as_ref().and_then(|s| s.track.as_ref()) {
            acts.push(t.activity(me_id));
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
        if games.is_none() && !music {
            WAKE.notified().await;
        } else {
            let woke = tokio::time::timeout(EVERY, WAKE.notified()).await.is_ok();
            // Volver a activar Spotify es volver a intentarlo.
            if woke && let Some(s) = spotify.as_mut().filter(|s| s.stopped) {
                s.stopped = false;
                s.account = None;
            }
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

    #[tokio::test]
    async fn no_linked_account_is_asked_only_once() {
        let mut s = Spotify::default();
        let mut asked = 0;
        for _ in 0..3 {
            s.poll(0, &mut async |r: Request| {
                asked += 1;
                assert_eq!(r.path, "/users/@me/connections");
                Ok(b"[]".to_vec())
            })
            .await;
        }
        assert_eq!(asked, 1);
        assert!(s.stopped && s.http.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn a_network_error_waits_before_asking_again() {
        let mut s = Spotify::default();
        let mut asked = 0;
        let mut fail = async |_: Request| {
            asked += 1;
            Err(Fail::Later)
        };
        s.poll(0, &mut fail).await;
        s.poll(0, &mut fail).await;
        tokio::time::advance(BACKOFF + Duration::from_secs(1)).await;
        s.poll(0, &mut fail).await;
        assert!(!s.stopped);
        assert_eq!(asked, 2);
    }
}
