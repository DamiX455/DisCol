//! DiscolFy: YouTube Music dentro de DisCol. Una sola tarea local mientras
//! está activo; al apagarlo no queda hilo, proceso ni memoria.
mod session;
#[cfg(windows)]
mod web;
use crate::{AppWindow, DiscolFy};
use dl_music::api::Result;
use slint::{ComponentHandle, Model, Weak};
use std::{
    cell::{Cell, RefCell},
    sync::Mutex,
};
use tokio::sync::{mpsc, oneshot};

type Sender = mpsc::Sender<Command>;
struct Command(String, usize, String);
struct Worker {
    send: Sender,
    stop: oneshot::Sender<()>,
    thread: std::thread::JoinHandle<()>,
}
thread_local! {
    static WORKER: RefCell<Option<Worker>> = const { RefCell::new(None) };
    static DUCKED: Cell<bool> = const { Cell::new(false) };
}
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
    DUCKED.set(false);
    publish(None);
}
fn tell(name: &str, n: usize) {
    WORKER.with_borrow(|w| {
        if let Some(w) = w {
            let _ = w.send.try_send(Command(name.into(), n, String::new()));
        }
    });
}
/// Alguien habla en nuestra llamada: la música baja mientras tanto.
pub fn duck(on: bool) {
    if DUCKED.replace(on) != on {
        tell("duck", on as usize);
    }
}
/// La ventana principal va a la bandeja (`None`) o vuelve, que es otra: la
/// anterior se destruyó al esconderla.
pub fn window(hwnd: Option<isize>) {
    tell("window", hwnd.unwrap_or(0) as usize);
}
/// ¿Está el motor web? No arranca nada.
pub fn available() -> bool {
    #[cfg(windows)]
    return web::installed();
    #[cfg(not(windows))]
    false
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
fn start(w: Weak<AppWindow>, owner: isize) -> Option<Worker> {
    let (send, rx) = mpsc::channel(24);
    let (stop, mut cancel) = oneshot::channel();
    let tx = send.clone();
    // Se abre mientras alguien ya hablaba.
    if DUCKED.get() {
        let _ = send.try_send(Command("duck".into(), 1, String::new()));
    }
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
                    result = session::run(w.clone(), tx.clone(), rx, owner) => {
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

/// Envía la canción al canal abierto; `together` añade por dónde va.
fn share(window: &AppWindow, together: bool) {
    let y = window.global::<DiscolFy>();
    let id = y.get_track_id();
    if !dl_music::video_id(&id) || y.get_ad() {
        return;
    }
    if together && (!window.get_voice_connected() || !window.get_call_here() || !y.get_playing()) {
        y.set_note(t!("Abre el chat de la llamada mientras escuchas una canción.").into());
        return;
    }
    if window.get_files().row_count() != 0 {
        y.set_note(t!("Retira los archivos pendientes antes de compartir música.").into());
        return;
    }
    let mut msg = format!("https://music.youtube.com/watch?v={id}");
    if together {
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
}

/// Quita la cuenta y todo lo guardado por la página. Primero se cierra.
fn forget() -> &'static str {
    let Ok(path) = dir().map(|d| d.join("WebView2")) else {
        return t!("Falta la carpeta de datos.");
    };
    // El navegador tarda un instante en soltar sus archivos.
    for _ in 0..20 {
        if !path.exists() || std::fs::remove_dir_all(&path).is_ok() {
            return t!("Sesión cerrada y datos de YouTube Music borrados.");
        }
        std::thread::sleep(std::time::Duration::from_millis(150));
    }
    t!("No se pudieron borrar todos los datos. Cierra DisCol y vuelve a intentarlo.")
}

pub fn bind(w: &AppWindow) {
    let weak = w.as_weak();
    w.global::<DiscolFy>().on_command(move |name, index, text| {
        let Some(window) = weak.upgrade() else { return };
        let y = window.global::<DiscolFy>();
        match name.as_str() {
            "post" | "together" => return share(&window, name == "together"),
            "off" | "forget" => {
                shutdown();
                clear(&y);
                if name == "forget" {
                    let w = window.as_weak();
                    y.set_note(t!("Cerrando la sesión…").into());
                    std::thread::spawn(move || {
                        let note = forget();
                        let _ = w.upgrade_in_event_loop(move |w| {
                            w.global::<DiscolFy>().set_note(note.into());
                        });
                    });
                }
                return;
            }
            _ => {}
        }
        // Las medidas llegan en unidades de Slint; Windows las quiere en píxeles.
        let mut text: String = text.chars().take(512).collect();
        if name == "area" && !text.is_empty() {
            text = pixels(&text, window.window().scale_factor());
        }
        WORKER.with_borrow_mut(|slot| {
            // El que no pudo arrancar no se queda «ocupado» para siempre.
            if slot.as_ref().is_some_and(|w| w.thread.is_finished()) {
                *slot = None;
            }
            if slot.is_none() {
                if !matches!(name.as_str(), "open" | "link" | "search") {
                    return;
                }
                let Some(owner) = crate::system::native_hwnd(window.window()) else {
                    return;
                };
                *slot = start(weak.clone(), owner);
                y.set_active(slot.is_some());
                if slot.is_none() {
                    y.set_note(t!("No se pudo iniciar DiscolFy.").into());
                }
            }
            if let Some(worker) = slot {
                let order = Command(name.to_string(), index.max(0) as usize, text);
                if worker.send.try_send(order).is_err() {
                    y.set_note(t!("DiscolFy está ocupado.").into());
                }
            }
        });
    });
}

fn pixels(area: &str, scale: f32) -> String {
    let n: Vec<String> = area
        .split(',')
        .filter_map(|n| n.trim().parse::<f32>().ok())
        .map(|n| ((n * scale).round() as i32).to_string())
        .collect();
    n.join(",")
}

fn clear(y: &DiscolFy<'_>) {
    y.set_active(false);
    y.set_playing(false);
    y.set_ad(false);
    y.set_karaoke(false);
    y.set_tint(Default::default());
    y.set_track_id(Default::default());
    y.set_title(Default::default());
    y.set_artist(Default::default());
    y.set_art(Default::default());
    y.set_verses(Default::default());
    y.set_verse_times(Default::default());
    y.set_rows(Default::default());
    y.set_lyrics(Default::default());
    y.set_note(Default::default());
    y.set_line_index(-1);
    y.set_duration(0);
}

/// Canción de muestra para las capturas de la app falsa: ni red ni WebView2.
#[cfg(feature = "mock")]
#[allow(dead_code)] // solo la app falsa
pub fn demo(w: &AppWindow, mode: &str) {
    let y = w.global::<DiscolFy>();
    let lines = [
        "Las luces duermen sobre el mar",
        "y el viento aprende a respirar",
        "Quédate un rato, cuéntame más",
        "que la mañana puede esperar",
        "Suena bajito, no digas adiós",
        "la noche es larga y cabe la voz",
    ];
    let mut art = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(96, 96);
    for (i, p) in art.make_mut_slice().iter_mut().enumerate() {
        let (x, y) = (i % 96, i / 96);
        *p = slint::Rgba8Pixel::new(70 + y as u8, 40 + (x / 2) as u8, 190 - y as u8, 255);
    }
    y.set_active(true);
    y.set_playing(true);
    y.set_track_id("demo".into());
    y.set_title("Luces de muestra".into());
    y.set_artist("Artista inventado".into());
    y.set_art(slint::Image::from_rgba8(art));
    y.set_tint(slint::Color::from_rgb_u8(122, 80, 190));
    y.set_duration(214_000);
    y.set_place(72_000);
    y.set_place_sync(1);
    y.set_verses(slint::ModelRc::new(slint::VecModel::from_iter(
        lines.map(Into::into),
    )));
    y.set_verse_times(slint::ModelRc::new(slint::VecModel::from_iter(
        (0..lines.len() as i32).map(|i| 64_000 + i * 4_000),
    )));
    y.set_line_index(2);
    y.set_rows(slint::ModelRc::new(slint::VecModel::from(vec![
        crate::KaraokeRow {
            text: "Quédate un rato,".into(),
            from: 72_000,
            to: 73_800,
        },
        crate::KaraokeRow {
            text: "cuéntame más".into(),
            from: 73_800,
            to: 75_800,
        },
    ])));
    y.set_next_at(76_000);
    y.set_clock(72_000);
    y.set_sync(1);
    match mode {
        "karaoke" => y.set_karaoke(true),
        "sonando" | "letra" | "ajustes" => {
            y.set_opened(true);
            y.set_tab(match mode {
                "sonando" => 1,
                "letra" => 2,
                _ => 3,
            });
        }
        _ => {}
    }
}

#[test]
fn area_is_scaled_to_pixels() {
    assert_eq!(pixels("10,20.4,100,200", 1.5), "15,31,150,300");
    assert_eq!(pixels("mal", 2.), "");
}
