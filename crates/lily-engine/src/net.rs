//! Peticiones HTTP. Todo lo que llega de fuera es hostil: solo https (salvo
//! emisoras), nunca direcciones de la red local, con topes de tamaño, tiempo
//! y redirecciones. Los fallos no llevan la dirección, para que no acabe en
//! un registro.

use std::collections::HashMap;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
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

/// Con qué nombre se presenta a los servicios que lo piden.
#[cfg(not(test))]
pub const APP: &str = "DisCol";
#[cfg(test)]
pub const APP: &str = "music-catalog-check";
/// Sin datos personales ni del equipo.
#[cfg(not(test))]
const AGENT: &str = concat!("DisCol/", env!("CARGO_PKG_VERSION"));
#[cfg(test)]
const AGENT: &str = concat!("music-catalog-check/", env!("CARGO_PKG_VERSION"));
/// Cada cuánto se mira, esperando, si aún hace falta la respuesta.
const BLINK: Duration = Duration::from_millis(50);

/// Lo que cada servicio deja preguntar: una petición por tiempo, y cuántas
/// puede haber seguidas. Los que no están no ponen cupo.
fn quota(host: &str) -> (Duration, u32) {
    let (ms, burst) = match host {
        // «Una por segundo de media»; si se pasa, no contesta ninguna.
        "musicbrainz.org" => (1_100, 1),
        "api.listenbrainz.org" | "labs.api.listenbrainz.org" => (1_000, 1),
        // «Unas veinte por minuto».
        "itunes.apple.com" => (3_000, 5),
        // Doscientas por minuto a quien deja cómo contactarle; si no, diez.
        WIKIMEDIA if AGENT.contains("http") => (300, 10),
        WIKIMEDIA => (8_000, 3),
        _ => (0, 1),
    };
    (Duration::from_millis(ms), burst)
}

const WIKIMEDIA: &str = "wikimedia.org";

/// Quién lleva la cuenta: Wikimedia, la de todos sus sitios junta.
fn counter(host: &str) -> &str {
    match host {
        "commons.wikimedia.org" | "www.wikidata.org" => WIKIMEDIA,
        host => host,
    }
}

pub type Result<T> = std::result::Result<T, Fault>;

/// Quién pide: las emisoras son las únicas que pueden ir por http.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Secure,
    Radio,
}

/// Hasta cuándo se espera una respuesta, y para quién: si llega otra búsqueda,
/// la de antes ya no hace falta.
#[derive(Clone)]
pub struct Wait {
    until: Instant,
    turn: Option<(Arc<AtomicU64>, u64)>,
}

impl Wait {
    pub fn secs(seconds: u64) -> Self {
        Self {
            until: Instant::now() + Duration::from_secs(seconds),
            turn: None,
        }
    }

    /// Solo mientras `now` siga valiendo `mine`.
    pub fn turn(mut self, now: &Arc<AtomicU64>, mine: u64) -> Self {
        self.turn = Some((now.clone(), mine));
        self
    }

    /// Lo mismo, con otro plazo si acaba antes.
    pub fn at_most(&self, seconds: u64) -> Self {
        let mut other = self.clone();
        other.until = other
            .until
            .min(Instant::now() + Duration::from_secs(seconds));
        other
    }

    /// Para lo mismo, con el plazo otra vez entero.
    pub fn again(&self, seconds: u64) -> Self {
        let mut other = self.clone();
        other.until = Instant::now() + Duration::from_secs(seconds);
        other
    }

    /// Ya no la quiere nadie.
    pub fn dropped(&self) -> bool {
        let turn = self.turn.as_ref();
        turn.is_some_and(|(now, mine)| now.load(Ordering::Acquire) != *mine)
    }

    pub fn left(&self) -> Duration {
        if self.dropped() {
            return Duration::ZERO;
        }
        self.until.saturating_duration_since(Instant::now())
    }

    /// Duerme `time`. `false`, y antes de tiempo, si ya no merece la pena.
    pub fn sleep(&self, time: Duration) -> bool {
        let end = Instant::now() + time;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            if self.left().is_zero() {
                return false;
            }
            if left.is_zero() {
                return true;
            }
            std::thread::sleep(left.min(BLINK));
        }
    }
}

pub struct Net {
    secure: Agent,
    radio: Agent,
    /// Servidores que pidieron esperar, y hasta cuándo.
    waits: Mutex<HashMap<String, Instant>>,
    /// Los que tienen cupo, y cuándo lo recuperan entero.
    turns: Mutex<HashMap<String, Instant>>,
    out: Out,
    /// Las pruebas con respuestas guardadas mandan aquí todas las direcciones.
    #[cfg(test)]
    saved: Option<u16>,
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
                // Una búsqueda habla con diez servidores, y abrir la conexión
                // es a veces lo más lento. Cada una son unos 50 KB.
                .max_idle_connections(8)
                .max_idle_connections_per_host(1)
                .max_idle_age(Duration::from_secs(40))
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
            turns: Mutex::default(),
            out,
            #[cfg(test)]
            saved: None,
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

    /// Todo internet es un servidor de este equipo con respuestas guardadas:
    /// `https://a.org/b` se le pide como `/a.org/b`.
    #[cfg(test)]
    pub fn saved(port: u16) -> Self {
        let mut net = Self::local();
        net.saved = Some(port);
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
        self.send(kind, url, headers, total, None)
    }

    /// Con `body`, un POST de JSON; sin él, un GET.
    fn send(
        &self,
        kind: Kind,
        url: &str,
        headers: &[(&str, &str)],
        total: Option<Duration>,
        body: Option<&str>,
    ) -> Result<Response<Body>> {
        let host = host(url).ok_or_else(|| Fault::new(Code::Invalid, "Dirección no válida."))?;
        let who = counter(host);
        if let Some(until) = self.lock().get(who)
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
        #[cfg(test)]
        let url = &match (self.saved, url.split_once("://")) {
            (Some(port), Some((_, rest))) => format!("http://127.0.0.1:{port}/{rest}"),
            _ => url.to_owned(),
        };
        let response = match body {
            Some(body) => {
                let mut request = agent.post(url).config().timeout_global(total).build();
                for (name, value) in headers {
                    request = request.header(*name, *value);
                }
                request
                    .header("content-type", "application/json")
                    .send(body)
            }
            None => {
                let mut request = agent.get(url).config().timeout_global(total).build();
                for (name, value) in headers {
                    request = request.header(*name, *value);
                }
                request.call()
            }
        };
        let response = response.map_err(|e| fault(&e))?;
        let status = response.status().as_u16();
        match status {
            200..=299 => Ok(response),
            404 | 410 => Err(Fault::new(Code::NotFound, "No se encontró.")),
            416 => Err(Fault::new(Code::Invalid, "Fuera del archivo.")),
            429 | 503 => {
                // Los de MetaBrainz se saturan un instante: basta poco.
                let usual = if who.ends_with("brainz.org") { 1 } else { 5 };
                let seconds = response
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok()?.trim().parse::<u64>().ok())
                    .unwrap_or(usual)
                    .clamp(1, 600);
                let mut waits = self.lock();
                waits.retain(|_, until| *until > Instant::now());
                waits.insert(
                    who.to_owned(),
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
        self.read(url, None, max, Duration::from_secs(12))
    }

    /// Lo mismo para un servicio con cupo: espera su turno y, si está
    /// saturado, vuelve a probar mientras quede tiempo. Con `body`, un POST.
    pub fn ask<T: DeserializeOwned>(
        &self,
        wait: &Wait,
        url: &str,
        body: Option<&str>,
        max: u64,
    ) -> Result<T> {
        let host = host(url).ok_or_else(|| Fault::new(Code::Invalid, "Dirección no válida."))?;
        loop {
            self.queue(counter(host), wait)?;
            let time = wait.left().min(Duration::from_secs(12));
            match self.read(url, body, max, time) {
                Err(fault) if fault.code == Code::RateLimited && !wait.left().is_zero() => {}
                answer => return answer,
            }
        }
    }

    /// Espera a que `who` admita otra petición. No se guarda sitio: quien se
    /// cansa de esperar no retrasa a los demás.
    fn queue(&self, who: &str, wait: &Wait) -> Result<()> {
        let (gap, burst) = quota(who);
        #[cfg(test)]
        let gap = if self.saved.is_some() {
            Duration::ZERO
        } else {
            gap
        };
        loop {
            let now = Instant::now();
            let busy = self.lock().get(who).copied();
            let free = {
                let mut turns = self.turns.lock().unwrap_or_else(PoisonError::into_inner);
                let full = turns.get(who).copied().unwrap_or(now).max(now);
                let next = busy
                    .unwrap_or(now)
                    .max(full.checked_sub(gap * (burst - 1)).unwrap_or(now));
                if next <= now {
                    if !gap.is_zero() {
                        turns.insert(who.to_owned(), full + gap);
                    }
                    return Ok(());
                }
                next - now
            };
            if free > wait.left() {
                return Err(late());
            }
            if !wait.sleep(free.min(BLINK)) {
                return Err(late());
            }
        }
    }

    fn read<T: DeserializeOwned>(
        &self,
        url: &str,
        body: Option<&str>,
        max: u64,
        time: Duration,
    ) -> Result<T> {
        let accept = [("accept", "application/json")];
        let response = self.send(Kind::Secure, url, &accept, Some(time), body)?;
        let body = response.into_body().into_with_config().limit(max).reader();
        let body = std::io::BufReader::with_capacity(8 * 1024, body);
        serde_json::from_reader(body).map_err(|e| {
            #[cfg(test)]
            println!("  {url}: {e}");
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

    /// Cuánto falta para poder pedir algo a esa dirección, si pidió esperar.
    pub fn rest(&self, url: &str) -> Duration {
        let who = host(url).map(counter).unwrap_or_default();
        let until = self.lock().get(who).copied();
        until.map_or(Duration::ZERO, |until| {
            until.saturating_duration_since(Instant::now())
        })
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Instant>> {
        self.waits.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn late() -> Fault {
    Fault::new(Code::Timeout, "El servicio tardó demasiado.")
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
    fn wikimedia_counts_all_its_sites_together() {
        let who = counter("www.wikidata.org");
        assert_eq!(who, counter("commons.wikimedia.org"));
        assert_eq!(counter("musicbrainz.org"), "musicbrainz.org");
        // Sin contacto, diez por minuto como mucho.
        let (gap, burst) = quota(who);
        assert!(u128::from(burst) + 60_000 / gap.as_millis() <= 10);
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
