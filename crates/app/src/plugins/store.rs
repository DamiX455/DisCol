//! Catálogo firmado. El único estado persistente de red es un sobre en disco.
use super::{
    activate,
    config::{self, Config, Manifest, Result},
    panel::{feedback, page},
    registry, themes,
};
use crate::{AppWindow, PluginShop, Settings, ShopItem};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ring::{digest, signature};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::{fs, path::PathBuf, time::Duration};

const BASE: &str = "https://raw.githubusercontent.com/DamiX455/DisCol/main/";
const MAX: usize = 64 * 1024;
const PUBLIC: &str = include_str!("../../../../catalogo-plugins/catalogo.pub");
const BODY: &str = include_str!("../../../../catalogo-plugins/catalogo.json");
const SIG: &str = include_str!("../../../../catalogo-plugins/catalogo.json.sig");

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Item {
    id: String,
    nombre: String,
    descripcion: String,
    autor: String,
    version: String,
    tipo: String,
    permiso: String,
    minima: String,
    #[serde(default)]
    archivo: String,
    #[serde(default)]
    sha256: String,
    #[serde(default)]
    fuente: String,
}

fn version(s: &str) -> Option<[u32; 3]> {
    let mut parts = s.split('.');
    let mut out = [0; 3];
    for n in &mut out {
        let part = parts.next()?;
        if !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *n = part.parse().ok()?;
    }
    parts.next().is_none().then_some(out)
}
fn compatible(min: &str, current: &str) -> bool {
    matches!((version(min),version(current)),(Some(a),Some(b)) if a<=b)
}
fn check_size(size: usize, max: usize) -> Result<()> {
    if size > max {
        Err(t!("La descarga supera el tamaño permitido."))
    } else {
        Ok(())
    }
}
fn hash(bytes: &[u8]) -> String {
    digest::digest(&digest::SHA256, bytes)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

impl Item {
    fn valid(&self) -> bool {
        let short =
            |s: &str| !s.trim().is_empty() && s.len() <= 256 && !s.chars().any(char::is_control);
        if !config::identifier(&self.id)
            || ["fakenitro", "messagelogger"].contains(&self.id.to_ascii_lowercase().as_str())
            || ![
                &self.nombre,
                &self.descripcion,
                &self.autor,
                &self.permiso,
                &self.version,
            ]
            .into_iter()
            .all(|s| short(s))
            || self.version.len() > 32
            || version(&self.minima).is_none()
        {
            return false;
        }
        if self.tipo == "nativo" {
            // Los nativos no descargan código. El hash identifica el módulo
            // fuente auditado al publicar el catálogo.
            return self.archivo.is_empty()
                && self.nombre == self.id
                && matches!(self.fuente.as_str(), "ports.rs" | "registry.rs")
                && self.sha256.len() == 64
                && self.sha256.bytes().all(|b| b.is_ascii_hexdigit());
        }
        self.fuente.is_empty()
            && self.sha256.len() == 64
            && self.sha256.bytes().all(|b| b.is_ascii_hexdigit())
            && registry::find(&self.id).is_none()
            && self.archivo.len() <= 128
            && self.archivo.split('/').all(|s| {
                !s.is_empty()
                    && !s.starts_with('.')
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            })
            && match self.tipo.as_str() {
                "declarativo" => {
                    self.archivo.ends_with(".json")
                        && matches!(self.permiso.as_str(), "command" | "row")
                }
                "tema" => self.archivo.ends_with(".css") && self.permiso == "Colores locales",
                _ => false,
            }
    }

    fn supported(&self) -> bool {
        compatible(&self.minima, env!("CARGO_PKG_VERSION"))
            && (self.tipo != "nativo" || registry::find(&self.id).is_some())
    }
    fn limit(&self) -> usize {
        if self.tipo == "tema" { MAX } else { 8192 }
    }

    fn installed<'a>(&'a self, c: &'a Config) -> Option<&'a str> {
        match self.tipo.as_str() {
            "nativo" => c.enabled(&self.id).then_some(self.version.as_str()),
            "tema" => c
                .store_theme
                .as_ref()
                .filter(|(id, _, _)| id == &self.id)
                .map(|(_, v, _)| v.as_str()),
            _ => c
                .installed
                .iter()
                .find(|m| m.name == self.id)
                .map(|m| m.version.as_str()),
        }
    }
    fn row(&self, c: &Config) -> ShopItem {
        let v = self.installed(c);
        ShopItem {
            code: self.id.as_str().into(),
            name: self.nombre.as_str().into(),
            description: self.descripcion.as_str().into(),
            author: self.autor.as_str().into(),
            release: self.version.as_str().into(),
            category: self.tipo.as_str().into(),
            permission: match self.permiso.as_str() {
                "command" => t!("Sustituir un comando al enviar"),
                "row" => t!("Etiquetar mensajes visibles"),
                other => other,
            }
            .into(),
            minimum: self.minima.as_str().into(),
            supported: self.supported(),
            installed: v.is_some(),
            update: v.is_some_and(|old| old != self.version.as_str()),
        }
    }
    fn apply(&self, c: &mut Config, bytes: &[u8]) -> Result<()> {
        if !self.supported() {
            return Err(t!("Actualiza DisCol para instalar este elemento."));
        }
        check_size(bytes.len(), self.limit())?;
        if hash(bytes) != self.sha256 {
            return Err(t!("El archivo no coincide con el hash firmado."));
        }
        let bad = t!("El archivo no coincide con la ficha firmada.");
        match self.tipo.as_str() {
            "declarativo" => {
                let m: Manifest = serde_json::from_slice(bytes).map_err(|_| bad)?;
                m.check()?;
                if m.name != self.id
                    || m.author != self.autor
                    || m.version != self.version
                    || m.permissions[0] != self.permiso
                {
                    return Err(bad);
                }
                if let Some(old) = c.installed.iter_mut().find(|x| x.name == m.name) {
                    *old = m;
                } else {
                    c.install(m)?;
                }
                // Incluso una actualización debe revisarse antes de ejecutarse.
                c.plugins.remove(&self.id);
            }
            "tema" => {
                let colors = themes::normalize(std::str::from_utf8(bytes).map_err(|_| bad)?)?;
                if colors.is_empty() {
                    return Err(bad);
                }
                let previous = c
                    .store_theme
                    .take()
                    .map_or_else(|| std::mem::take(&mut c.css), |(_, _, css)| css);
                c.store_theme = Some((self.id.clone(), self.version.clone(), previous));
                c.css = colors;
            }
            _ => return Err(bad),
        }
        Ok(())
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    serie: u64,
    #[serde(default)]
    phishing: Option<Vec<String>>,
    items: Vec<Item>,
}
fn parse(body: &str) -> Result<Catalog> {
    check_size(body.len(), MAX)?;
    let bad = t!("Catálogo de plugins inválido.");
    let catalog: Catalog = serde_json::from_str(body).map_err(|_| bad)?;
    let items = &catalog.items;
    if catalog
        .phishing
        .as_ref()
        .is_some_and(|list| list.len() > 1024 || !list.iter().all(|d| valid_domain(d)))
        || items.is_empty()
        || items.len() > 128
        || items
            .iter()
            .enumerate()
            .any(|(i, p)| !p.valid() || items[..i].iter().any(|q| p.id.eq_ignore_ascii_case(&q.id)))
    {
        return Err(bad);
    }
    Ok(catalog)
}
fn verify(body: &str, sig: &str) -> Result<Catalog> {
    authenticate(body, sig)?;
    parse(body)
}
fn authenticate(body: &str, sig: &str) -> Result<()> {
    authenticate_with(body, sig, PUBLIC)
}
fn authenticate_with(body: &str, sig: &str, public: &str) -> Result<()> {
    check_size(body.len(), MAX)?;
    check_size(sig.len(), 128)?;
    let err = t!("Firma de catálogo inválida.");
    let public = B64.decode(public.trim()).map_err(|_| err)?;
    let raw = B64.decode(sig.trim()).map_err(|_| err)?;
    signature::UnparsedPublicKey::new(&signature::ED25519, public)
        .verify(body.as_bytes(), &raw)
        .map_err(|_| err)?;
    Ok(())
}
fn cache() -> Result<PathBuf> {
    Ok(config::path()?.with_file_name("catalogo-firmado.txt"))
}
fn newest(built: Catalog, cached: Option<Catalog>) -> Catalog {
    cached.filter(|c| c.serie > built.serie).unwrap_or(built)
}
fn current() -> Result<Catalog> {
    let cached = cache()
        .ok()
        .and_then(|path| config::read(&path, MAX + 129).ok())
        .and_then(|data| {
            let (sig, body) = data.split_once('\n')?;
            verify(body, sig).ok()
        });
    Ok(newest(verify(BODY, SIG)?, cached))
}
fn valid_domain(domain: &str) -> bool {
    domain.len() <= 253
        && domain.contains('.')
        && domain.split('.').all(|part| {
            (1..=63).contains(&part.len())
                && !part.starts_with('-')
                && !part.ends_with('-')
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

/// Solo del catálogo local verificado. Nunca recibe la dirección que se va a abrir.
pub(crate) fn phishing_domains() -> Option<Vec<String>> {
    current().ok()?.phishing
}

fn local() -> Result<Vec<Item>> {
    Ok(current()?.items)
}
fn save_catalog(body: &str, sig: &str) -> Result<()> {
    let serie = verify(body, sig)?.serie;
    let current = current()?.serie;
    if serie < current {
        return Err(t!("Catálogo de plugins inválido."));
    }
    if serie == current {
        return Ok(());
    }
    let path = cache()?;
    let tmp = path.with_extension("tmp");
    fs::create_dir_all(path.parent().unwrap())
        .and_then(|_| fs::write(&tmp, format!("{}\n{body}", sig.trim())))
        .and_then(|_| fs::rename(tmp, path))
        .map_err(|_| t!("No se pudo guardar el catálogo."))
}
async fn fetch(client: &reqwest::Client, path: &str, max: usize) -> Result<String> {
    String::from_utf8(fetch_bytes(client, path, max).await?)
        .map_err(|_| t!("Texto de catálogo inválido."))
}
async fn fetch_bytes(client: &reqwest::Client, path: &str, max: usize) -> Result<Vec<u8>> {
    let error = t!("No se pudo descargar el archivo de GitHub.");
    crate::guard::contact(BASE, t!("Complementos"));
    let mut response = client
        .get(format!("{BASE}{path}"))
        .send()
        .await
        .map_err(|_| error)?;
    if response.status() != reqwest::StatusCode::OK {
        return Err(error);
    }
    if let Some(len) = response.content_length() {
        check_size(usize::try_from(len).unwrap_or(usize::MAX), max)?;
    }
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| error)? {
        check_size(data.len().saturating_add(chunk.len()), max)?;
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}

enum Download {
    Catalog(String, String),
    File(Box<Item>, String),
}
async fn download(item: Option<Item>) -> Result<Download> {
    let client = crate::tls::client()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(12))
        .build()
        .map_err(|_| t!("No se pudo iniciar HTTPS."))?;
    if let Some(p) = item {
        let text = fetch(
            &client,
            &format!("plugins-ejemplo/{}", p.archivo),
            p.limit(),
        )
        .await?;
        Ok(Download::File(Box::new(p), text))
    } else {
        let body = fetch(&client, "catalogo-plugins/catalogo.json", MAX).await?;
        let sig = fetch(&client, "catalogo-plugins/catalogo.json.sig", 128).await?;
        Ok(Download::Catalog(body, sig))
    }
}

// Soltar el emisor cancela la petición sin temporizadores de sondeo.
thread_local! {
    static CANCEL: std::cell::Cell<Option<tokio::sync::oneshot::Sender<()>>> = const { std::cell::Cell::new(None) };
}

pub(super) fn close(w: &AppWindow) {
    CANCEL.set(None);
    let shop = w.global::<PluginShop>();
    shop.set_items(ModelRc::default());
    shop.set_busy(false);
    shop.set_epoch(shop.get_epoch().wrapping_add(1));
}
fn show(w: &AppWindow, c: &Config) -> Result<()> {
    let rows = local()?.iter().map(|p| p.row(c)).collect::<Vec<_>>();
    w.global::<PluginShop>()
        .set_items(ModelRc::new(VecModel::from(rows)));
    Ok(())
}
fn start(w: &AppWindow, defaults: &[slint::Color], item: Option<Item>) -> Result<()> {
    let weak = w.as_weak();
    let defaults = defaults.to_vec();
    let shop = w.global::<PluginShop>();
    let epoch = shop.get_epoch();
    let (cancel, stop) = tokio::sync::oneshot::channel::<()>();
    let error = t!("No se pudo iniciar la descarga.");
    std::thread::Builder::new()
        .name("tienda".into())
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
                            result = download(item) => result,
                        }
                    })
                });
            let _ = weak.upgrade_in_event_loop(move |w| {
                let shop = w.global::<PluginShop>();
                let s = w.global::<Settings>();
                if epoch != shop.get_epoch() || !s.get_shown() || s.get_page() != 10 {
                    return;
                }
                CANCEL.set(None);
                shop.set_busy(false);
                let finish = || -> Result<()> {
                    let mut cfg = Config::load()?;
                    let msg = match result? {
                        Download::Catalog(body, sig) => {
                            save_catalog(&body, &sig)?;
                            t!("Catálogo actualizado y firma verificada.")
                        }
                        Download::File(p, text) => {
                            p.apply(&mut cfg, text.as_bytes())?;
                            cfg.save()?;
                            page(&w, &cfg, &defaults);
                            activate(cfg.clone().runtime());
                            s.invoke_action("store-refresh".into(), "".into(), "".into());
                            if p.tipo == "tema" {
                                t!("Tema aplicado.")
                            } else {
                                t!("Revisa el permiso y activa el plugin en Todos.")
                            }
                        }
                    };
                    show(&w, &cfg)?;
                    feedback(&s, msg, false);
                    Ok(())
                };
                if let Err(e) = finish() {
                    feedback(&s, e, true);
                }
            });
        })
        .map_err(|_| error)?;
    CANCEL.set(Some(cancel));
    shop.set_busy(true);
    feedback(
        &w.global::<Settings>(),
        t!("Descargando desde GitHub…"),
        false,
    );
    Ok(())
}

pub(super) fn action(
    w: &AppWindow,
    defaults: &[slint::Color],
    op: &str,
    id: &str,
    refresh: &dyn Fn(),
) -> Result<()> {
    let shop = w.global::<PluginShop>();
    let s = w.global::<Settings>();
    if op == "close" {
        close(w);
        feedback(&s, "", false);
        return Ok(());
    }
    let mut c = Config::load()?;
    if op == "open" {
        shop.set_items(ModelRc::default());
        feedback(&s, "", false);
        return show(w, &c);
    }
    if shop.get_busy() {
        return Ok(());
    }
    if op == "sync" {
        return start(w, defaults, None);
    }
    let p = local()?
        .into_iter()
        .find(|p| p.id == id)
        .ok_or(t!("Elemento desconocido."))?;
    match op {
        "install" if !p.supported() => {
            return Err(t!("Actualiza DisCol para instalar este elemento."));
        }
        "install" if p.tipo == "nativo" => c.plugins.entry(p.id).or_default().enabled = true,
        "install" => return start(w, defaults, Some(p)),
        "remove" if p.installed(&c).is_some() => match p.tipo.as_str() {
            "tema" => c.css = c.store_theme.take().unwrap().2,
            "nativo" => c.plugins.entry(p.id).or_default().enabled = false,
            _ => {
                c.installed.retain(|m| m.name != id);
                c.plugins.remove(id);
            }
        },
        _ => return Err(t!("Acción de tienda inválida.")),
    }
    c.save()?;
    page(w, &c, defaults);
    let shown = show(w, &c);
    activate(c.runtime());
    refresh();
    shown?;
    feedback(&s, t!("Cambios guardados."), false);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    const RUST: &[u8] = include_bytes!("../../../../plugins-ejemplo/rust.json");
    const SALUDO: &[u8] = include_bytes!("../../../../plugins-ejemplo/saludo/manifest.json");
    const NOCHE: &[u8] = include_bytes!("../../../../plugins-ejemplo/noche.css");

    #[test]
    fn shipped_signature_and_registry() {
        let entries = verify(BODY, SIG).unwrap().items;
        for p in entries.iter().filter(|p| p.tipo == "nativo") {
            let bytes: &[u8] = match p.fuente.as_str() {
                "ports.rs" => include_bytes!("ports.rs"),
                "registry.rs" => include_bytes!("registry.rs"),
                _ => panic!("módulo de plugin desconocido"),
            };
            assert_eq!(hash(bytes), p.sha256);
        }
        assert!(verify(&format!("{BODY} "), SIG).is_err());
        assert!(verify(BODY, &B64.encode([0u8; 64])).is_err());
        let cfg = Config::default();
        for p in registry::REGISTRY.iter().filter(|p| p.name != "FakeNitro") {
            assert!(entries.iter().any(|x| x.tipo == "nativo" && x.id == p.name));
            assert!(!cfg.enabled(p.name));
        }
        assert!(entries.iter().all(|x| x.supported()));
    }
    #[test]
    fn only_the_right_key_signs() {
        use ring::signature::{Ed25519KeyPair, KeyPair};
        let key = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).unwrap();
        let pair = Ed25519KeyPair::from_pkcs8(key.as_ref()).unwrap();
        let public = B64.encode(pair.public_key());
        let sig = B64.encode(pair.sign(BODY.as_bytes()));
        assert!(authenticate_with(BODY, &sig, &public).is_ok());
        assert!(authenticate_with(&format!("{BODY} "), &sig, &public).is_err());
        assert!(authenticate(BODY, &sig).is_err());
        assert!(authenticate(BODY, SIG).is_ok());
    }
    #[test]
    fn rollback_and_damaged_cache() {
        let built = || verify(BODY, SIG).unwrap();
        let n = built().serie;
        let mut older = built();
        older.serie = n - 1;
        assert_eq!(newest(built(), Some(older)).serie, n);
        let mut later = built();
        later.serie = n + 1;
        assert_eq!(newest(built(), Some(later)).serie, n + 1);
        assert_eq!(newest(built(), verify("broken", SIG).ok()).serie, n);
    }
    #[test]
    fn phishing_list_requires_a_valid_signature_and_bare_domains() {
        let mut body: serde_json::Value = serde_json::from_str(BODY).unwrap();
        body["phishing"] = serde_json::json!(["alerta.example"]);
        let changed = body.to_string();
        assert_eq!(
            parse(&changed).unwrap().phishing.unwrap(),
            ["alerta.example"]
        );
        assert!(verify(&changed, SIG).is_err());
        for bad in [
            "com",
            "a..example",
            "x.example/path",
            "https://x.example",
            "*.example",
            "-a.example",
        ] {
            body["phishing"] = serde_json::json!([bad]);
            assert!(parse(&body.to_string()).is_err());
        }
    }
    #[test]
    fn bad_catalog() {
        for body in ["", "[]", "null", "[{}]", "{", "[1]"] {
            assert!(parse(body).is_err());
        }
        let mut catalog: serde_json::Value = serde_json::from_str(BODY).unwrap();
        let rows = catalog["items"].as_array_mut().unwrap();
        rows.push(rows[0].clone());
        assert!(parse(&serde_json::to_string(&catalog).unwrap()).is_err());
        assert!(parse(&BODY.replace("rust.json", "../rust.json")).is_err());
        assert!(parse(&BODY.replace("Noche", "FakeNitro")).is_err());
        assert!(parse(&BODY.replace("nativo", "script")).is_err());
    }
    #[test]
    fn numeric_minimum_and_boundaries() {
        assert!(compatible("0.3.1", "0.3.1"));
        assert!(compatible("0.3.9", "0.3.10"));
        assert!(!compatible("0.10.0", "0.9.9"));
        for min in ["1.1", "1.-1.0", "1.0.0.0", "abc"] {
            assert!(!compatible(min, "2.0.0"));
        }
        assert!(check_size(MAX, MAX).is_ok());
        assert!(check_size(MAX + 1, MAX).is_err());
        assert!(verify(&"x".repeat(MAX + 1), SIG).is_err());
        assert!(verify(BODY, &"x".repeat(129)).is_err());
    }
    #[test]
    fn wrong_hash_permission_version_and_size_never_install() {
        let mut p = parse(BODY)
            .unwrap()
            .items
            .into_iter()
            .find(|p| p.id == "MarcarRust")
            .unwrap();
        let mut c = Config::default();
        assert!(p.apply(&mut c, SALUDO).is_err());
        assert!(p.apply(&mut c, &[0; 8193]).is_err());
        p.minima = "999.0.0".into();
        assert!(p.apply(&mut c, RUST).is_err());
        p.minima = "0.3.1".into();
        p.permiso = "command".into();
        assert!(p.apply(&mut c, RUST).is_err());
        assert!(c.installed.is_empty());
    }
    #[test]
    fn examples_and_upgrades() {
        let mut c = Config {
            css: "--background-primary: #ffffff;".into(),
            ..Default::default()
        };
        for p in verify(BODY, SIG)
            .unwrap()
            .items
            .iter()
            .filter(|x| x.tipo != "nativo")
        {
            let data = match p.archivo.as_str() {
                "rust.json" => RUST,
                "saludo/manifest.json" => SALUDO,
                "noche.css" => NOCHE,
                _ => panic!("falta el archivo de prueba"),
            };
            p.apply(&mut c, data).unwrap();
            if p.tipo == "declarativo" {
                c.plugins.entry(p.id.clone()).or_default().enabled = true;
            }
            p.apply(&mut c, data).unwrap();
            assert!(!c.enabled(&p.id));
            assert_eq!(p.installed(&c), Some(p.version.as_str()));
        }
        assert_eq!(c.installed.len(), 2);
        assert!(c.store_theme.as_ref().unwrap().2.contains("#ffffff"));
        assert!(c.runtime().store_theme.is_none());
    }
}
