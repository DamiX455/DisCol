//! Una sola tarea local mientras YuTify está activo. Al apagar se cancela
//! incluso una autorización pendiente y se sueltan los recursos nativos.
#[cfg(windows)]
mod native;
#[cfg(windows)]
pub use native::recover;
mod session;
#[cfg(windows)]
mod web;
use crate::{AppWindow, Yutify};
use dl_music::{api::Result, oauth::Account};
use slint::{ComponentHandle, Weak};
use std::{cell::RefCell, sync::Mutex, time::Duration};
use tokio::sync::{mpsc, oneshot};
use zeroize::Zeroizing;

type Sender = mpsc::Sender<Command>;
struct Command(String, usize, String, Zeroizing<String>);
impl Command {
    fn new(name: &str) -> Self {
        Self(name.into(), 0, String::new(), Default::default())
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
    .join("YuTify"))
}
fn update(w: &Weak<AppWindow>, send: &Sender, f: impl FnOnce(Yutify<'_>) + Send + 'static) {
    let sender = send.clone();
    let _ = w.upgrade_in_event_loop(move |window| {
        if WORKER.with_borrow(|s| s.as_ref().is_some_and(|s| s.send.same_channel(&sender))) {
            f(window.global::<Yutify>());
        }
    });
}
fn start(w: Weak<AppWindow>) -> Option<Worker> {
    let (send, rx) = mpsc::channel(12);
    let (stop, mut cancel) = oneshot::channel();
    let tx = send.clone();
    let thread = std::thread::Builder::new()
        .name("YuTify".into())
        .stack_size(1024 * 1024)
        .spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                update(&w, &tx, |y| {
                    y.set_note(t!("No se pudo iniciar YuTify.").into())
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
    w.global::<Yutify>()
        .on_action(move |name, index, text, secret| {
            let Some(window) = weak.upgrade() else { return };
            let y = window.global::<Yutify>();
            if name == "off" {
                shutdown();
                y.set_active(false);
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
                    if name != "open" {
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
                            // Slint entrega un SharedString compartido que no podemos
                            // borrar. La UI vacía el campo tras esta única lectura.
                            Zeroizing::new(secret.to_string()),
                        ))
                        .is_err()
                    {
                        y.set_note(t!("YuTify está ocupado.").into());
                    }
                } else {
                    y.set_note(t!("No se pudo iniciar YuTify.").into());
                }
            });
        });
}

const STORE: &str = "No se pudo acceder al Administrador de credenciales.";
fn entry(google: bool) -> Result<keyring::Entry> {
    keyring::Entry::new("DisCol.YuTify", if google { "Google" } else { "Spotify" })
        .map_err(|_| t!(STORE))
}
// Una entrada por proveedor. El perfil solo contiene opciones y los servicios vinculados.
fn save(a: &Account) -> Result<()> {
    let data = Zeroizing::new(
        serde_json::to_string(&[a.id.as_str(), a.secret.as_str(), a.refresh.as_str()])
            .map_err(|_| t!(STORE))?,
    );
    entry(a.google)?.set_password(&data).map_err(|_| t!(STORE))
}
fn load(google: bool) -> Result<Option<Account>> {
    let data = match entry(google)?.get_password() {
        Ok(s) => Zeroizing::new(s),
        Err(keyring::Error::NoEntry) => return Ok(None),
        Err(_) => return Err(t!(STORE)),
    };
    let [id, secret, refresh]: [String; 3] = serde_json::from_str(&data).map_err(|_| t!(STORE))?;
    Ok(Some(Account {
        google,
        id,
        secret: Zeroizing::new(secret),
        refresh: Zeroizing::new(refresh),
        access: Default::default(),
    }))
}
