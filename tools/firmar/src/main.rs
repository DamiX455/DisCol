//! Firma una versión de DisCol para el actualizador (crates/app/src/updater.rs).
//!
//! - `firmar clave`: crea la clave si no existe y escribe la parte pública
//!   en `crates/app/res/actualizaciones.pub`.
//! - `firmar version <instalador.exe> <versión> <novedades.txt> <salida>`:
//!   escribe el archivo `version.txt` que se publica junto al instalador.
//!
//! La clave privada vive solo en el Administrador de credenciales de Windows
//! de quien publica (`firma.discol`). Nunca se imprime ni se guarda en disco.
//! Si se pierde, las copias instaladas dejan de aceptar versiones nuevas.
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ring::{
    digest,
    rand::SystemRandom,
    signature::{Ed25519KeyPair, KeyPair},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn entry() -> Result<keyring::Entry> {
    Ok(keyring::Entry::new("discol", "firma")?)
}

// Firma los bytes exactos que sirve GitHub. Una credencial independiente
// impide que una firma de catálogo autorice una actualización del programa.
fn catalogo(fondos: Option<&str>) -> Result<()> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../catalogo-plugins");
    let public = root.join("catalogo.pub");
    let root = fondos.map(std::path::PathBuf::from).unwrap_or(root);
    let path = root.join("catalogo.json");
    let mut catalog: serde_json::Value = serde_json::from_slice(&std::fs::read(&path)?)?;
    catalog["serie"] = catalog["serie"]
        .as_u64()
        .and_then(|n| n.checked_add(1))
        .ok_or("serie inválida")?
        .into();
    if fondos.is_some() {
        if !public.try_exists()? || !catalog["fondos"].is_array() {
            return Err("faltan la clave pública de la tienda o los fondos".into());
        }
    } else {
        for row in catalog["items"]
            .as_array_mut()
            .ok_or("faltan los plugins")?
        {
            let source = if row["tipo"] == "nativo" {
                let module = match row["fuente"].as_str() {
                    Some(name @ ("ports.rs" | "registry.rs")) => name,
                    _ => return Err("módulo nativo desconocido".into()),
                };
                root.join("../crates/app/src/plugins").join(module)
            } else {
                let file = row["archivo"].as_str().ok_or("falta el archivo")?;
                if !file.split('/').all(|s| {
                    !s.is_empty()
                        && s != "."
                        && s != ".."
                        && s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                }) {
                    return Err("ruta no válida".into());
                }
                root.join("../plugins-ejemplo").join(file)
            };
            let bytes = std::fs::read(source)?;
            let hash = digest::digest(&digest::SHA256, &bytes);
            row["sha256"] = hash
                .as_ref()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
                .into();
        }
    }
    let mut data = serde_json::to_vec_pretty(&catalog)?;
    data.push(b'\n');
    let key = keyring::Entry::new("discol", "catalogo")?;
    let secret = zeroize::Zeroizing::new(match key.get_secret() {
        Ok(bytes) => bytes,
        Err(keyring::Error::NoEntry) if !public.try_exists()? => {
            let doc = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
                .map_err(|_| "no se pudo crear la clave")?;
            key.set_secret(doc.as_ref())?;
            doc.as_ref().to_vec()
        }
        Err(keyring::Error::NoEntry) => {
            return Err(
                "falta la credencial original de catálogo; no se sustituirá la clave pública"
                    .into(),
            );
        }
        Err(e) => return Err(e.into()),
    });
    let pair = Ed25519KeyPair::from_pkcs8(&secret).map_err(|_| "clave de catálogo dañada")?;
    let encoded = B64.encode(pair.public_key());
    if public.try_exists()? && std::fs::read_to_string(&public)?.trim() != encoded {
        return Err("la clave de catálogo no coincide".into());
    }
    if fondos.is_none() {
        std::fs::write(public, encoded)?;
    }
    std::fs::write(path, &data)?;
    std::fs::write(root.join("catalogo.json.sig"), B64.encode(pair.sign(&data)))?;
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        ["catalogo"] => catalogo(None)?,
        ["fondos", dir] => catalogo(Some(dir))?,
        ["clave"] => {
            let secret = zeroize::Zeroizing::new(match entry()?.get_secret() {
                Ok(s) => s,
                // Solo si no hay ninguna: cualquier otro error no la pisa.
                Err(keyring::Error::NoEntry) => {
                    let new = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
                        .map_err(|_| "no se pudo crear la clave")?;
                    entry()?.set_secret(new.as_ref())?;
                    new.as_ref().to_vec()
                }
                Err(e) => return Err(e.into()),
            });
            let pair = Ed25519KeyPair::from_pkcs8(&secret).map_err(|_| "clave dañada")?;
            let path = concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../crates/app/res/actualizaciones.pub"
            );
            std::fs::write(path, pair.public_key().as_ref())?;
            println!("clave pública: {}", B64.encode(pair.public_key()));
        }
        ["version", installer, version, notes, out] => {
            let bytes = std::fs::read(installer)?;
            let hash = digest::digest(&digest::SHA256, &bytes);
            let body = serde_json::json!({
                "version": version,
                "size": bytes.len(),
                "sha256": B64.encode(hash),
                "notes": std::fs::read_to_string(notes)?.trim(),
            })
            .to_string();
            let secret = zeroize::Zeroizing::new(entry()?.get_secret()?);
            let pair = Ed25519KeyPair::from_pkcs8(&secret)
                .map_err(|_| "clave dañada")?;
            let sig = B64.encode(pair.sign(body.as_bytes()));
            std::fs::write(out, format!("{sig}\n{body}"))?;
            println!("firmada la versión {version}");
        }
        _ => return Err("uso: firmar catalogo | firmar fondos <carpeta> | firmar clave | firmar version <exe> <versión> <novedades> <salida>".into()),
    }
    Ok(())
}
