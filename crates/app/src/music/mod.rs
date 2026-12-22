//! Una sola tarea local mientras DiscolFy está activo. Al apagar se cancela
//! incluso una autorización pendiente y se sueltan los recursos nativos.
#[cfg(windows)]
mod native;
#[cfg(windows)]
pub use native::recover;
mod session;
#[cfg(windows)]
mod web;
use crate::{AppWindow, DiscolFy};
use dl_music::{api::Result, oauth::Account};
use slint::{ComponentHandle, Model, Weak};
use std::{cell::RefCell, sync::Mutex, time::Duration};
use tokio::sync::{mpsc, oneshot};
use zeroize::Zeroizing;

type Sender = mpsc::Sender<Command>;
struct Command(String, usize, String);
impl Command {
    fn new(name: &str) -> Self {
        Self(name.into(), 0, String::new())
    }
}
struct Worker {
    send: Sender,
    stop: oneshot::Sender<()>,
    thread: std::thread::JoinHandle<()>,
}
thread_local! {static WORKER:RefCell<Option<Worker>>=const{RefCell::new(None)};}
static ACT: Mutex<Option<serde_json::Value>> = Mutex::new(None);
pub fn listening() -> Option<serde_json::Value> {
    ACT.lock().unwrap_or_else(|e| e.into_inner()).clone()
}
fn publish(value: Option<serde_json::Value>) {
    let mut old = ACT.lock().unwrap_or_else(|e| e.into_inner());
    if *old != value {
        *old = value;
        crate::activity::changed();
    }
}
pub fn shutdown() {
    if let Some(w) = WORKER.take() {
        let _ = w.stop.send(());
        let _ = w.thread.join();
    }
    publish(None);
}
fn dir() -> Result<std::path::PathBuf> {
    Ok(std::path::PathBuf::from(
        std::env::var_os("LOCALAPPDATA").ok_or(t!("Falta la carpeta de datos."))?,
    )
    .join("DiscordLigero")
    .join("DiscolFy"))
}
fn update(w: &Weak<AppWindow>, send: &Sender, f: impl FnOnce(DiscolFy<'_>) + Send + 'static) {
    let sender = send.clone();
    let _ = w.upgrade_in_event_loop(move |window| {
        if WORKER.with_borrow(|s| s.as_ref().is_some_and(|s| s.send.same_channel(&sender))) {
            f(window.global::<DiscolFy>());
        }
    });
}
fn start(w: Weak<AppWindow>) -> Option<Worker> {
    let (send, rx) = mpsc::channel(12);
    let (stop, mut cancel) = oneshot::channel();
    let tx = send.clone();
    let thread = std::thread::Builder::new()
        .name("DiscolFy".into())
        .stack_size(1024 * 1024)
        .spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                update(&w, &tx, |y| {
                    y.set_note(t!("No se pudo iniciar DiscolFy.").into())
                });
                return;
            };
            rt.block_on(async {
                tokio::select! {
                    biased;
                    _ = &mut cancel => {},
                    result = session::run(w.clone(), tx.clone(), rx) => {
                        if let Err(e) = result {
                            update(&w, &tx, move |y| y.set_note(e.into()));
                        }
                    }
                }
            });
            rt.shutdown_background();
        })
        .ok()?;
    Some(Worker { send, stop, thread })
}
pub fn bind(w: &AppWindow) {
    let weak = w.as_weak();
    w.global::<DiscolFy>().on_command(move |name, index, text| {
        let Some(window) = weak.upgrade() else { return };
        let y = window.global::<DiscolFy>();
        if name == "post" || name == "together" {
            let id = y.get_track_id();
            if !dl_music::valid(&id) || y.get_ad() {
                return;
            }
            if name == "together"
                && (!window.get_voice_connected() || !window.get_call_here() || !y.get_playing())
            {
                y.set_note(t!("Abre el chat de la llamada mientras escuchas una canción.").into());
                return;
            }
            if window.get_files().row_count() != 0 {
                y.set_note(t!("Retira los archivos pendientes antes de compartir música.").into());
                return;
            }
            let mut msg = format!("https://open.spotify.com/track/{id}");
            if name == "together" {
                let now = session::now();
                let pos = now.saturating_sub(y.get_started().as_str().parse().unwrap_or(now));
                msg.push_str(&format!(" [DiscolFy {pos} {now}]"));
            }
            let sent = window.invoke_send(
                msg.into(),
                Default::default(),
                window.get_composer_channel(),
            );
            y.set_note(
                if sent {
                    t!("Canción enviada.")
                } else {
                    t!("No se pudo enviar al canal actual.")
                }
                .into(),
            );
            return;
        }
        if name == "off" {
            shutdown();
            y.set_active(false);
            y.set_spotify(false);
            y.set_local(false);
            y.set_tint(Default::default());
            y.set_track_id(Default::default());
            y.set_profile(Default::default());
            y.set_verses(Default::default());
            y.set_can_add(Default::default());
            y.set_covers(Default::default());
            y.set_title(Default::default());
            y.set_artist(Default::default());
            y.set_art(Default::default());
            y.set_playing(false);
            y.set_rows(Default::default());
            y.set_note(Default::default());
            y.set_lyrics(Default::default());
            y.set_ad(false);
            return;
        }
        WORKER.with_borrow_mut(|slot| {
            if slot.is_none() {
                if name != "open" && name != "link" {
                    return;
                }
                *slot = start(weak.clone());
                y.set_active(slot.is_some());
            }
            if let Some(worker) = slot {
                if worker
                    .send
                    .try_send(Command(
                        name.to_string(),
                        index.max(0) as usize,
                        text.chars().take(512).collect(),
                    ))
                    .is_err()
                {
                    y.set_note(t!("DiscolFy está ocupado.").into());
                }
            } else {
                y.set_note(t!("No se pudo iniciar DiscolFy.").into());
            }
        });
    });
}

const STORE: &str = "No se pudo acceder al Administrador de credenciales.";
fn entry(service: &str) -> Result<keyring::Entry> {
    keyring::Entry::new(service, "Spotify").map_err(|_| t!(STORE))
}
const SERVICE: &str = "DisCol.DiscolFy";
const OLD: &str = "DisCol.YuTify";
fn save(a: &Account) -> Result<()> {
    let data = Zeroizing::new(
        serde_json::to_string(&[a.id.as_str(), a.refresh.as_str()]).map_err(|_| t!(STORE))?,
    );
    entry(SERVICE)?.set_password(&data).map_err(|_| t!(STORE))
}
fn load() -> Result<Option<Account>> {
    for service in [SERVICE, OLD] {
        let data = match entry(service)?.get_password() {
            Ok(s) => Zeroizing::new(s),
            Err(keyring::Error::NoEntry) => continue,
            Err(_) => return Err(t!(STORE)),
        };
        let (id, refresh) = if service == OLD {
            let [id, _, refresh]: [String; 3] =
                serde_json::from_str(&data).map_err(|_| t!(STORE))?;
            (id, refresh)
        } else {
            serde_json::from_str::<(String, String)>(&data).map_err(|_| t!(STORE))?
        };
        let account = Account {
            id,
            refresh: Zeroizing::new(refresh),
            access: Default::default(),
        };
        if service == OLD {
            save(&account)?;
            entry(OLD)?.delete_credential().map_err(|_| t!(STORE))?;
        }
        return Ok(Some(account));
    }
    Ok(None)
}
