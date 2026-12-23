//! Peticiones HTTP. Todo lo que llega de fuera es hostil: solo https (salvo
//! emisoras), nunca direcciones de la red local, con topes de tamaño, tiempo
//! y redirecciones. Los fallos no llevan la dirección, para que no acabe en
//! un registro.

use std::collections::HashMap;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use lily_proto::{Code, Fault};
use serde::de::DeserializeOwned;
use ureq::config::Config;
use ureq::http::{Response, Uri};
use ureq::tls::{RootCerts, TlsConfig};
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{DefaultConnector, NextTimeout};
use ureq::{Agent, Body};

use crate::out::Out;

/// Sin datos personales ni del equipo.
const AGENT: &str = concat!("DisCol/", env!("CARGO_PKG_VERSION"));

pub type Result<T> = std::result::Result<T, Fault>;

/// Quién pide: las emisoras son las únicas que pueden ir por http.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Secure,
    Radio,
}

pub struct Net {
    secure: Agent,
    radio: Agent,
    /// Servidores que pidieron esperar, y hasta cuándo.
    waits: Mutex<HashMap<String, Instant>>,
    out: Out,
}

/// Resuelve nombres y tira toda dirección que no sea de internet: ni una
/// emisora ni una redirección pueden llevar al router o a este equipo. Se
/// conecta a la misma dirección que se comprobó, así que tampoco vale
/// cambiar el DNS entre medias.
#[derive(Debug, Default)]
struct Guarded {
    inner: DefaultResolver,
    http: bool,
    /// Las pruebas sí hablan con un servidor de este equipo.
    #[cfg(test)]
    local: bool,
}

impl Resolver for Guarded {
    fn resolve(
        &self,
        uri: &Uri,
        config: &Config,
        timeout: NextTimeout,
    ) -> std::result::Result<ResolvedSocketAddrs, ureq::Error> {
        if !matches!(uri.scheme_str(), Some("https")) && !self.http {
            return Err(ureq::Error::HostNotFound);
        }
        let all = self.inner.resolve(uri, config, timeout)?;
        #[cfg(test)]
        if self.local {
            return Ok(all);
        }
        let mut good = self.empty();
        for addr in all.iter().filter(|a| public(a.ip())) {
            good.push(*addr);
        }
        if good.is_empty() {
            return Err(ureq::Error::HostNotFound);
        }
        Ok(good)
    }
}

/// Si es una dirección de internet, y no de la red local ni reservada.
pub fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !(ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_broadcast()
                || ip.is_documentation()
                || ip.is_multicast()
                || a == 0
                || a >= 240
                || (a == 100 && (64..128).contains(&b))
                || (a == 192 && b == 0 && c == 0)
                || (a == 198 && (18..20).contains(&b)))
        }
        IpAddr::V6(ip) => {
            let s = ip.segments();
            // Las que llevan dentro una IPv4: se mira la de dentro.
            let inner =
                |a: u16, b: u16| public(Ipv4Addr::from((u32::from(a) << 16) | u32::from(b)).into());
            if let Some(v4) = ip.to_ipv4_mapped() {
                return public(v4.into());
            }
            match s {
                [0x64, 0xff9b, 0, 0, 0, 0, a, b] => inner(a, b),
                [0x2002, a, b, ..] => inner(a, b),
                // Solo el espacio público (2000::/3), sin Teredo ni ejemplos.
                [a, b, ..] => {
                    ip != Ipv6Addr::LOCALHOST
                        && a & 0xe000 == 0x2000
                        && !(a == 0x2001 && (b == 0 || b == 0xdb8))
                }
            }
        }
    }
}

impl Net {
    pub fn new(out: Out) -> Self {
        // `ring` es ya la criptografía del resto de DisCol; aws-lc, que lo
        // releva por los algoritmos poscuánticos, pesa más y aquí solo se
        // pide música pública.
        #[expect(deprecated)]
        let ring = Arc::new(rustls::crypto::ring::default_provider());
        let tls = TlsConfig::builder()
            .root_certs(RootCerts::WebPki)
            .unversioned_rustls_crypto_provider(ring)
            .build();
        let agent = |http: bool| {
            let config = Config::builder()
                .https_only(!http)
                .tls_config(tls.clone())
                .http_status_as_error(false)
                .proxy(None)
                .max_redirects(5)
                .user_agent(AGENT)
                .timeout_resolve(Some(Duration::from_secs(6)))
                .timeout_connect(Some(Duration::from_secs(8)))
                .timeout_recv_response(Some(Duration::from_secs(12)))
                .timeout_per_read(Some(Duration::from_secs(12)))
                .max_response_header_size(32 * 1024)
                .input_buffer_size(32 * 1024)
                .output_buffer_size(4 * 1024)
                .max_idle_connections(2)
                .max_idle_connections_per_host(1)
                .max_idle_age(Duration::from_secs(20))
                .build();
            let resolver = Guarded {
                http,
                ..Default::default()
            };
            Agent::with_parts(config, DefaultConnector::default(), resolver)
        };
        Self {
            secure: agent(false),
            radio: agent(true),
            waits: Mutex::default(),
            out,
        }
    }

    /// Todo vale por http y contra este equipo.
    #[cfg(test)]
    pub fn local() -> Self {
        let mut net = Self::new(Out::new(std::io::sink()));
        let config = net.radio.config().clone();
        let resolver = Guarded {
            http: true,
            local: true,
            ..Default::default()
        };
        net.radio = Agent::with_parts(config, DefaultConnector::default(), resolver);
        net.secure = net.radio.clone();
        net
    }

    /// Una petición con el cuerpo sin leer. `total` limita también el
    /// cuerpo; sin él, solo cada lectura tiene su tiempo.
    pub fn open(
        &self,
        kind: Kind,
        url: &str,
        headers: &[(&str, &str)],
        total: Option<Duration>,
    ) -> Result<Response<Body>> {
        let host = host(url).ok_or_else(|| Fault::new(Code::Invalid, "Dirección no válida."))?;
        if let Some(until) = self.lock().get(host)
            && *until > Instant::now()
        {
            return Err(busy());
        }
        self.out.contact(host);
        let agent = if kind == Kind::Radio {
            &self.radio
        } else {
            &self.secure
        };
        let mut request = agent.get(url).config().timeout_global(total).build();
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let response = request.call().map_err(|e| fault(&e))?;
        let status = response.status().as_u16();
        match status {
            200..=299 => Ok(response),
            404 | 410 => Err(Fault::new(Code::NotFound, "No se encontró.")),
            416 => Err(Fault::new(Code::Invalid, "Fuera del archivo.")),
            429 | 503 => {
                let seconds = response
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok()?.trim().parse::<u64>().ok())
                    .unwrap_or(5)
                    .clamp(1, 600);
                let mut waits = self.lock();
                waits.retain(|_, until| *until > Instant::now());
                waits.insert(
                    host.to_owned(),
                    Instant::now() + Duration::from_secs(seconds),
                );
                Err(busy())
            }
            _ => Err(Fault::new(
                Code::Network,
                format!("El servicio respondió con el error {status}."),
            )),
        }
    }

    /// Un JSON de `max` bytes como mucho, ya descomprimido. Se lee sobre la
    /// marcha: nunca está entero en memoria.
    pub fn json<T: DeserializeOwned>(&self, url: &str, max: u64) -> Result<T> {
        let response = self.open(
            Kind::Secure,
            url,
            &[("accept", "application/json")],
            Some(Duration::from_secs(12)),
        )?;
        let body = response.into_body().into_with_config().limit(max).reader();
        serde_json::from_reader(std::io::BufReader::with_capacity(8 * 1024, body)).map_err(|e| {
            if e.is_io() {
                Fault::new(
                    Code::Network,
                    "La respuesta se cortó o es demasiado grande.",
                )
            } else {
                Fault::new(
                    Code::Network,
                    "El servicio contestó algo que no se entiende.",
                )
            }
        })
    }

    /// El cuerpo entero, con `max` bytes como mucho.
    pub fn bytes(&self, kind: Kind, url: &str, max: u64) -> Result<Vec<u8>> {
        let response = self.open(kind, url, &[], Some(Duration::from_secs(15)))?;
        let mut data = Vec::new();
        response
            .into_body()
            .into_with_config()
            .limit(max)
            .reader()
            .read_to_end(&mut data)
            .map_err(|_| {
                Fault::new(
                    Code::Network,
                    "La respuesta se cortó o es demasiado grande.",
                )
            })?;
        Ok(data)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Instant>> {
        self.waits.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn busy() -> Fault {
    Fault::new(Code::RateLimited, "El servicio pide esperar un momento.")
}

fn fault(error: &ureq::Error) -> Fault {
    use ureq::Error as E;
    match error {
        E::Timeout(_) => Fault::new(Code::Timeout, "El servicio tardó demasiado."),
        E::Io(e) if e.kind() == std::io::ErrorKind::TimedOut => {
            Fault::new(Code::Timeout, "El servicio tardó demasiado.")
        }
        E::RequireHttpsOnly(_) | E::TooManyRedirects | E::BadUri(_) | E::Http(_) => Fault::new(
            Code::Network,
            "El servicio mandó a una dirección no permitida.",
        ),
        E::Rustls(_) | E::Tls(_) => Fault::new(Code::Network, "La conexión segura falló."),
        _ => Fault::new(Code::Network, "No hay conexión con el servicio."),
    }
}

/// El servidor de una dirección, sin puerto. `None` si trae usuario o no es web.
pub fn host(url: &str) -> Option<&str> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    if authority.contains(['@', '\\']) || authority.is_empty() {
        return None;
    }
    if authority.starts_with('[') {
        return authority.split_once(']').map(|(host, _)| &host[1..]);
    }
    Some(authority.split(':').next().unwrap_or(authority))
}

/// Codifica un trozo de dirección. `/` también, salvo que se diga.
pub fn encode(text: &str, keep_slash: bool) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(text.len() + 8);
    for b in text.bytes() {
        if b.is_ascii_alphanumeric()
            || matches!(b, b'-' | b'_' | b'.' | b'~')
            || (keep_slash && b == b'/')
        {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_addresses_are_refused() {
        for bad in [
            "127.0.0.1",
            "10.0.0.1",
            "192.168.1.1",
            "172.16.0.9",
            "169.254.169.254",
            "0.0.0.0",
            "100.64.0.1",
            "224.0.0.1",
            "255.255.255.255",
            "198.18.0.1",
            "192.0.0.8",
            "::1",
            "::",
            "fe80::1",
            "fc00::1",
            "fd12::1",
            "::ffff:192.168.0.1",
            "64:ff9b::7f00:1",
            "2002:c0a8:101::",
            "2001:db8::1",
            "2001:0:1::1",
            "ff02::1",
        ] {
            assert!(!public(bad.parse().unwrap()), "{bad}");
        }
        for good in [
            "1.1.1.1",
            "207.241.224.2",
            "2606:4700::1111",
            "::ffff:8.8.8.8",
            "64:ff9b::808:808",
        ] {
            assert!(public(good.parse().unwrap()), "{good}");
        }
    }

    #[test]
    fn requests_never_reach_this_machine() {
        // Un servidor local de verdad: si alguien conectara, `accept` volvería.
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        server.set_nonblocking(true).unwrap();
        let port = server.local_addr().unwrap().port();
        let net = Net::new(Out::new(std::io::sink()));
        for url in [
            format!("http://127.0.0.1:{port}/a.mp3"),
            format!("http://localhost:{port}/a.mp3"),
            format!("http://[::1]:{port}/a.mp3"),
            format!("http://2130706433:{port}/a.mp3"),
        ] {
            assert!(net.open(Kind::Radio, &url, &[], None).is_err(), "{url}");
        }
        assert!(server.accept().is_err());
        // Y sin cifrar, solo las emisoras.
        assert!(
            net.open(Kind::Secure, "http://example.com/", &[], None)
                .is_err()
        );
    }

    #[test]
    fn hosts_and_encoding() {
        assert_eq!(host("https://a.b:8000/x?y"), Some("a.b"));
        assert_eq!(host("https://a.b?y@z"), Some("a.b"));
        assert_eq!(host("http://[2606::1]:80/"), Some("2606::1"));
        assert_eq!(host("https://user@evil/"), None);
        assert_eq!(host("file:///c:/x"), None);
        assert_eq!(encode("a b/ñ&=", false), "a%20b%2F%C3%B1%26%3D");
        assert_eq!(encode("a b/c", true), "a%20b/c");
    }
}
