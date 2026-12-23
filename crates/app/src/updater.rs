//! Avisa de versiones nuevas y las instala cuando el usuario lo pide.
//!
//! Se lee `version.txt` de la última publicación de GitHub: una firma
//! Ed25519 y, debajo, versión, tamaño, huella y novedades. La clave pública
//! va dentro de la app, así que ni GitHub ni quien intercepte la descarga
//! pueden colar otro instalador; una versión igual o anterior se ignora.
//! No se envía nada de la cuenta: es una descarga pública sin identificar.
//! Entre comprobaciones no queda ni hilo ni conexión.

use std::cell::RefCell;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ring::{digest, signature};
use serde::Deserialize;
use slint::{ComponentHandle, Timer, TimerMode};

use crate::{AppWindow, Updates};

#[path = "updater/rollback.rs"]
mod rollback;
#[cfg(windows)]
#[allow(unused_imports)] // la app falsa no rescata
pub(crate) use rollback::rescue;

const REPO: &str = "https://github.com/DamiX455/DisCol/releases";
const PUBLIC_KEY: &[u8] = include_bytes!("../res/actualizaciones.pub");
const FIRST: Duration = Duration::from_secs(20);
const EVERY: Duration = Duration::from_secs(6 * 60 * 60);
const MAX_INFO: usize = 16 * 1024;
const MAX_INSTALLER: u64 = 100 * 1024 * 1024;

type Result<T> = std::result::Result<T, &'static str>;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
struct Release {
    version: String,
    size: u64,
    sha256: String,
    #[serde(default)]
    notes: String,
}

/// «1.2.3» → [1, 2, 3]; solo números.
fn numbers(v: &str) -> Option<[u32; 3]> {
    let mut parts = v.split('.');
    let mut next = || {
        let p = parts.next()?;
        p.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| p.parse().ok())?
    };
    let out = [next()?, next()?, next()?];
    parts.next().is_none().then_some(out)
}

/// Lo publicado, si está bien firmado con `key`.
fn parse(data: &[u8], key: &[u8]) -> Result<Release> {
    const BAD: &str = "La información de la versión nueva no es válida.";
    let cut = data.iter().position(|&b| b == b'\n').ok_or(t!(BAD))?;
    let (sig, body) = (&data[..cut], &data[cut + 1..]);
    let sig = B64.decode(sig.trim_ascii_end()).map_err(|_| t!(BAD))?;
    signature::UnparsedPublicKey::new(&signature::ED25519, key)
        .verify(body, &sig)
        .map_err(|_| t!("La versión nueva no lleva la firma de DisCol: no se instala."))?;
    let r: Release = serde_json::from_slice(body).map_err(|_| t!(BAD))?;
    if numbers(&r.version).is_none() || r.size == 0 || r.size > MAX_INSTALLER {
        return Err(t!(BAD));
    }
    Ok(r)
}

/// `true` si `other` es posterior a `mine`.
fn newer(mine: &str, other: &str) -> bool {
    matches!((numbers(mine), numbers(other)), (Some(a), Some(b)) if b > a)
}

fn client(timeout: Duration) -> Result<reqwest::Client> {
    crate::tls::client()
        .https_only(true)
        .user_agent("DisCol")
        .redirect(reqwest::redirect::Policy::limited(5))
        .connect_timeout(Duration::from_secs(15))
        .timeout(timeout)
        .build()
        .map_err(|_| t!("No se pudo iniciar HTTPS."))
}

async fn latest() -> Result<Release> {
    const DOWN: &str = "No se pudo comprobar si hay una versión nueva.";
    crate::guard::contact(REPO, t!("Actualizaciones"));
    let mut r = client(Duration::from_secs(30))?
        .get(format!("{REPO}/latest/download/version.txt"))
        .send()
        .await
        .map_err(|_| t!(DOWN))?;
    if !r.status().is_success() {
        return Err(t!(DOWN));
    }
    let mut data = Vec::new();
    while let Some(chunk) = r.chunk().await.map_err(|_| t!(DOWN))? {
        if data.len() + chunk.len() > MAX_INFO {
            return Err(t!(DOWN));
        }
        data.extend_from_slice(&chunk);
    }
    parse(&data, PUBLIC_KEY)
}

/// Baja el instalador por trozos a `to` y comprueba tamaño y huella.
async fn download(r: &Release, to: &Path, progress: impl Fn(u8)) -> Result<()> {
    const DOWN: &str = "La descarga se cortó. Inténtalo otra vez.";
    const DISK: &str = "No se pudo guardar el instalador.";
    let url = format!("{REPO}/download/v{}/DisCol-Instalador.exe", r.version);
    crate::guard::contact(REPO, t!("Actualizaciones"));
    let mut answer = client(Duration::from_secs(30 * 60))?
        .get(url)
        .send()
        .await
        .map_err(|_| t!(DOWN))?;
    if !answer.status().is_success() {
        return Err(t!(DOWN));
    }
    let mut file = std::fs::File::create(to).map_err(|_| t!(DISK))?;
    let mut hash = digest::Context::new(&digest::SHA256);
    let (mut got, mut shown) = (0u64, 0u8);
    while let Some(chunk) = answer.chunk().await.map_err(|_| t!(DOWN))? {
        got += chunk.len() as u64;
        if got > r.size {
            return Err(t!("El instalador descargado no es el publicado."));
        }
        hash.update(&chunk);
        file.write_all(&chunk).map_err(|_| t!(DISK))?;
        let percent = (got * 100 / r.size) as u8;
        if percent != shown {
            shown = percent;
            progress(percent);
        }
    }
    if got != r.size || B64.encode(hash.finish()) != r.sha256 {
        return Err(t!("El instalador descargado no es el publicado."));
    }
    Ok(())
}

fn installer_path(version: &str) -> PathBuf {
    std::env::temp_dir().join(format!("DisCol-{version}.exe"))
}

/// Carpeta instalada por el asistente (no una copia suelta ni de desarrollo).
fn installed_dir() -> Option<PathBuf> {
    let dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    dir.join("unins000.exe").is_file().then_some(dir)
}

fn for_everyone(dir: &Path) -> bool {
    ["ProgramFiles", "ProgramFiles(x86)"]
        .iter()
        .filter_map(std::env::var_os)
        .any(|p| dir.starts_with(p))
}

/// Abre el instalador ya comprobado. Se vuelve a mirar la huella con el
/// archivo bloqueado para escritura hasta que el instalador ha arrancado.
#[cfg(windows)]
fn launch(file: &Path, r: &Release, everyone: bool) -> Result<()> {
    use std::io::Read;
    use std::os::windows::{ffi::OsStrExt, fs::OpenOptionsExt};
    use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
    const FAILED: &str = "No se pudo abrir el instalador.";
    let mut lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1) // FILE_SHARE_READ: nadie lo cambia ni lo borra.
        .open(file)
        .map_err(|_| t!(FAILED))?;
    let mut hash = digest::Context::new(&digest::SHA256);
    let mut buffer = [0; 16 * 1024];
    loop {
        match lock.read(&mut buffer).map_err(|_| t!(FAILED))? {
            0 => break,
            n => hash.update(&buffer[..n]),
        }
    }
    if B64.encode(hash.finish()) != r.sha256 {
        return Err(t!("El instalador descargado no es el publicado."));
    }
    let wide = |s: &std::ffi::OsStr| s.encode_wide().chain([0]).collect::<Vec<u16>>();
    let path = wide(file.as_os_str());
    let who = if everyone {
        "/ALLUSERS"
    } else {
        "/CURRENTUSER"
    };
    let args = wide(format!("/SILENT /SUPPRESSMSGBOXES /NORESTART /REABRIR {who}").as_ref());
    // Con /ALLUSERS es el instalador quien pide permiso de administrador:
    // así recuerda al usuario y reabre DisCol sin privilegios.
    let verb = wide("open".as_ref());
    // SAFETY: cadenas UTF-16 terminadas en cero y vivas durante la llamada.
    let code = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            path.as_ptr(),
            args.as_ptr(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if code as isize <= 32 {
        Err(t!(FAILED))
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn launch(_: &Path, _: &Release, _: bool) -> Result<()> {
    Err(t!("Solo en Windows."))
}

thread_local! {
    static STATE: RefCell<(Timer, Option<Release>)> = RefCell::default();
}

/// Un hilo corto con su propio bucle; nada queda en memoria al terminar.
fn in_background(work: impl Future<Output = ()> + Send + 'static) -> Result<()> {
    std::thread::Builder::new()
        .name("version".into())
        .stack_size(512 * 1024)
        .spawn(move || {
            if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                rt.block_on(work);
            }
        })
        .map(drop)
        .map_err(|_| t!("No se pudo iniciar el hilo."))
}

/// `asked`: lo pidió el usuario (se le cuenta también que está al día).
fn check(w: &AppWindow, asked: bool) {
    let g = w.global::<Updates>();
    if g.get_busy() {
        return;
    }
    g.set_busy(true);
    if asked {
        g.set_status(t!("Comprobando…").into());
    }
    let weak = w.as_weak();
    let started = in_background(async move {
        // El instalador de la versión que ya está en marcha sobra.
        let _ = std::fs::remove_file(installer_path(env!("CARGO_PKG_VERSION")));
        let found = latest().await;
        let skipped = found.as_ref().is_ok_and(|r| rollback::skipped(&r.version));
        let _ = weak.upgrade_in_event_loop(move |w| {
            let g = w.global::<Updates>();
            g.set_busy(false);
            match found {
                Ok(_) if skipped => {
                    if asked {
                        g.set_status(
                            t!("Esa versión se omitió al restaurar. Se avisará de la siguiente.")
                                .into(),
                        );
                    }
                }
                Ok(r) if newer(env!("CARGO_PKG_VERSION"), &r.version) => {
                    // «Más tarde» vale hasta la siguiente versión.
                    if g.get_version() != r.version.as_str() || asked {
                        g.set_open(true);
                    }
                    g.set_version(r.version.as_str().into());
                    g.set_notes(r.notes.as_str().into());
                    g.set_status(slint::SharedString::new());
                    STATE.with_borrow_mut(|s| s.1 = Some(r));
                }
                Ok(_) if asked => g.set_status(t!("Tienes la última versión.").into()),
                Err(e) if asked => g.set_status(e.into()),
                _ => {}
            }
        });
    });
    if started.is_err() {
        g.set_busy(false);
    }
}

fn install(w: &AppWindow) {
    let g = w.global::<Updates>();
    let Some(release) = STATE.with_borrow(|s| s.1.clone()) else {
        return;
    };
    if g.get_busy() {
        return;
    }
    if crate::ui::in_call() {
        g.set_status(t!("Estás en una llamada. Cuelga y vuelve a pulsar Actualizar.").into());
        return;
    }
    let Some(dir) = installed_dir() else {
        // Copia suelta: que la persona elija qué hacer con ella.
        crate::system::open_url(&format!("{REPO}/latest"));
        return;
    };
    g.set_busy(true);
    g.set_percent(0);
    g.set_status(t!("Descargando…").into());
    let weak = w.as_weak();
    let started = in_background(async move {
        let file = installer_path(&release.version);
        let bar = weak.clone();
        let downloaded = download(&release, &file, move |p| {
            let _ = bar.upgrade_in_event_loop(move |w| w.global::<Updates>().set_percent(p.into()));
        })
        .await;
        if downloaded.is_err() {
            let _ = std::fs::remove_file(&file);
        }
        let mut done = downloaded.and_then(|_| rollback::save(&dir, &release.version));
        let _ = weak.upgrade_in_event_loop(move |w| {
            let g = w.global::<Updates>();
            g.set_busy(false);
            if done.is_ok() && crate::ui::in_call() {
                done = Err(t!(
                    "Ha empezado una llamada. Cuelga y vuelve a pulsar Actualizar."
                ));
            }
            match done.and_then(|pending| {
                rollback::activate(pending, || launch(&file, &release, for_everyone(&dir)))
            }) {
                // El instalador espera a que salgamos y nos vuelve a abrir.
                Ok(()) => crate::ui::quit_app(),
                Err(e) => g.set_status(e.into()),
            }
        });
    });
    if let Err(e) = started {
        g.set_busy(false);
        g.set_status(e.into());
    }
}

/// Enciende o apaga la comprobación automática.
pub fn automatic(w: &AppWindow, on: bool) {
    // La app falsa y las pruebas no salen a internet.
    if cfg!(any(test, feature = "mock")) {
        return;
    }
    let weak = w.as_weak();
    STATE.with_borrow(|s| {
        if !on {
            s.0.stop();
        } else if !s.0.running() {
            s.0.start(TimerMode::Repeated, FIRST, move || {
                STATE.with_borrow(|s| s.0.set_interval(EVERY));
                if let Some(w) = weak.upgrade() {
                    check(&w, false);
                }
            });
        }
    });
}

pub fn connect(w: &AppWindow) {
    let g = w.global::<Updates>();
    g.set_previous(rollback::previous().unwrap_or_default().into());
    let weak = w.as_weak();
    g.on_restore(move || {
        let Some(w) = weak.upgrade() else { return };
        let g = w.global::<Updates>();
        if g.get_busy() {
            return;
        }
        if crate::ui::in_call() {
            g.set_status(t!("Cuelga la llamada antes de restaurar.").into());
            return;
        }
        g.set_busy(true);
        let weak = w.as_weak();
        if let Err(e) = in_background(async move {
            let result = rollback::launch();
            let _ = weak.upgrade_in_event_loop(move |w| match result {
                Ok(()) => crate::ui::quit_app(),
                Err(e) => {
                    let g = w.global::<Updates>();
                    g.set_busy(false);
                    g.set_status(e.into());
                }
            });
        }) {
            g.set_busy(false);
            g.set_status(e.into());
        }
    });
    let weak = w.as_weak();
    g.on_check(move || {
        if let Some(w) = weak.upgrade() {
            check(&w, true);
        }
    });
    let weak = w.as_weak();
    g.on_install(move || {
        if let Some(w) = weak.upgrade() {
            install(&w);
        }
    });
    // Una sesión nueva en la misma ejecución empieza de cero.
    STATE.with_borrow_mut(|s| *s = Default::default());
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    fn signed(body: &str) -> (Vec<u8>, Vec<u8>) {
        let doc = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).unwrap();
        let pair = Ed25519KeyPair::from_pkcs8(doc.as_ref()).unwrap();
        let sig = B64.encode(pair.sign(body.as_bytes()));
        (
            format!("{sig}\n{body}").into_bytes(),
            pair.public_key().as_ref().to_vec(),
        )
    }

    const BODY: &str = r#"{"version":"0.3.0","size":10,"sha256":"x","notes":"Nuevo\nMás"}"#;

    #[test]
    fn only_our_signature_counts() {
        let (data, key) = signed(BODY);
        let r = parse(&data, &key).unwrap();
        assert_eq!((r.version.as_str(), r.size), ("0.3.0", 10));
        assert_eq!(r.notes, "Nuevo\nMás");
        // Cambiado después de firmar, otra clave, o sin firma.
        let mut other = data.clone();
        let at = other.len() - 5;
        other[at] ^= 1;
        assert!(parse(&other, &key).is_err());
        assert!(parse(&data, &signed(BODY).1).is_err());
        assert!(parse(BODY.as_bytes(), &key).is_err());
        assert!(parse(b"", &key).is_err());
    }

    #[test]
    fn signed_but_absurd_is_refused() {
        for body in [
            r#"{"version":"0.3","size":10,"sha256":"x"}"#,
            r#"{"version":"../a","size":10,"sha256":"x"}"#,
            r#"{"version":"1.0.0","size":0,"sha256":"x"}"#,
            r#"{"version":"1.0.0","size":999999999999,"sha256":"x"}"#,
        ] {
            let (data, key) = signed(body);
            assert!(parse(&data, &key).is_err(), "{body}");
        }
    }

    #[test]
    fn never_goes_back() {
        assert!(newer("0.2.0", "0.3.0"));
        assert!(newer("0.9.9", "0.10.0"));
        assert!(!newer("0.3.0", "0.3.0"));
        assert!(!newer("0.3.0", "0.2.9"));
        assert!(!newer("0.3.0", "0.4"));
        assert!(!newer("0.3.0", "+1.0.0"));
    }

    #[test]
    fn built_in_key_is_an_ed25519_key() {
        assert_eq!(PUBLIC_KEY.len(), 32);
        assert!(PUBLIC_KEY.iter().any(|&b| b != 0));
    }
}
