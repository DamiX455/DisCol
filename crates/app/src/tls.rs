//! Una sola configuración TLS para toda la app, con las raíces de Mozilla
//! (`webpki-roots`), las mismas que ya usaba el gateway. La de reqwest por
//! defecto valida con el almacén de certificados de Windows, que carga
//! crypt32 y se queda con unos 3 MB de memoria privada tras la primera
//! petición (medido el 2026-12-19). Como el gateway, la app no acepta las
//! raíces añadidas al sistema (proxys de empresa, antivirus que abren HTTPS).

use std::sync::{Arc, LazyLock};

use rustls::{ClientConfig, RootCertStore};

static CONFIG: LazyLock<Arc<ClientConfig>> = LazyLock::new(|| {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    #[allow(deprecated)]
    let ring = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(ring)
        .with_safe_default_protocol_versions()
        .expect("TLS 1.2 y 1.3 en ring")
        .with_root_certificates(roots)
        .with_no_client_auth();
    Arc::new(config)
});

/// El constructor de clientes HTTP de la app: nunca `reqwest::Client::new`
/// ni `Client::builder`, que cargarían el verificador de Windows.
pub fn client() -> reqwest::ClientBuilder {
    reqwest::Client::builder().tls_backend_preconfigured(ClientConfig::clone(&CONFIG))
}

/// La misma configuración para los WebSocket `wss://`.
pub fn connector() -> tokio_tungstenite::Connector {
    tokio_tungstenite::Connector::Rustls(Arc::clone(&CONFIG))
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_client_uses_the_shared_roots() {
        assert!(super::client().build().is_ok());
        assert!(super::CONFIG.alpn_protocols.is_empty());
        // Ningún módulo construye un cliente por su cuenta.
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut dirs = vec![src];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") && !path.ends_with("tls.rs") {
                    let text = std::fs::read_to_string(&path).unwrap();
                    assert!(
                        !text.contains("reqwest::Client::builder()"),
                        "{} no usa tls::client()",
                        path.display()
                    );
                }
            }
        }
    }
}
