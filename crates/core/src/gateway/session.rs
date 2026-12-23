//! Máquina de estados de la sesión del gateway. El llamador programa los
//! temporizadores y ejecuta las `Action` devueltas. Las variantes `_at`
//! permiten inyectar el instante de cada evento.

use std::time::{Duration, Instant};

use zeroize::Zeroizing;

use crate::gateway::protocol::{self, GatewayEvent};

/// Lo que el llamador debe hacer a continuación.
/// `Debug` es manual: `Send` lleva el token (IDENTIFY/RESUME) y no se imprime.
#[derive(Clone, PartialEq, Eq)]
pub enum Action {
    /// Enviar este texto por el WebSocket.
    Send(String),
    /// Llamar a `on_heartbeat_due` tras esta espera.
    ScheduleHeartbeat(Duration),
    /// Cerrar el socket y reconectar tras `after` (a `resume_url` si `resume`).
    Reconnect { resume: bool, after: Duration },
    /// Error irrecuperable: no reconectar.
    Fatal(FatalReason),
}

impl std::fmt::Debug for Action {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Send(s) => write!(f, "Send(<{} bytes>)", s.len()),
            Self::ScheduleHeartbeat(d) => f.debug_tuple("ScheduleHeartbeat").field(d).finish(),
            Self::Reconnect { resume, after } => f
                .debug_struct("Reconnect")
                .field("resume", resume)
                .field("after", after)
                .finish(),
            Self::Fatal(r) => f.debug_tuple("Fatal").field(r).finish(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FatalReason {
    BadToken,
    Protocol(u16),
}

/// Espera máxima entre reconexiones.
const MAX_BACKOFF_SECS: u64 = 60;
pub const HELLO_TIMEOUT: Duration = Duration::from_secs(15);
pub const AUTH_TIMEOUT: Duration = Duration::from_secs(30);

/// Si no se reconoce una región se usa el gateway fijo con la misma sesión.
fn valid_resume_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("wss://") else {
        return false;
    };
    let host = rest.strip_suffix('/').unwrap_or(rest);
    let Some(label) = host.strip_suffix(".discord.gg") else {
        return false;
    };
    if label == "gateway" {
        return true;
    }
    let Some(region) = label.strip_prefix("gateway-") else {
        return false;
    };
    let mut parts = region.split('-');
    let (Some(area), Some(zone), Some(shard), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    (2..=10).contains(&area.len())
        && area.bytes().all(|b| b.is_ascii_lowercase())
        && zone.len() <= 14
        && zone.bytes().any(|b| b.is_ascii_digit())
        && zone
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && shard.len() == 1
        && shard.bytes().all(|b| b.is_ascii_lowercase())
}

/// By default the session owns and wipes the token. A client that already
/// guards it can lend the same allocation for the life of the session.
pub struct Session<T = Zeroizing<String>> {
    token: T,
    seq: Option<u64>,
    session_id: Option<String>,
    resume_url: Option<String>,
    hello_deadline: Option<Instant>,
    auth_deadline: Option<Instant>,
    /// Some desde el primer HELLO válido hasta el cierre de esta conexión.
    heartbeat_interval: Option<Duration>,
    awaiting_ack: bool,
    attempt: u32,
}

impl<T> std::fmt::Debug for Session<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("token", &"<oculto>")
            .field("seq", &self.seq)
            .field("has_session", &self.session_id.is_some())
            .field("has_resume_url", &self.resume_url.is_some())
            .field("heartbeat_interval", &self.heartbeat_interval)
            .field("awaiting_ack", &self.awaiting_ack)
            .field("attempt", &self.attempt)
            .finish()
    }
}

impl Session {
    pub fn new(token: String) -> Self {
        Self::with_token(Zeroizing::new(token))
    }
}

impl<'a> Session<&'a str> {
    pub fn borrowed(token: &'a str) -> Self {
        Self::with_token(token)
    }
}

impl<T: AsRef<str>> Session<T> {
    fn with_token(token: T) -> Self {
        Self {
            token,
            seq: None,
            session_id: None,
            resume_url: None,
            hello_deadline: None,
            auth_deadline: None,
            heartbeat_interval: None,
            awaiting_ack: false,
            attempt: 0,
        }
    }

    /// URL a la que reconectar para reanudar, si hay sesión.
    pub fn resume_url(&self) -> Option<&str> {
        self.session_id.as_ref()?;
        self.resume_url
            .as_deref()
            .filter(|url| valid_resume_url(url))
    }

    /// Al abrir cada WebSocket, programar `check_hello_timeout` para el
    /// instante devuelto, incluso si no llega ninguna trama.
    pub fn on_connected(&mut self, now: Instant) -> Instant {
        self.auth_deadline = None;
        self.heartbeat_interval = None;
        self.awaiting_ack = false;
        let deadline = now + HELLO_TIMEOUT;
        self.hello_deadline = Some(deadline);
        deadline
    }

    /// Evaluar antes de despachar una trama si coincide con el vencimiento.
    pub fn check_hello_timeout(&mut self, now: Instant) -> Option<Action> {
        (now >= self.hello_deadline?).then(|| self.reconnect())
    }

    /// Tras emitir IDENTIFY o RESUME, programar `check_auth_timeout` para
    /// este instante aunque no llegue ningún otro evento.
    pub fn auth_deadline(&self) -> Option<Instant> {
        self.auth_deadline
    }

    pub fn check_auth_timeout(&mut self, now: Instant) -> Option<Action> {
        (now >= self.auth_deadline?).then(|| self.reconnect())
    }

    pub fn on_event(&mut self, ev: &GatewayEvent) -> Vec<Action> {
        self.on_event_at(ev, Instant::now())
    }

    pub fn on_event_at(&mut self, ev: &GatewayEvent, now: Instant) -> Vec<Action> {
        if let Some(action) = self
            .check_hello_timeout(now)
            .or_else(|| self.check_auth_timeout(now))
        {
            return vec![action];
        }
        match ev {
            GatewayEvent::Hello { heartbeat_interval } => {
                if self.heartbeat_interval.is_some()
                    || !protocol::HEARTBEAT_MS.contains(heartbeat_interval)
                {
                    return Vec::new();
                }
                let interval = Duration::from_millis(*heartbeat_interval);
                self.hello_deadline = None;
                self.heartbeat_interval = Some(interval);
                self.awaiting_ack = false;
                let first = match (&self.session_id, self.seq) {
                    (Some(sid), seq) => {
                        protocol::resume(self.token.as_ref(), sid, seq.unwrap_or(0))
                    }
                    (None, _) => {
                        protocol::identify(self.token.as_ref(), crate::identity::current())
                    }
                };
                self.auth_deadline = Some(now + AUTH_TIMEOUT);
                vec![Action::ScheduleHeartbeat(interval), Action::Send(first)]
            }
            GatewayEvent::Dispatch { seq, kind, .. } => {
                self.seq = Some(*seq);
                let expected = if self.session_id.is_some() {
                    "RESUMED"
                } else {
                    "READY"
                };
                if *kind == expected {
                    self.auth_deadline = None;
                }
                if *kind == "RESUMED" {
                    self.attempt = 0;
                }
                Vec::new()
            }
            GatewayEvent::HeartbeatAck => {
                self.awaiting_ack = false;
                Vec::new()
            }
            GatewayEvent::Heartbeat => vec![Action::Send(protocol::heartbeat(self.seq))],
            GatewayEvent::Reconnect => vec![self.reconnect()],
            GatewayEvent::InvalidSession { resumable } => {
                if !resumable {
                    self.clear_session();
                }
                vec![self.reconnect()]
            }
        }
    }

    pub fn on_heartbeat_due(&mut self) -> Vec<Action> {
        self.on_heartbeat_due_at(Instant::now())
    }

    pub fn on_heartbeat_due_at(&mut self, now: Instant) -> Vec<Action> {
        if let Some(action) = self.check_auth_timeout(now) {
            return vec![action];
        }
        let Some(interval) = self.heartbeat_interval else {
            return Vec::new();
        };
        if self.awaiting_ack {
            // Conexión zombi: el servidor no contestó al último latido.
            return vec![self.reconnect()];
        }
        self.awaiting_ack = true;
        vec![
            Action::Send(protocol::heartbeat(self.seq)),
            Action::ScheduleHeartbeat(interval),
        ]
    }

    pub fn on_close(&mut self, code: Option<u16>) -> Vec<Action> {
        self.hello_deadline = None;
        self.auth_deadline = None;
        self.heartbeat_interval = None;
        match code {
            Some(4004) => return vec![Action::Fatal(FatalReason::BadToken)],
            Some(code @ 4010..=4014) => return vec![Action::Fatal(FatalReason::Protocol(code))],
            // Secuencia inválida o sesión caducada: hay que identificarse de nuevo.
            Some(4007) | Some(4009) => self.clear_session(),
            _ => {}
        }
        vec![self.reconnect()]
    }

    pub fn on_ready(&mut self, session_id: String, resume_url: String) {
        self.auth_deadline = None;
        self.session_id = Some(session_id);
        self.resume_url = valid_resume_url(&resume_url).then_some(resume_url);
        self.attempt = 0;
    }

    fn clear_session(&mut self) {
        self.session_id = None;
        self.resume_url = None;
        self.seq = None;
    }

    fn reconnect(&mut self) -> Action {
        self.hello_deadline = None;
        self.auth_deadline = None;
        self.heartbeat_interval = None;
        self.awaiting_ack = false;
        let secs = 1u64
            .checked_shl(self.attempt)
            .unwrap_or(u64::MAX)
            .min(MAX_BACKOFF_SECS);
        self.attempt = self.attempt.saturating_add(1);
        Action::Reconnect {
            resume: self.session_id.is_some(),
            after: Duration::from_secs(secs),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gateway::protocol::{GatewayEvent, parse};
    use std::time::Duration;

    const TOKEN: &str = "tok.secreto";

    #[test]
    fn debug_hides_session_id_and_resume_address() {
        let mut session = Session::borrowed(TOKEN);
        session.on_ready(
            "unique-private-id".into(),
            "wss://gateway.discord.gg".into(),
        );
        let shown = format!("{session:#?}");
        assert!(!shown.contains("unique-private-id"));
        assert!(!shown.contains("gateway.discord.gg"));
        assert!(!shown.contains(TOKEN));
    }

    #[test]
    fn borrowed_session_reuses_the_guarded_token_for_identify_and_resume() {
        let token = Zeroizing::new(TOKEN.to_owned());
        let mut session = Session::borrowed(&token);
        assert_eq!(session.token.as_ptr(), token.as_ptr());
        let identify = session.on_event(&hello());
        assert!(json(&identify[1])["d"]["token"] == TOKEN);
        session.on_ready("sess".into(), "wss://gateway.discord.gg".into());
        session.on_close(None);
        let resume = session.on_event(&hello());
        assert_eq!(json(&resume[1])["op"], 6);
        assert!(json(&resume[1])["d"]["token"] == TOKEN);
        for debug in [
            format!("{session:?}"),
            format!("{identify:#?}"),
            format!("{resume:?}"),
        ] {
            assert!(!debug.contains(TOKEN));
        }
    }

    #[test]
    fn session_keeps_the_callers_allocation_in_the_drop_guard() {
        fn wipes_on_drop(_: &impl zeroize::ZeroizeOnDrop) {}
        let mut token = String::with_capacity(256);
        token.push_str(TOKEN);
        let allocation = token.as_ptr();
        let capacity = token.capacity();
        let session = Session::new(token);
        wipes_on_drop(&session.token);
        assert_eq!(session.token.as_ptr(), allocation);
        assert_eq!(session.token.capacity(), capacity);
    }

    fn hello() -> GatewayEvent<'static> {
        GatewayEvent::Hello {
            heartbeat_interval: 41250,
        }
    }

    fn json(a: &Action) -> serde_json::Value {
        match a {
            Action::Send(s) => serde_json::from_str(s).unwrap(),
            _ => panic!("no es Send"),
        }
    }

    fn ready(s: &mut Session) {
        s.on_event(&hello());
        let bytes = br#"{"op":0,"s":5,"t":"READY","d":{}}"#;
        s.on_event(&parse(bytes).unwrap());
        s.on_ready("sess1".into(), "wss://gateway.discord.gg".into());
    }

    #[test]
    fn resume_url_rejects_foreign_host() {
        let mut s = Session::new(TOKEN.into());
        ready(&mut s);
        for url in [
            "wss://gateway.discord.gg.evil.example",
            "wss://evildiscord.gg",
            "wss://evil.example/gateway.discord.gg",
            "wss://evil.example?gateway.discord.gg",
            "wss://evil.example#.discord.gg",
            "wss://x.discord.gg.",
            "ws://gateway.discord.gg",
            "wss://gateway.discord.gg:444",
            "wss://gateway.discord.gg:443:443",
            "wss://gateway.discord.gg:",
            "wss://a..discord.gg",
            "wss://%2e.discord.gg",
            "wss://evil.example\\.discord.gg",
            "wss://a\n.discord.gg",
        ] {
            s.on_ready("sess2".into(), url.into());
            assert_eq!(s.resume_url(), None, "{url:?}");
        }
        assert!(matches!(
            s.on_close(None)[..],
            [Action::Reconnect { resume: true, .. }]
        ));
        assert_eq!(json(&s.on_event(&hello())[1])["op"], 6);
    }

    #[test]
    fn resume_url_rejects_paths() {
        let mut s = Session::new(TOKEN.into());
        for url in [
            "wss://gateway.discord.gg/path",
            "wss://gateway-us-east1-b.discord.gg/path",
            "wss://gateway.discord.gg//",
        ] {
            s.on_ready("sess".into(), url.into());
            assert_eq!(s.resume_url(), None, "{url}");
        }
    }

    #[test]
    fn resume_url_rejects_query_and_fragment() {
        let mut s = Session::new(TOKEN.into());
        for url in [
            "wss://gateway.discord.gg#fragment",
            "wss://gateway.discord.gg?foo",
            "wss://gateway.discord.gg/?foo",
            "wss://gateway.discord.gg:443/?",
        ] {
            s.on_ready("sess".into(), url.into());
            assert_eq!(s.resume_url(), None, "{url}");
        }
    }

    #[test]
    fn resume_url_rejects_userinfo() {
        let mut s = Session::new(TOKEN.into());
        for url in [
            "wss://user:pass@gateway.discord.gg",
            "wss://@gateway.discord.gg",
            "wss://gateway.discord.gg@evil.example",
            "wss://evil.example\\@gateway.discord.gg",
        ] {
            s.on_ready("sess".into(), url.into());
            assert_eq!(s.resume_url(), None, "{url}");
        }
    }

    #[test]
    fn resume_url_only_exact_gateways() {
        let mut s = Session::new(TOKEN.into());
        for url in [
            "wss://gateway.discord.gg",
            "wss://gateway-us-east1-b.discord.gg/",
            "wss://gateway-us-east1-c.discord.gg",
            "wss://gateway-us-east1-d.discord.gg",
            "wss://gateway-eu-west1-a.discord.gg",
            "wss://gateway-abcdefghij-abcdef12345678-z.discord.gg",
        ] {
            s.on_ready("sess".into(), url.into());
            assert_eq!(s.resume_url(), Some(url));
        }
        for url in [
            "wss://discord.gg",
            "wss://a.b.discord.gg/",
            "wss://X.DISCORD.GG",
            "wss://resume.discord.gg",
            "wss://gateway-fake.discord.gg",
            "wss://other.gateway.discord.gg",
            "wss://gateway-us-east1-b.evil.discord.gg",
            "wss://gateway.discord.gg.evil.com",
            "wss://gateway.discord.gg:443",
            "wss://gateway-us-east1-b.discord.gg:443/",
            "wss://gateway-us-east1-b.discord.gg:80",
            "wss://user@gateway-us-east1-b.discord.gg",
            "wss://GATEWAY.DISCORD.GG",
            "wss://gaTeWay.discord.gg",
            "wss://gateway-us-eAst1-b.discord.gg",
            "wss://gateway-us-east1-b.Discord.gg",
            "wss://g\u{0430}teway.discord.gg",
            "wss://gateway-us-ést1-a.discord.gg",
            "wss://xn--gateway-9jg.discord.gg",
            "wss://gateway--east1-b.discord.gg",
            "wss://gateway-u-east1-b.discord.gg",
            "wss://gateway-abcdefghijk-east1-b.discord.gg",
            "wss://gateway-us-east-b.discord.gg",
            "wss://gateway-us-east_1-b.discord.gg",
            "wss://gateway-us-abcdef123456789-b.discord.gg",
            "wss://gateway-us-east1-bb.discord.gg",
            "wss://gateway-us-east1-1.discord.gg",
            "wss://gateway-us-east1-b-x.discord.gg",
        ] {
            s.on_ready("sess".into(), url.into());
            assert_eq!(s.resume_url(), None, "{url}");
        }
    }

    #[test]
    fn late_hello_cannot_cancel_expired_deadline() {
        let mut s = Session::borrowed("");
        let deadline = s.on_connected(Instant::now());
        assert!(matches!(
            s.on_event_at(&hello(), deadline)[..],
            [Action::Reconnect { resume: false, .. }]
        ));
        assert!(s.auth_deadline().is_none());
    }

    #[test]
    fn hello_deadline_reconnects_once_and_valid_hello_cancels_it() {
        let mut s = Session::new(TOKEN.into());
        let now = std::time::Instant::now();
        let deadline = s.on_connected(now);
        assert_eq!(deadline - now, Duration::from_secs(15));
        s.on_event(&GatewayEvent::Hello {
            heartbeat_interval: 0,
        });
        s.on_event(&GatewayEvent::HeartbeatAck);
        assert_eq!(
            s.check_hello_timeout(deadline - Duration::from_millis(1)),
            None
        );
        assert_eq!(
            s.check_hello_timeout(deadline),
            Some(Action::Reconnect {
                resume: false,
                after: Duration::from_secs(1)
            })
        );
        assert_eq!(s.check_hello_timeout(deadline), None);
        let next = s.on_connected(deadline);
        ready(&mut s);
        assert_eq!(s.check_hello_timeout(next), None);
        s.on_close(None);
        let last = s.on_connected(next);
        assert_eq!(
            s.check_hello_timeout(last),
            Some(Action::Reconnect {
                resume: true,
                after: Duration::from_secs(2)
            })
        );
    }

    #[test]
    fn auth_deadline_reconnects_once_after_identify_or_resume() {
        let now = Instant::now();
        let deadline = now + Duration::from_secs(30);
        for resume in [false, true] {
            let mut s = Session::new(TOKEN.into());
            if resume {
                ready(&mut s);
                s.on_close(None);
            }
            s.on_connected(now);
            assert_eq!(s.auth_deadline(), None);
            let actions = s.on_event_at(&hello(), now);
            assert_eq!(json(&actions[1])["op"], if resume { 6 } else { 2 });
            assert_eq!(s.auth_deadline(), Some(deadline));
            let before = deadline - Duration::from_millis(1);
            assert!(s.on_event_at(&hello(), before).is_empty());
            s.on_event_at(&GatewayEvent::HeartbeatAck, before);
            s.on_event_at(
                &parse(br#"{"op":0,"s":6,"t":"TYPING_START","d":{}}"#).unwrap(),
                before,
            );
            assert_eq!(s.check_auth_timeout(before), None);
            assert_eq!(
                s.check_auth_timeout(deadline),
                Some(Action::Reconnect {
                    resume,
                    after: Duration::from_secs(if resume { 2 } else { 1 }),
                })
            );
            assert_eq!(s.check_auth_timeout(deadline), None);
            assert!(s.on_heartbeat_due().is_empty());
        }
    }

    #[test]
    fn auth_timeout_precedes_a_late_ready_or_heartbeat() {
        let now = Instant::now();
        let deadline = now + Duration::from_secs(30);
        let ready = parse(br#"{"op":0,"s":5,"t":"READY","d":{}}"#).unwrap();
        let mut s = Session::new(TOKEN.into());
        s.on_event_at(&hello(), now);
        assert!(matches!(
            s.on_event_at(&ready, deadline)[..],
            [Action::Reconnect { resume: false, .. }]
        ));
        s.on_event_at(&hello(), deadline);
        assert!(matches!(
            s.on_heartbeat_due_at(deadline + Duration::from_secs(30))[..],
            [Action::Reconnect { resume: false, .. }]
        ));
    }

    #[test]
    fn ready_resumed_and_close_cancel_auth_deadline() {
        let mut s = Session::new(TOKEN.into());
        s.on_event(&hello());
        let deadline = s.auth_deadline().unwrap();
        let ready = parse(br#"{"op":0,"s":5,"t":"READY","d":{}}"#).unwrap();
        s.on_event_at(&ready, deadline - Duration::from_millis(1));
        assert_eq!(s.auth_deadline(), None);
        s.on_ready("sess".into(), "wss://gateway.discord.gg".into());
        assert_eq!(s.check_auth_timeout(deadline), None);
        s.on_close(None);
        s.on_event_at(&hello(), deadline);
        let resumed = parse(br#"{"op":0,"s":6,"t":"RESUMED","d":{}}"#).unwrap();
        s.on_event_at(&resumed, deadline + Duration::from_secs(29));
        assert_eq!(
            s.check_auth_timeout(deadline + Duration::from_secs(30)),
            None
        );
        s.on_close(None);
        s.on_event(&hello());
        s.on_close(Some(4004));
        assert_eq!(s.auth_deadline(), None);
    }

    #[test]
    fn hello_sends_identify() {
        let mut s = Session::new(TOKEN.into());
        let acts = s.on_event(&hello());
        assert_eq!(acts.len(), 2);
        assert_eq!(
            acts[0],
            Action::ScheduleHeartbeat(Duration::from_millis(41250))
        );
        let v = json(&acts[1]);
        assert_eq!(v["op"], 2);
        assert_eq!(v["d"]["token"], TOKEN);
        // Sin identidad fijada: Discord web en Chrome (la de reserva).
        assert_eq!(v["d"]["properties"]["browser"], "Chrome");
    }

    #[test]
    fn hello_after_ready_sends_resume() {
        let mut s = Session::new(TOKEN.into());
        ready(&mut s);
        let acts = s.on_close(Some(1006));
        assert!(matches!(acts[..], [Action::Reconnect { resume: true, .. }]));
        assert_eq!(s.resume_url(), Some("wss://gateway.discord.gg"));
        let acts = s.on_event(&hello());
        let v = json(&acts[1]);
        assert_eq!(v["op"], 6);
        assert_eq!(v["d"]["seq"], 5);
        assert_eq!(v["d"]["session_id"], "sess1");
    }

    #[test]
    fn duplicate_hello_does_not_reauthenticate() {
        let mut s = Session::new(TOKEN.into());
        s.on_event(&hello());
        assert!(s.on_event(&hello()).is_empty());
        s.on_ready("sess".into(), "wss://gateway.discord.gg".into());
        s.on_event(&GatewayEvent::Reconnect);
        assert_eq!(json(&s.on_event(&hello())[1])["op"], 6);
        s.on_heartbeat_due();
        assert!(s.on_event(&hello()).is_empty());
        assert!(matches!(
            s.on_heartbeat_due()[..],
            [Action::Reconnect { .. }]
        ));
        assert_eq!(json(&s.on_event(&hello())[1])["op"], 6);
    }

    #[test]
    fn invalid_hello_does_not_arm_heartbeat() {
        let mut s = Session::new(TOKEN.into());
        for heartbeat_interval in [0, 999, 600_001, u64::MAX] {
            assert!(
                s.on_event(&GatewayEvent::Hello { heartbeat_interval })
                    .is_empty()
            );
            assert!(s.on_heartbeat_due().is_empty());
        }
        assert_eq!(json(&s.on_event(&hello())[1])["op"], 2);
    }

    #[test]
    fn protocol_closes_are_fatal() {
        for code in 4010..=4014 {
            let mut s = Session::new(TOKEN.into());
            ready(&mut s);
            assert_eq!(
                s.on_close(Some(code)),
                [Action::Fatal(FatalReason::Protocol(code))]
            );
            assert!(s.on_heartbeat_due().is_empty());
        }
    }

    #[test]
    fn missed_ack_triggers_resume() {
        let mut s = Session::new(TOKEN.into());
        ready(&mut s);
        let first = s.on_heartbeat_due();
        assert!(first.iter().any(|a| matches!(a, Action::Send(_))));
        let second = s.on_heartbeat_due();
        assert!(matches!(
            second[..],
            [Action::Reconnect { resume: true, .. }]
        ));
    }

    #[test]
    fn ack_keeps_heartbeating() {
        let mut s = Session::new(TOKEN.into());
        ready(&mut s);
        s.on_heartbeat_due();
        s.on_event(&GatewayEvent::HeartbeatAck);
        let acts = s.on_heartbeat_due();
        assert!(acts.iter().any(|a| matches!(a, Action::Send(_))));
    }

    #[test]
    fn server_heartbeat_request_answers_now() {
        let mut s = Session::new(TOKEN.into());
        ready(&mut s);
        let acts = s.on_event(&GatewayEvent::Heartbeat);
        assert_eq!(acts, vec![Action::Send(r#"{"op":1,"d":5}"#.into())]);
    }

    #[test]
    fn invalid_session_false_identifies() {
        let mut s = Session::new(TOKEN.into());
        ready(&mut s);
        let acts = s.on_event(&GatewayEvent::InvalidSession { resumable: false });
        assert!(matches!(
            acts[..],
            [Action::Reconnect { resume: false, .. }]
        ));
        let acts = s.on_event(&hello());
        assert_eq!(json(&acts[1])["op"], 2);
    }

    #[test]
    fn close_4004_is_fatal() {
        let mut s = Session::new(TOKEN.into());
        ready(&mut s);
        let acts = s.on_close(Some(4004));
        assert_eq!(acts, vec![Action::Fatal(FatalReason::BadToken)]);
    }

    #[test]
    fn backoff_caps_at_60s() {
        let mut s = Session::new(TOKEN.into());
        let mut last = None;
        for _ in 0..10 {
            for a in s.on_close(Some(1006)) {
                if let Action::Reconnect { after, .. } = a {
                    last = Some(after);
                }
            }
        }
        assert_eq!(last, Some(Duration::from_secs(60)));
    }

    #[test]
    fn backoff_resets_after_ready_and_resumed() {
        let mut s = Session::new(TOKEN.into());
        for _ in 0..3 {
            s.on_close(None);
        }
        ready(&mut s);
        assert!(matches!(
            s.on_close(None)[..],
            [Action::Reconnect { after, .. }] if after == Duration::from_secs(1)
        ));
        s.on_close(None);
        s.on_event(&parse(br#"{"op":0,"s":6,"t":"RESUMED","d":{}}"#).unwrap());
        assert!(matches!(
            s.on_close(None)[..],
            [Action::Reconnect { after, .. }] if after == Duration::from_secs(1)
        ));
    }

    #[test]
    fn seq_tracks_dispatch() {
        let mut s = Session::new(TOKEN.into());
        s.on_event(&hello());
        s.on_event(&parse(br#"{"op":0,"s":42,"t":"TYPING_START","d":{}}"#).unwrap());
        let acts = s.on_heartbeat_due();
        let v = json(acts.iter().find(|a| matches!(a, Action::Send(_))).unwrap());
        assert_eq!(v["d"], 42);
    }

    #[test]
    fn action_debug_hides_token() {
        let mut s = Session::new(TOKEN.into());
        let out = format!("{:?}", s.on_event(&hello()));
        assert!(!out.contains(TOKEN), "{out}");
        assert!(out.contains("Send(<"));
    }

    #[test]
    fn debug_hides_token() {
        let s = Session::new(TOKEN.into());
        assert!(!format!("{s:?}").contains("secreto"));
    }
}
