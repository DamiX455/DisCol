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

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        ["clave"] => {
            let secret = match entry()?.get_secret() {
                Ok(s) => s,
                // Solo si no hay ninguna: cualquier otro error no la pisa.
                Err(keyring::Error::NoEntry) => {
                    let new = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
                        .map_err(|_| "no se pudo crear la clave")?;
                    entry()?.set_secret(new.as_ref())?;
                    new.as_ref().to_vec()
                }
                Err(e) => return Err(e.into()),
            };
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
            let pair = Ed25519KeyPair::from_pkcs8(&entry()?.get_secret()?)
                .map_err(|_| "clave dañada")?;
            let sig = B64.encode(pair.sign(body.as_bytes()));
            std::fs::write(out, format!("{sig}\n{body}"))?;
            println!("firmada la versión {version}");
        }
        _ => return Err("uso: firmar clave | firmar version <exe> <versión> <novedades> <salida>".into()),
    }
    Ok(())
}
