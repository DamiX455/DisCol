//! Identidad del cliente de escritorio de Discord (super properties).
//!
//! Valores tomados el 2026-12-17 del Discord de escritorio instalado:
//! - client_version: nombre de carpeta `%LOCALAPPDATA%/Discord/app-1.0.9273`
//!   (coincide con `resources/build_info.json`).
//! - Chrome/Electron: cadena embebida en `Discord.exe` (Chrome/152.0.7977.169
//!   Electron/44.12.1).
//! - client_build_number: `buildNumber:"696846"` en la caché web de Discord
//!   (`%APPDATA%/discord/Cache/Cache_Data/f_00000a`).
//! - os_version / system_locale: constantes de esta máquina (Windows 11).

use std::sync::OnceLock;

use base64::Engine;
use serde_json::{Value, json};

pub struct Identity {
    pub user_agent: &'static str,
    pub client_build_number: u32,
    pub client_version: &'static str,
    pub os_version: &'static str,
    pub system_locale: &'static str,
    /// `Some`: se presenta como Discord web en ese navegador (los tokens
    /// copiados del navegador). `None`: cliente de escritorio.
    pub web: Option<WebBrowser>,
}

/// Navegador que imita la identidad web.
pub struct WebBrowser {
    /// `"Chrome"` o `"Edge"`, como lo escribe Discord web.
    pub browser: &'static str,
    /// `"159.0.0.0"`: Chromium solo publica la versión mayor.
    pub browser_version: &'static str,
    /// UUID nuevo en cada arranque, como `client_launch_id` en la web.
    pub launch_id: &'static str,
}

/// Número de compilación de Discord web leído el 2026-12-18
/// (`BUILD_NUMBER` en https://discord.com/app). La app lo vuelve a leer al
/// arrancar; este valor es la reserva sin red.
pub const WEB_BUILD_FALLBACK: u32 = 697750;
/// Versión mayor de Chromium de reserva (Edge 159 instalado el 2026-12-18).
pub const BROWSER_MAJOR_FALLBACK: u32 = 159;

static CURRENT: OnceLock<Identity> = OnceLock::new();

/// Fija la identidad del proceso. Solo vale la primera llamada, antes de
/// cualquier petición; devuelve `false` si ya estaba fijada.
pub fn set_current(id: Identity) -> bool {
    CURRENT.set(id).is_ok()
}

/// `true` una vez fijada (no vuelve a leer la web).
pub fn is_set() -> bool {
    CURRENT.get().is_some()
}

/// Identidad del proceso: la fijada con [`set_current`] o, si no, Discord
/// web en Chrome con los valores de reserva.
pub fn current() -> &'static Identity {
    CURRENT.get_or_init(|| web(false, BROWSER_MAJOR_FALLBACK, WEB_BUILD_FALLBACK, "es-ES"))
}

/// Identidad de Discord web en Windows: Edge (`edge`) o Chrome, con la
/// versión mayor del navegador y el número de compilación de la web. Las
/// cadenas viven todo el proceso (se crea una vez por arranque).
pub fn web(edge: bool, major: u32, build: u32, locale: &str) -> Identity {
    let chrome = format!(
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{major}.0.0.0 Safari/537.36"
    );
    let user_agent = if edge {
        format!("{chrome} Edg/{major}.0.0.0")
    } else {
        chrome
    };
    Identity {
        user_agent: leak(user_agent),
        client_build_number: build,
        client_version: "",
        os_version: "10",
        system_locale: leak(locale.to_owned()),
        web: Some(WebBrowser {
            browser: if edge { "Edge" } else { "Chrome" },
            browser_version: leak(format!("{major}.0.0.0")),
            launch_id: leak(uuid_v4()),
        }),
    }
}

fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

/// UUID v4 sin dependencias: 128 bits de `RandomState` (semilla aleatoria
/// del sistema) mezclados con la hora.
fn uuid_v4() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut bytes = [0u8; 16];
    for (i, chunk) in bytes.chunks_mut(8).enumerate() {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_usize(i);
        h.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0),
        );
        chunk.copy_from_slice(&h.finish().to_le_bytes());
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

pub const DESKTOP: Identity = Identity {
    // ACTUALIZAR: valor sin verificar (2026-12-17)
    user_agent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) discord/1.0.9273 Chrome/152.0.7977.169 Electron/44.12.1 Safari/537.36",
    // ACTUALIZAR: valor sin verificar (2026-12-17)
    client_build_number: 696846,
    client_version: "1.0.9273",
    // ACTUALIZAR: valor sin verificar (2026-12-17)
    os_version: "10.0.26200",
    // ACTUALIZAR: valor sin verificar (2026-12-17)
    system_locale: "es-ES",
    web: None,
};

/// Bits de capacidades que se mandan en el IDENTIFY (op 2). Es el valor del
/// cliente oficial (30717) sin el bit 13 (reacciones en ráfaga como
/// MESSAGE_REACTION_ADD_MANY) ni el bit 14 (estados de voz pasivos como
/// PASSIVE_UPDATE_V2): ninguno de los dos eventos se procesa aquí.
pub const CAPABILITIES: u64 = 6141;

/// Versión de Electron del user-agent de `DESKTOP`.
const BROWSER_VERSION: &str = "44.12.1";

impl Identity {
    pub fn super_properties_json(&self) -> Value {
        if let Some(web) = &self.web {
            // Mismos campos que envía discord.com en el navegador.
            return json!({
                "os": "Windows",
                "browser": web.browser,
                "device": "",
                "device_model_name": "",
                "system_locale": self.system_locale,
                "has_client_mods": false,
                "browser_user_agent": self.user_agent,
                "browser_version": web.browser_version,
                "os_version": self.os_version,
                "referrer": "",
                "referring_domain": "",
                "referrer_current": "",
                "referring_domain_current": "",
                "release_channel": "stable",
                "client_build_number": self.client_build_number,
                "client_event_source": null,
                "client_launch_id": web.launch_id,
            });
        }
        json!({
            "os": "Windows",
            "browser": "Discord Client",
            "release_channel": "stable",
            "client_version": self.client_version,
            "os_version": self.os_version,
            "os_arch": "x64",
            "app_arch": "x64",
            "system_locale": self.system_locale,
            "has_client_mods": false,
            "browser_user_agent": self.user_agent,
            "browser_version": BROWSER_VERSION,
            "client_build_number": self.client_build_number,
            "native_build_number": null,
            "client_event_source": null,
        })
    }

    pub fn super_properties_header(&self) -> String {
        let raw = self.super_properties_json().to_string();
        base64::engine::general_purpose::STANDARD.encode(raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_edge_matches_the_browser() {
        let id = web(true, 159, 697750, "es-ES");
        assert!(
            id.user_agent
                .ends_with("Chrome/159.0.0.0 Safari/537.36 Edg/159.0.0.0")
        );
        let json = id.super_properties_json();
        assert_eq!(json["browser"], "Edge");
        assert_eq!(json["browser_version"], "159.0.0.0");
        assert_eq!(json["os_version"], "10");
        assert_eq!(json["client_build_number"], 697750);
        assert_eq!(json["referring_domain_current"], "");
        assert!(json.get("client_version").is_none());
        assert!(json.get("native_build_number").is_none());
        let launch = json["client_launch_id"].as_str().unwrap();
        assert_eq!(launch.len(), 36);
        assert_eq!(&launch[14..15], "4");
    }

    #[test]
    fn web_chrome_has_no_edge_marker() {
        let id = web(false, 159, 1, "es-ES");
        assert!(!id.user_agent.contains("Edg/"));
        assert_eq!(id.super_properties_json()["browser"], "Chrome");
    }

    #[test]
    fn super_properties_roundtrip() {
        let h = DESKTOP.super_properties_header();
        let raw = base64::engine::general_purpose::STANDARD
            .decode(&h)
            .unwrap();
        let json: Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(json["os"], "Windows");
        assert_eq!(json["browser"], "Discord Client");
        assert_eq!(json["release_channel"], "stable");
        assert_eq!(json["client_build_number"], DESKTOP.client_build_number);
        assert_eq!(json["browser_version"], "44.12.1");
        assert!(json["native_build_number"].is_null());
    }
}
