//! Catálogo independiente, firmado con la clave de la tienda. Las rutas se
//! construyen con números validados, nunca con nombres recibidos de la red.
use super::{MAX, Result, authenticate, fetch, fetch_bytes, hash};
use crate::{AppWindow, Gallery, GalleryRow, Settings, animated_bg, bridge::Pixels};
use ring::digest;
use serde::Deserialize;
use slint::{ComponentHandle, ModelRc, VecModel};
use std::{
    cell::{Cell, RefCell},
    fs,
    io::Write,
    path::PathBuf,
    time::Duration,
};

const ROOT: &str = "catalogo-fondos";
const RATES: [u8; 3] = [15, 30, 60];
const MAX_LOOP: usize = 48 << 20;
const MAX_PREVIEW: usize = 32 << 10;
#[path = "gallery_preview.rs"]
mod preview;

#[derive(Clone, Deserialize)]
struct FileInfo {
    bytes: usize,
    sha256: String,
}
impl FileInfo {
    fn valid(&self, max: usize) -> bool {
        (1..=max).contains(&self.bytes)
            && self.sha256.len() == 64
            && self
                .sha256
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    }
    fn check(&self, size: usize, sha: &str) -> Result<()> {
        if self.bytes != size || self.sha256 != sha {
            return Err(t!("El tamaño o la huella del fondo no coincide."));
        }
        Ok(())
    }
}
#[derive(Clone, Deserialize)]
struct Variant {
    fps: u8,
    #[serde(flatten)]
    file: FileInfo,
}
#[derive(Deserialize)]
struct Entry {
    id: u8,
    mini: FileInfo,
    variantes: [Variant; 3],
}
#[derive(Deserialize)]
struct Catalog {
    serie: u64,
    fondos: Vec<Entry>,
}

fn parse(body: &str) -> Result<Catalog> {
    let bad = t!("Catálogo de fondos inválido.");
    let c: Catalog = serde_json::from_str(body).map_err(|_| bad)?;
    if c.serie == 0
        || c.fondos.is_empty()
        || c.fondos.len() > 64
        || c.fondos.iter().enumerate().any(|(i, e)| {
            e.id == 0
                || c.fondos[..i].iter().any(|p| p.id == e.id)
                || !e.mini.valid(MAX_PREVIEW)
                || e.variantes
                    .iter()
                    .zip(RATES)
                    .any(|(v, fps)| v.fps != fps || !v.file.valid(MAX_LOOP))
        })
    {
        return Err(bad);
    }
    Ok(c)
}

enum Loaded {
    Index(Catalog, Vec<Pixels>),
    Installed(String, u8),
}
struct Partial(PathBuf);
impl Drop for Partial {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
async fn transfer(
    client: &reqwest::Client,
    id: u8,
    v: &Variant,
    epoch: u64,
    temporary: bool,
) -> Result<(fs::File, Partial)> {
    let error = t!("No se pudo descargar el fondo.");
    let disk = t!("No se pudo guardar el fondo.");
    let name = format!("fondo-{id}-{}.bucle", v.fps);
    let dir = animated_bg::download_dir().ok_or(disk)?;
    fs::create_dir_all(&dir).map_err(|_| disk)?;
    crate::guard::contact(super::BASE, t!("Fondos"));
    let mut response = client
        .get(format!("{}{ROOT}/{name}", super::BASE))
        .send()
        .await
        .map_err(|_| error)?;
    if response.status() != reqwest::StatusCode::OK
        || response
            .content_length()
            .is_some_and(|len| len != v.file.bytes as u64)
    {
        return Err(error);
    }
    let prefix = if temporary { "vista" } else { "instalar" };
    let path = dir.join(format!(
        ".{prefix}-{name}-{}-{epoch}.part",
        std::process::id()
    ));
    let file = fs::File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|_| disk)?;
    let tmp = Partial(path);
    let mut out = file;
    let mut ctx = digest::Context::new(&digest::SHA256);
    let mut size = 0usize;
    while let Some(chunk) = response.chunk().await.map_err(|_| error)? {
        size = size.saturating_add(chunk.len());
        super::check_size(size, v.file.bytes)?;
        ctx.update(&chunk);
        out.write_all(&chunk).map_err(|_| disk)?;
    }
    let sha: String = ctx
        .finish()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    v.file.check(size, &sha)?;
    Ok((out, tmp))
}
async fn install(client: &reqwest::Client, id: u8, v: Variant, epoch: u64) -> Result<Loaded> {
    let disk = t!("No se pudo guardar el fondo.");
    let dir = animated_bg::download_dir().ok_or(disk)?;
    let (out, tmp) = transfer(client, id, &v, epoch, false).await?;
    out.sync_all().map_err(|_| disk)?;
    drop(out);
    let local = format!("galeria-{id}-{}-{}.bucle", v.fps, &v.file.sha256[..16]);
    fs::rename(&tmp.0, dir.join(&local)).map_err(|_| disk)?;
    Ok(Loaded::Installed(local, v.fps))
}
fn client() -> Result<reqwest::Client> {
    crate::tls::client()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(90))
        .build()
        .map_err(|_| t!("No se pudo iniciar HTTPS."))
}
async fn load(item: Option<(u8, Variant)>, epoch: u64) -> Result<Loaded> {
    let client = client()?;
    if let Some((id, v)) = item {
        return install(&client, id, v, epoch).await;
    }
    let body = fetch(&client, &format!("{ROOT}/catalogo.json"), MAX).await?;
    let sig = fetch(&client, &format!("{ROOT}/catalogo.json.sig"), 128).await?;
    authenticate(&body, &sig)?;
    let c = parse(&body)?;
    let previous = crate::prefs::read("galeria-serie.ini")
        .and_then(|n| n.parse().ok())
        .unwrap_or(0u64);
    if c.serie < previous {
        return Err(t!("La versión de la galería es anterior a la instalada."));
    }
    let mut previews = Vec::new();
    for e in &c.fondos {
        let bytes =
            fetch_bytes(&client, &format!("{ROOT}/fondo-{}.jpg", e.id), e.mini.bytes).await?;
        e.mini.check(bytes.len(), &hash(&bytes))?;
        previews.push(crate::images::decode(&bytes, 160, 90).map_err(|_| t!("Miniatura dañada."))?);
    }
    crate::prefs::save("galeria-serie.ini", &c.serie.to_string());
    Ok(Loaded::Index(c, previews))
}

thread_local! {
    static INDEX: RefCell<Option<Catalog>> = const { RefCell::new(None) };
    static CANCEL: Cell<Option<tokio::sync::oneshot::Sender<()>>> = const { Cell::new(None) };
    static EPOCH: Cell<u64> = const { Cell::new(0) };
}
fn display(w: &AppWindow, loaded: Loaded) -> Result<()> {
    let g = w.global::<Gallery>();
    match loaded {
        Loaded::Index(c, pixels) => {
            let rows: Vec<_> = c
                .fondos
                .iter()
                .zip(pixels)
                .map(|(e, p)| {
                    let sizes: Vec<slint::SharedString> = e
                        .variantes
                        .iter()
                        .map(|v| {
                            format!("{:.1} MB", v.file.bytes as f64 / 1048576.)
                                .replace('.', ",")
                                .into()
                        })
                        .collect();
                    GalleryRow {
                        number: e.id.into(),
                        preview: p.image(),
                        sizes: ModelRc::new(VecModel::from(sizes)),
                    }
                })
                .collect();
            INDEX.replace(Some(c));
            g.set_rows(ModelRc::new(VecModel::from(rows)));
            g.set_status(t!("Firma y miniaturas verificadas.").into());
        }
        Loaded::Installed(name, fps) => {
            animated_bg::apply_download(w, &name, fps)
                .map_err(|_| t!("No se pudo aplicar el fondo."))?;
            g.set_status(t!("Fondo verificado y aplicado.").into());
        }
    }
    Ok(())
}
fn start(w: &AppWindow, id: i32, index: i32) -> Result<()> {
    let g = w.global::<Gallery>();
    if g.get_busy() {
        return Ok(());
    }
    let item = if id == 0 {
        None
    } else {
        Some(
            INDEX
                .with_borrow(|c| {
                    let e = c.as_ref()?.fondos.iter().find(|e| i32::from(e.id) == id)?;
                    Some((e.id, e.variantes.get(index as usize)?.clone()))
                })
                .ok_or(t!("Vuelve a abrir la galería."))?,
        )
    };
    let epoch = EPOCH.get();
    let weak = w.as_weak();
    let (cancel, stop) = tokio::sync::oneshot::channel::<()>();
    let error = t!("No se pudo iniciar la descarga.");
    std::thread::Builder::new()
        .name("galería".into())
        .spawn(move || {
            let result = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|_| error)
                .and_then(|rt| {
                    rt.block_on(async {
                        tokio::select! {
                            biased;
                            _ = stop => Err(t!("Descarga cancelada.")),
                            data = load(item, epoch) => data,
                        }
                    })
                });
            let _ = weak.upgrade_in_event_loop(move |w| {
                let s = w.global::<Settings>();
                if EPOCH.get() != epoch || !s.get_shown() || s.get_page() != 5 {
                    return;
                }
                CANCEL.set(None);
                let g = w.global::<Gallery>();
                g.set_downloading(false);
                g.set_busy(false);
                if let Err(e) = result.and_then(|r| display(&w, r)) {
                    g.set_status(e.into());
                }
            });
        })
        .map_err(|_| error)?;
    CANCEL.set(Some(cancel));
    preview::stop(w);
    g.set_downloading(id != 0);
    g.set_busy(true);
    g.set_status(t!("Descargando y verificando…").into());
    Ok(())
}
pub(crate) fn connect(w: &AppWindow) {
    preview::connect(w);
    let g = w.global::<Gallery>();
    let weak = w.as_weak();
    g.on_close(move || {
        EPOCH.set(EPOCH.get().wrapping_add(1));
        CANCEL.set(None);
        INDEX.take();
        if let Some(w) = weak.upgrade() {
            preview::stop(&w);
            let g = w.global::<Gallery>();
            g.set_rows(ModelRc::default());
            g.set_status("".into());
            g.set_busy(false);
            g.set_downloading(false);
        }
    });
    let weak = w.as_weak();
    g.on_request(move |id, i| {
        if let Some(w) = weak.upgrade()
            && let Err(e) = start(&w, id, i)
        {
            w.global::<Gallery>().set_status(e.into());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use ring::signature::{Ed25519KeyPair, KeyPair};
    #[test]
    fn catalog_limits_signature_and_hash() {
        let sha = hash(b"ok");
        let variants: Vec<_> = RATES
            .iter()
            .map(|fps| serde_json::json!({"fps":fps,"bytes":2,"sha256":sha}))
            .collect();
        let mut data = serde_json::json!({"serie":1,"fondos":[{"id":2,"mini":{"bytes":2,"sha256":sha},"variantes":variants}]});
        let body = data.to_string();
        let key = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).unwrap();
        let pair = Ed25519KeyPair::from_pkcs8(key.as_ref()).unwrap();
        let public = super::super::B64.encode(pair.public_key());
        let sig = super::super::B64.encode(pair.sign(body.as_bytes()));
        assert!(super::super::authenticate_with(&body, &sig, &public).is_ok());
        assert!(super::super::authenticate_with(&format!("{body} "), &sig, &public).is_err());
        let c = parse(&body).unwrap();
        let f = &c.fondos[0].variantes[0].file;
        assert!(f.check(2, &sha).is_ok());
        assert!(f.check(2, &hash(b"no")).is_err());
        assert!(f.check(1, &sha).is_err());
        assert!(authenticate(super::super::BODY, super::super::SIG).is_ok());
        assert!(authenticate(&body, super::super::SIG).is_err());
        data["fondos"][0]["variantes"][1]["bytes"] = (MAX_LOOP + 1).into();
        assert!(parse(&data.to_string()).is_err());
        data["fondos"][0]["variantes"][1]["bytes"] = 2.into();
        data["fondos"][0]["variantes"][1]["fps"] = 15.into();
        assert!(parse(&data.to_string()).is_err());
    }
}
