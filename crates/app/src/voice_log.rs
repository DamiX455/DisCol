//! Registro de diagnóstico de la voz en `%LOCALAPPDATA%\DiscordLigero\voz.log`.
//!
//! La app es de ventana y no tiene consola: sin este archivo, el código con
//! el que Discord cierra la voz se perdía. Solo fases, opcodes, modos y
//! códigos de cierre; nunca tokens, ids de sesión, claves ni direcciones IP.
//! Al pasar de [`MAX_BYTES`] se rota a `voz.log.1` (una sola copia).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Tamaño a partir del cual se rota el archivo.
pub const MAX_BYTES: u64 = 256 * 1024;

/// Escribe una línea con la hora (UTC) y la copia en stderr. Los errores de
/// disco se ignoran: el registro nunca puede tumbar una llamada.
pub fn line(text: &str) {
    eprintln!("voz: {text}");
    // Las pruebas y la app falsa no ensucian el registro real.
    if cfg!(any(test, feature = "mock")) {
        return;
    }
    if let Some(path) = path() {
        let _ = append(&path, &stamp(text));
    }
}

fn path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(base).join("DiscordLigero").join("voz.log"))
}

fn stamp(text: &str) -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (h, m, s) = (secs / 3600 % 24, secs / 60 % 60, secs % 60);
    let days = secs / 86_400;
    format!("[día {days} {h:02}:{m:02}:{s:02} UTC] {text}\n")
}

/// Añade `entry` a `path`, rotando antes si el archivo ya es grande.
pub fn append(path: &Path, entry: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if std::fs::metadata(path).is_ok_and(|m| m.len() >= MAX_BYTES) {
        let _ = std::fs::rename(path, path.with_extension("log.1"));
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?
        .write_all(entry.as_bytes())
}

/// Solo el host del endpoint (sin la ruta que añade Discord).
pub fn host(endpoint: &str) -> &str {
    endpoint.split('/').next().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotates_past_the_limit() {
        let dir = std::env::temp_dir().join(format!("voz-log-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("voz.log");
        let chunk = "x".repeat(64 * 1024);
        for _ in 0..5 {
            append(&file, &chunk).unwrap();
        }
        let rotated = dir.join("voz.log.1");
        assert_eq!(std::fs::metadata(&rotated).unwrap().len(), 4 * 64 * 1024);
        assert_eq!(std::fs::metadata(&file).unwrap().len(), 64 * 1024);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn stamp_and_host_keep_secrets_out() {
        assert!(stamp("cierre 4020").ends_with("UTC] cierre 4020\n"));
        assert_eq!(
            host("snam.discord.media:443/900000000000000001"),
            "snam.discord.media:443"
        );
        assert_eq!(host("x.discord.media"), "x.discord.media");
    }
}
