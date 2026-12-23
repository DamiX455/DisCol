//! La única fuente admisible es la instalación en uso. La huella del índice
//! queda fuera de la carpeta de la copia, en Credenciales de Windows.
use super::{B64, Engine, Path, PathBuf, Result, digest, newer};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{Read, Write};

const APP: &str = "DisCol.exe";
const HELPER: &str = "dl-video-helper.exe";
const ENGINE: &str = "lily-engine.exe";
const RESCUE: &str = "Volver.exe";
const INDEX: &str = "copia.json";
const SKIP: &str = "version-omitida.txt";
const BAD: &str = "La copia anterior falta o fue modificada. No se restauró.";
const DISK: &str = "No se pudo guardar la versión anterior. Comprueba el espacio y los permisos.";
const FAIL: &str = "No se pudo restaurar. Cierra DisCol y vuelve a ejecutar Volver.exe.";
// Solo configuración. Nunca copiamos la carpeta completa, sesiones, cachés,
// acciones pendientes, archivos añadidos por el usuario ni credenciales.
const SETTINGS: &[&str] = &[
    "ajustes.ini",
    "atajos.ini",
    "audio.ini",
    "avisos.ini",
    "bajar.ini",
    "bateria.ini",
    "cache-mb.ini",
    "eventos-sonoros.ini",
    "extras.ini",
    "fondo.ini",
    "galeria-serie.ini",
    "galeria-vistas.ini",
    "lateral.ini",
    "letras.ini",
    "llamada.ini",
    "modos.ini",
    "navegacion.ini",
    "ortografia.ini",
    "privacidad.ini",
    "ruido.ini",
    "sonidos.ini",
    "video.ini",
    "visual.ini",
    "adjuntos.txt",
    "espacio.ini",
    "lilymusic.json",
    "notas.txt",
];

#[derive(Serialize, Deserialize)]
struct Snapshot {
    previous: String,
    target: String,
    install: PathBuf,
    app: String,
    helper: String,
    /// El motor de música. Sin él DisCol abre igual, así que puede faltar.
    #[serde(default)]
    engine: Option<String>,
    settings: Vec<Option<String>>,
}

fn root() -> Result<PathBuf> {
    crate::prefs::file("Rescate").ok_or(t!(DISK))
}

fn pin() -> Result<keyring::Entry> {
    keyring::Entry::new("DisCol.Rescate", "SHA256").map_err(|_| t!(DISK))
}

fn checksum(bytes: &[u8]) -> String {
    B64.encode(digest::digest(&digest::SHA256, bytes))
}

// Mantener el archivo abierto también impide sustituirlo entre la
// verificación y CreateProcess. El instalador usa la misma política.
fn locked(path: &Path) -> std::io::Result<(File, String)> {
    let mut options = File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(1);
    }
    let mut file = options.open(path)?;
    let mut hash = digest::Context::new(&digest::SHA256);
    let mut buf = [0; 16 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    Ok((file, B64.encode(hash.finish())))
}

fn checked(path: &Path, expected: &str) -> Result<File> {
    let (file, hash) = locked(path).map_err(|_| t!(BAD))?;
    if hash != expected {
        return Err(t!(BAD));
    }
    Ok(file)
}

fn copy(source: &Path, dest: &Path) -> Result<String> {
    let (mut input, hash) = locked(source).map_err(|_| t!(DISK))?;
    use std::io::Seek;
    input.rewind().map_err(|_| t!(DISK))?;
    let mut output = File::create_new(dest).map_err(|_| t!(DISK))?;
    std::io::copy(&mut input, &mut output).map_err(|_| t!(DISK))?;
    output.sync_all().map_err(|_| t!(DISK))?;
    drop(output);
    checked(dest, &hash)?;
    Ok(hash)
}

fn build(folder: &Path, install: &Path, prefs: &Path, target: &str) -> Result<String> {
    let previous = env!("CARGO_PKG_VERSION");
    if !newer(previous, target) {
        return Err(t!(BAD));
    }
    let app = copy(&install.join(APP), &folder.join(RESCUE))?;
    let helper = copy(&install.join(HELPER), &folder.join(HELPER))?;
    if let Some(hex) = option_env!("DL_HELPER_SHA256") {
        let expected = B64.decode(&helper).map_err(|_| t!(BAD))?;
        if expected
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
            != hex.to_ascii_lowercase()
        {
            return Err(t!(BAD));
        }
    }
    let engine = install.join(ENGINE);
    let engine = if engine.try_exists().map_err(|_| t!(DISK))? {
        Some(copy(&engine, &folder.join(ENGINE))?)
    } else {
        None
    };
    let mut settings = Vec::new();
    for name in SETTINGS {
        let path = prefs.join(name);
        let exists = path.try_exists().map_err(|_| t!(DISK))?;
        settings.push(if exists {
            Some(copy(&path, &folder.join(name))?)
        } else {
            None
        });
    }
    let manifest = Snapshot {
        previous: previous.into(),
        target: target.into(),
        install: install.into(),
        app,
        helper,
        engine,
        settings,
    };
    let bytes = serde_json::to_vec(&manifest).map_err(|_| t!(DISK))?;
    let mut file = File::create_new(folder.join(INDEX)).map_err(|_| t!(DISK))?;
    file.write_all(&bytes)
        .and_then(|_| file.sync_all())
        .map_err(|_| t!(DISK))?;
    Ok(checksum(&bytes))
}

fn clear(folder: &Path) -> Result<()> {
    if folder.try_exists().map_err(|_| t!(DISK))? {
        fs::remove_dir_all(folder).map_err(|_| t!(DISK))?;
    }
    Ok(())
}

pub(super) struct Pending {
    next: PathBuf,
    hash: String,
}

impl Drop for Pending {
    fn drop(&mut self) {
        let _ = clear(&self.next);
    }
}

pub(super) fn save(install: &Path, target: &str) -> Result<Pending> {
    if std::env::current_exe().ok().as_deref() != Some(install.join(APP).as_path()) {
        return Err(t!(BAD));
    }
    let folder = root()?;
    let next = folder.with_extension("nuevo");
    clear(&next)?;
    fs::create_dir_all(&next).map_err(|_| t!(DISK))?;
    let hash = match build(&next, install, folder.parent().ok_or(t!(DISK))?, target) {
        Ok(hash) => hash,
        Err(e) => {
            let _ = clear(&next);
            return Err(e);
        }
    };
    Ok(Pending { next, hash })
}

// Si se cancela el inicio o falla el instalador antes de abrirse, la
// copia en uso aún debe poder restaurarse.
pub(super) fn activate(pending: Pending, start: impl FnOnce() -> Result<()>) -> Result<()> {
    let folder = root()?;
    let old = folder.with_extension("anterior");
    let key = pin()?;
    let prior = match key.get_password() {
        Ok(value) => Some(value),
        Err(keyring::Error::NoEntry) => None,
        Err(_) => return Err(t!(DISK)),
    };
    clear(&old)?;
    if folder.exists() {
        fs::rename(&folder, &old).map_err(|_| t!(DISK))?;
    }
    if fs::rename(&pending.next, &folder).is_err() {
        let _ = fs::rename(&old, &folder);
        return Err(t!(DISK));
    }
    if let Err(e) = key
        .set_password(&pending.hash)
        .map_err(|_| t!(DISK))
        .and_then(|_| start())
    {
        let _ = clear(&folder);
        let _ = fs::rename(&old, &folder);
        if let Some(prior) = prior {
            let _ = key.set_password(&prior);
        } else {
            let _ = key.delete_credential();
        }
        return Err(e);
    }
    let _ = clear(&old);
    Ok(())
}

fn decode(bytes: &[u8], expected: &str) -> Result<Snapshot> {
    if checksum(bytes) != expected {
        return Err(t!(BAD));
    }
    let s: Snapshot = serde_json::from_slice(bytes).map_err(|_| t!(BAD))?;
    if !newer(&s.previous, &s.target) {
        return Err(t!(BAD));
    }
    Ok(s)
}

fn read(folder: &Path) -> Result<Snapshot> {
    let mut bytes = Vec::new();
    File::open(folder.join(INDEX))
        .and_then(|f| f.take(16384).read_to_end(&mut bytes))
        .map_err(|_| t!(BAD))?;
    decode(&bytes, &pin()?.get_password().map_err(|_| t!(BAD))?)
}

pub(super) fn previous() -> Option<String> {
    let s = read(&root().ok()?).ok()?;
    (s.target == env!("CARGO_PKG_VERSION") && super::installed_dir()? == s.install)
        .then_some(s.previous)
}

pub(super) fn skipped(version: &str) -> bool {
    crate::prefs::read(SKIP).is_some_and(|v| same_version(&v, version))
}

fn same_version(omitted: &str, offered: &str) -> bool {
    matches!((super::numbers(omitted), super::numbers(offered)), (Some(a), Some(b)) if a == b)
}

pub(super) fn launch() -> Result<()> {
    let folder = root()?;
    let s = read(&folder)?;
    if s.target != env!("CARGO_PKG_VERSION") || Some(&s.install) != super::installed_dir().as_ref()
    {
        return Err(t!(BAD));
    }
    let exe = folder.join(RESCUE);
    let _guard = checked(&exe, &s.app)?;
    std::process::Command::new(exe)
        .arg("--restaurar")
        .arg(std::process::id().to_string())
        .spawn()
        .map(drop)
        .map_err(|_| t!(FAIL))
}

// Preparar todos los archivos antes de cambiar el primero. Si falla una
// sustitución, deshacer también las anteriores, en orden inverso.
struct Change {
    dest: PathBuf,
    stage: Option<PathBuf>,
    old: Option<PathBuf>,
}

impl Change {
    fn prepare(dest: PathBuf, source: Option<(&Path, &str)>) -> Result<Self> {
        let stage = if let Some((source, expected)) = source {
            let path = dest.with_extension(format!("{}.nuevo", rand::random::<u64>()));
            let _guard = checked(source, expected)?;
            if copy(source, &path)? != expected {
                let _ = fs::remove_file(path);
                return Err(t!(BAD));
            }
            Some(path)
        } else {
            None
        };
        Ok(Self {
            dest,
            stage,
            old: None,
        })
    }

    fn apply(&mut self) -> std::io::Result<()> {
        if self.dest.try_exists()? {
            let old = self
                .dest
                .with_extension(format!("{}.anterior", rand::random::<u64>()));
            fs::rename(&self.dest, &old)?;
            self.old = Some(old);
        }
        if let Some(stage) = &self.stage {
            fs::rename(stage, &self.dest)?;
        }
        Ok(())
    }

    fn undo(&mut self) {
        if let Some(old) = &self.old {
            let _ = fs::rename(old, &self.dest);
        } else if self.stage.as_ref().is_some_and(|p| !p.exists()) {
            let _ = fs::remove_file(&self.dest);
        }
    }
}

impl Drop for Change {
    fn drop(&mut self) {
        if let Some(path) = &self.stage {
            let _ = fs::remove_file(path);
        }
    }
}

fn commit(changes: &mut [Change], finish: impl FnOnce() -> Result<()>) -> Result<()> {
    for i in 0..changes.len() {
        if changes[i].apply().is_err() {
            for item in changes[..=i].iter_mut().rev() {
                item.undo();
            }
            return Err(t!(FAIL));
        }
    }
    if let Err(e) = finish() {
        for item in changes.iter_mut().rev() {
            item.undo();
        }
        return Err(e);
    }
    for item in changes {
        if let Some(old) = &item.old {
            let _ = fs::remove_file(old);
        }
    }
    Ok(())
}

#[cfg(windows)]
fn ask(text: &str, confirm: bool) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IDYES, MB_DEFBUTTON2, MB_ICONERROR, MB_ICONWARNING, MB_YESNO, MessageBoxW,
    };
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<_>>();
    let flags = if confirm {
        MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2
    } else {
        MB_ICONERROR
    };
    // SAFETY: ambas cadenas UTF-16 terminadas en cero viven durante la llamada.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            wide(text).as_ptr(),
            wide("DisCol").as_ptr(),
            flags,
        ) == IDYES
    }
}

#[cfg(windows)]
fn restore(folder: &Path) -> Result<bool> {
    let s = read(folder)?;
    // La lista de ajustes solo tiene que ser la misma aquí, en la versión que
    // hizo la copia: la nueva puede tener más y aun así ofrecer volver.
    if s.previous != env!("CARGO_PKG_VERSION")
        || s.settings.len() != SETTINGS.len()
        || !s.install.join("unins000.exe").is_file()
    {
        return Err(t!(BAD));
    }
    let prefs = folder.parent().ok_or(t!(FAIL))?;
    let app = s.install.join(APP);
    let helper = s.install.join(HELPER);
    // En Archivos de programa no elevamos una copia que el usuario puede
    // modificar. El acceso directo abre la copia verificada solo para él.
    let personal = super::for_everyone(&s.install);
    let _rescue = checked(&folder.join(RESCUE), &s.app)?;
    let _video = checked(&folder.join(HELPER), &s.helper)?;
    let _engine = s
        .engine
        .as_ref()
        .map(|hash| checked(&folder.join(ENGINE), hash))
        .transpose()?;
    if personal && skipped(&s.target) {
        return Ok(true);
    }
    let mut changes = Vec::new();
    if !personal {
        changes.push(Change::prepare(
            app.clone(),
            Some((&folder.join(RESCUE), &s.app)),
        )?);
        changes.push(Change::prepare(
            helper.clone(),
            Some((&folder.join(HELPER), &s.helper)),
        )?);
        if let Some(hash) = &s.engine {
            changes.push(Change::prepare(
                s.install.join(ENGINE),
                Some((&folder.join(ENGINE), hash)),
            )?);
        }
    }
    for (name, hash) in SETTINGS.iter().zip(&s.settings) {
        let backup = folder.join(name);
        changes.push(Change::prepare(
            prefs.join(name),
            hash.as_deref().map(|h| (backup.as_path(), h)),
        )?);
    }
    let skip = prefs.join(SKIP);
    let staged = prefs.join(format!("{}.nuevo", rand::random::<u64>()));
    File::create_new(&staged)
        .and_then(|mut f| f.write_all(s.target.as_bytes()))
        .map_err(|_| t!(FAIL))?;
    changes.push(Change {
        dest: skip,
        stage: Some(staged),
        old: None,
    });
    commit(&mut changes, || {
        if personal {
            return Ok(());
        }
        let _app = checked(&app, &s.app)?;
        let _helper = checked(&helper, &s.helper)?;
        std::process::Command::new(&app)
            .current_dir(&s.install)
            .spawn()
            .map(drop)
            .map_err(|_| t!(FAIL))
    })?;
    if !personal {
        let _ = pin()?.delete_credential();
    }
    Ok(personal)
}

#[cfg(windows)]
fn wait_for_exit(pid: u32) -> bool {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, WAIT_OBJECT_0},
        System::Threading::{OpenProcess, WaitForSingleObject},
    };
    // SAFETY: solo SYNCHRONIZE, y se cierra el identificador una vez.
    unsafe {
        let process = OpenProcess(0x0010_0000, 0, pid);
        if process.is_null() {
            return windows_sys::Win32::Foundation::GetLastError()
                == windows_sys::Win32::Foundation::ERROR_INVALID_PARAMETER;
        }
        let exited = WaitForSingleObject(process, 15_000) == WAIT_OBJECT_0;
        CloseHandle(process);
        exited
    }
}

#[cfg(windows)]
pub(crate) fn rescue() -> bool {
    let Ok(folder) = root() else { return false };
    if std::env::current_exe().ok() != Some(folder.join(RESCUE)) {
        return skipped(env!("CARGO_PKG_VERSION"))
            && super::installed_dir().is_some_and(|dir| super::for_everyone(&dir))
            && launch().is_ok();
    }
    let mut args = std::env::args_os().skip(1);
    if args.next().is_some_and(|a| a == "--restaurar") {
        if !args
            .next()
            .and_then(|a| a.to_str()?.parse().ok())
            .is_some_and(wait_for_exit)
        {
            ask(t!(FAIL), false);
            return true;
        }
    } else if !ask(
        t!(
            "¿Restaurar la versión anterior y sus ajustes? Cierra DisCol antes de continuar. Se perderán los cambios de ajustes posteriores."
        ),
        true,
    ) {
        return true;
    }
    match restore(&folder) {
        Ok(personal) => !personal,
        Err(e) => {
            ask(e, false);
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn omit_only_failed_version() {
        assert!(same_version("0.5.1", "0.5.01"));
        assert!(!same_version("0.5.1", "0.5.2"));
        assert!(!same_version("x", "x"));
    }

    #[test]
    fn manifest_is_pinned_and_has_one_direction() {
        let mut s = Snapshot {
            previous: "0.5.0".into(),
            target: "0.5.1".into(),
            install: "local".into(),
            app: "a".into(),
            helper: "h".into(),
            engine: None,
            settings: vec![None; SETTINGS.len()],
        };
        let raw = serde_json::to_vec(&s).unwrap();
        let pin = checksum(&raw);
        assert!(decode(&raw, &pin).is_ok());
        // La versión nueva guarda más ajustes que la que hizo la copia.
        s.settings.pop();
        let older = serde_json::to_vec(&s).unwrap();
        assert!(decode(&older, &checksum(&older)).is_ok());
        s.install = "otra".into();
        assert!(decode(&serde_json::to_vec(&s).unwrap(), &pin).is_err());
        for invalid in ["0.4.0", "0.5.0", "../0.5.3"] {
            s.target = invalid.into();
            let bytes = serde_json::to_vec(&s).unwrap();
            assert!(decode(&bytes, &checksum(&bytes)).is_err());
        }
    }

    #[test]
    fn verifies_bytes_and_undoes_partial_restore() {
        let dir = std::env::temp_dir().join(format!("discol-test-{}", rand::random::<u64>()));
        fs::create_dir(&dir).unwrap();
        let src = dir.join("copia");
        let dst = dir.join("actual");
        let setting = dir.join("ajustes.ini");
        fs::write(&src, b"anterior").unwrap();
        fs::write(&dst, b"actual").unwrap();
        fs::write(&setting, b"ajuste").unwrap();
        assert!(Change::prepare(dst.clone(), Some((&src, &checksum(b"alterado")))).is_err());
        let mut changes = [
            Change::prepare(dst.clone(), Some((&src, &checksum(b"anterior")))).unwrap(),
            Change::prepare(setting.clone(), None).unwrap(),
        ];
        assert!(
            commit(&mut changes, || {
                assert_eq!(fs::read(&dst).unwrap(), b"anterior");
                assert!(!setting.exists());
                Err("fallo al abrir")
            })
            .is_err()
        );
        assert_eq!(fs::read(dst).unwrap(), b"actual");
        assert_eq!(fs::read(setting).unwrap(), b"ajuste");
        fs::remove_dir_all(dir).unwrap();
    }
}
