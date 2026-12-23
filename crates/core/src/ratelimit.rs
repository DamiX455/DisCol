//! Seguimiento de límites de tasa por ruta/bucket. No lee el reloj: el tiempo entra por `now`.

use crate::rest::Route;
use std::collections::HashMap;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RateHeaders {
    pub remaining: Option<u32>,
    pub reset_after: Option<f64>,
    pub bucket: Option<String>,
}

const MAX_ENTRIES: usize = 1024;
const MAX_BUCKET_BYTES: usize = 128;
const MAX_ROUTE_WAIT: Duration = Duration::from_secs(24 * 3600);
const MAX_GLOBAL_WAIT: Duration = Duration::from_secs(3600);
const MAX_SLEEP: Duration = Duration::from_secs(3600);
const SWEEP_INTERVAL: Duration = Duration::from_secs(60);
const IDLE_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Debug)]
struct Bucket {
    key: String,
    last_used: Instant,
}

fn deadline(now: Instant, seconds: f64, cap: Duration) -> Instant {
    let delay = if seconds.is_finite() && seconds >= 0.0 {
        Duration::from_secs_f64(seconds.min(cap.as_secs_f64()))
    } else {
        Duration::from_secs(1)
    };
    now.checked_add(delay).unwrap_or(now)
}

#[derive(Debug, Default)]
pub struct RateLimiter {
    /// Discord limita por hash de bucket + parámetro mayor (canal o servidor).
    buckets: HashMap<Route, Bucket>,
    /// Vencimiento por bucket y canal, o por ruta si aún no se conoce el bucket.
    blocked_until: HashMap<String, Instant>,
    global_until: Option<Instant>,
    last_sweep: Option<Instant>,
}

impl RateLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    fn key<'a>(&'a self, route: &'a Route) -> &'a str {
        self.buckets
            .get(route)
            .map_or(route.as_str(), |b| b.key.as_str())
    }

    fn sweep(&mut self, now: Instant, pressure: bool) {
        if !pressure
            && self
                .last_sweep
                .is_some_and(|last| now.duration_since(last) < SWEEP_INTERVAL)
        {
            return;
        }
        self.last_sweep = Some(now);
        self.blocked_until.retain(|_, until| *until > now);
        self.buckets.retain(|_, bucket| {
            self.blocked_until.contains_key(&bucket.key)
                || (!pressure && now.duration_since(bucket.last_used) < IDLE_TIMEOUT)
        });
    }

    /// El llamador debe serializar las peticiones por ruta (`remaining` no se decrementa en local).
    /// Cuánto hay que esperar antes de lanzar una petición a `route` (None = ya).
    /// Plazo máximo de 24 h por ruta y de 1 h para el límite global.
    pub fn wait_for(&mut self, route: &Route, now: Instant) -> Option<Duration> {
        self.sweep(now, false);
        if let Some(bucket) = self.buckets.get_mut(route) {
            bucket.last_used = now;
        }
        let local = self.blocked_until.get(self.key(route)).copied();
        let until = self.global_until.max(local)?;
        (until > now).then(|| until - now)
    }

    /// Volver a consultar al despertar. El tramo no acorta el plazo guardado.
    pub fn wait_chunk(&mut self, route: &Route, now: Instant) -> Option<Duration> {
        self.wait_for(route, now).map(|wait| wait.min(MAX_SLEEP))
    }

    // Al saturarse una tabla, cubrir solo el primer vencimiento de forma
    // global. Los bloqueos más largos siguen siendo independientes.
    fn cover_until(&mut self, first: Instant, now: Instant) {
        let covered = first.min(now.checked_add(MAX_GLOBAL_WAIT).unwrap_or(now));
        self.global_until = self.global_until.max(Some(covered));
        self.blocked_until.retain(|_, end| *end > covered);
    }

    fn block_until(&mut self, route: &Route, until: Instant, now: Instant) {
        if self.blocked_until.len() >= MAX_ENTRIES
            && !self.blocked_until.contains_key(self.key(route))
        {
            if self.global_until >= Some(until) {
                return;
            }
            self.blocked_until.retain(|_, end| *end > now);
            if self.blocked_until.len() >= MAX_ENTRIES {
                let (key, &first) = self
                    .blocked_until
                    .iter()
                    .min_by_key(|(_, end)| *end)
                    .unwrap();
                if until <= first {
                    self.cover_until(until, now);
                    return;
                }
                // Si todos superan el techo global, liberar solo una plaza.
                self.blocked_until.remove(&key.clone());
                self.cover_until(first, now);
            }
        }
        self.blocked_until
            .entry(self.key(route).to_owned())
            .and_modify(|old| *old = (*old).max(until))
            .or_insert(until);
    }

    pub fn update(&mut self, route: &Route, headers: &RateHeaders, now: Instant) {
        self.sweep(now, false);
        if let Some(bucket) = headers
            .bucket
            .as_deref()
            .filter(|s| (1..=MAX_BUCKET_BYTES).contains(&s.len()))
        {
            let major = route
                .as_str()
                .split_once(" /guilds/")
                .and_then(|(_, path)| path.split('/').next())
                .unwrap_or_else(|| route.channel());
            let key = format!("{bucket}:{major}");
            if !self.buckets.contains_key(route) && self.buckets.len() >= MAX_ENTRIES {
                self.sweep(now, true);
                if self.buckets.len() >= MAX_ENTRIES {
                    // Tras la purga cada ruta conserva un bloqueo vigente.
                    let (key, first) = self
                        .buckets
                        .values()
                        .map(|b| (&b.key, self.blocked_until[&b.key]))
                        .min_by_key(|&(_, end)| end)
                        .unwrap();
                    self.blocked_until.remove(key);
                    self.cover_until(first, now);
                    self.buckets
                        .retain(|_, b| self.blocked_until.contains_key(&b.key));
                }
            }
            let old = self.buckets.insert(
                route.clone(),
                Bucket {
                    key,
                    last_used: now,
                },
            );
            let previous = if let Some(old) = old {
                // Otras rutas aún pueden compartir el bucket anterior.
                self.blocked_until.get(&old.key).copied()
            } else {
                self.blocked_until.remove(route.as_str())
            };
            if let Some(until) = previous.filter(|&until| until > now) {
                self.block_until(route, until, now);
            }
        }
        if let (Some(0), Some(reset)) = (headers.remaining, headers.reset_after) {
            self.block_until(route, deadline(now, reset, MAX_ROUTE_WAIT), now);
        }
    }

    /// Respuesta 429: bloquea todas las rutas (global) o solo `route`.
    pub fn on_429(&mut self, route: &Route, retry_after: f64, global: bool, now: Instant) {
        self.sweep(now, false);
        if global {
            let until = deadline(now, retry_after, MAX_GLOBAL_WAIT);
            self.global_until = self.global_until.max(Some(until));
        } else {
            self.block_until(route, deadline(now, retry_after, MAX_ROUTE_WAIT), now);
        }
    }

    /// Si falta un plazo válido en el JSON, usar Retry-After (segundos).
    pub fn on_429_response(
        &mut self,
        route: &Route,
        body: &[u8],
        retry_after: Option<&str>,
        now: Instant,
    ) {
        #[derive(serde::Deserialize, Default)]
        struct Limit<'a> {
            #[serde(borrow)]
            retry_after: Option<&'a serde_json::value::RawValue>,
            #[serde(default)]
            global: bool,
        }
        let limit: Limit = serde_json::from_slice(body).unwrap_or_default();
        let seconds = limit
            .retry_after
            .and_then(|v| v.get().parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v >= 0.0)
            .or_else(|| retry_after?.trim().parse().ok())
            .unwrap_or(1.0);
        self.on_429(route, seconds, limit.global, now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rest::{delete_message, get_messages, typing};

    #[test]
    fn long_route_windows_keep_the_full_deadline() {
        let now = Instant::now();
        let route = typing(1).route;
        let mut rl = RateLimiter::new();
        rl.on_429(&route, 7200.5, false, now);
        assert_eq!(
            rl.wait_for(&route, now),
            Some(Duration::from_millis(7_200_500))
        );
        assert_eq!(
            rl.wait_for(&route, now + Duration::from_secs(7200)),
            Some(Duration::from_millis(500))
        );
        assert_eq!(rl.wait_for(&route, now + Duration::from_secs(7201)), None);
        let mut rl = RateLimiter::new();
        rl.update(
            &route,
            &RateHeaders {
                remaining: Some(0),
                reset_after: Some(5400.0),
                bucket: None,
            },
            now,
        );
        assert_eq!(
            rl.wait_for(&route, now + Duration::from_secs(3600)),
            Some(Duration::from_secs(1800))
        );
    }

    #[test]
    fn retry_after_header_and_chunked_wait() {
        let mut rl = RateLimiter::new();
        let now = Instant::now();
        let r = typing(1).route;
        rl.on_429_response(&r, b"not json", Some(" 5400 "), now);
        assert_eq!(rl.wait_chunk(&r, now), Some(Duration::from_secs(3600)));
        let later = now + Duration::from_secs(3600);
        assert_eq!(rl.wait_chunk(&r, later), Some(Duration::from_secs(1800)));
        rl.on_429_response(
            &r,
            br#"{"global":true,"retry_after":-1}"#,
            Some("3.5"),
            later,
        );
        assert_eq!(
            rl.wait_for(&typing(2).route, later),
            Some(Duration::from_millis(3500))
        );
        rl.on_429_response(
            &r,
            br#"{"global":true,"retry_after":4.75}"#,
            Some("1"),
            later,
        );
        assert_eq!(
            rl.wait_for(&typing(2).route, later),
            Some(Duration::from_millis(4750))
        );
    }

    #[test]
    fn invalid_retry_after_cannot_block_the_limiter_forever() {
        let now = Instant::now();
        let r = typing(1).route;
        for value in ["inf", "NaN", "-1", "-inf"] {
            for global in [false, true] {
                let mut limiter = RateLimiter::new();
                let body = format!(r#"{{"global":{global}}}"#);
                limiter.on_429_response(&r, body.as_bytes(), Some(value), now);
                assert_eq!(limiter.wait_for(&r, now), Some(Duration::from_secs(1)));
                assert_eq!(
                    limiter.wait_for(&typing(2).route, now),
                    global.then_some(Duration::from_secs(1))
                );
                assert_eq!(limiter.wait_for(&r, now + Duration::from_secs(1)), None);
            }
        }
    }

    #[test]
    fn huge_retry_after_expires_at_route_and_global_caps() {
        let now = Instant::now();
        let r = typing(1).route;
        let other = typing(2).route;
        let hour = Duration::from_secs(3600);
        for value in ["1e300", "1e12"] {
            for global in [false, true] {
                let mut limiter = RateLimiter::new();
                let body = format!(r#"{{"retry_after":{value},"global":{global}}}"#);
                limiter.on_429_response(&r, body.as_bytes(), None, now);
                let cap = if global { hour } else { hour * 24 };
                assert_eq!(limiter.wait_for(&r, now), Some(cap));
                assert_eq!(limiter.wait_chunk(&r, now), Some(hour));
                assert_eq!(limiter.wait_for(&other, now), global.then_some(hour));
                assert_eq!(limiter.wait_for(&r, now + cap), None);
                assert_eq!(limiter.wait_for(&other, now + cap), None);
                assert!(limiter.blocked_until.is_empty());
            }
        }
    }

    #[test]
    fn saturated_routes_cannot_block_unrelated_routes_for_over_an_hour() {
        let now = Instant::now();
        let mut limiter = RateLimiter::new();
        for id in 0..=MAX_ENTRIES {
            limiter.on_429(&typing(id as u64).route, 1e300, false, now);
        }
        let other = typing(9999).route;
        let hour = Duration::from_secs(3600);
        assert_eq!(limiter.wait_for(&other, now), Some(hour));
        assert_eq!(limiter.wait_for(&other, now + hour), None);
        assert_eq!(
            limiter.wait_for(&typing(0).route, now + hour),
            Some(hour * 23)
        );
        assert_eq!(limiter.blocked_until.len(), MAX_ENTRIES);
    }

    #[test]
    fn saturated_bucket_table_preserves_independent_long_deadline() {
        let now = Instant::now();
        let mut rl = RateLimiter::new();
        for id in 0..=1024 {
            rl.update(
                &typing(id).route,
                &RateHeaders {
                    bucket: Some("bucket".into()),
                    remaining: Some(0),
                    reset_after: Some(if id == 0 { 7200.0 } else { 1.0 }),
                },
                now,
            );
        }
        let later = now + Duration::from_secs(2);
        assert_eq!(
            rl.wait_for(&typing(0).route, later),
            Some(Duration::from_secs(7198))
        );
        assert_eq!(rl.wait_for(&typing(1024).route, later), None);
        assert_eq!(rl.wait_for(&typing(1).route, later), None);
    }

    #[test]
    fn limiter_caps_entries_and_retains_live_buckets() {
        let mut rl = RateLimiter::new();
        let now = Instant::now();
        let a = typing(0).route;
        let b = get_messages(0, None).route;
        let headers = RateHeaders {
            bucket: Some("shared".into()),
            ..Default::default()
        };
        rl.update(&a, &headers, now);
        rl.update(&b, &headers, now);
        rl.on_429(&a, 3000.0, false, now);
        for id in 1..=4000 {
            rl.update(&typing(id).route, &headers, now);
        }
        assert!(rl.buckets.len() <= 1024);
        assert_eq!(rl.wait_for(&b, now), Some(Duration::from_secs(3000)));
        assert_eq!(rl.wait_for(&typing(8).route, now), None);
        for id in 1..=4000 {
            rl.on_429(&typing(id).route, 10.0, false, now);
        }
        assert!(rl.blocked_until.len() <= 1024);
        assert_eq!(
            rl.wait_for(&typing(4000).route, now),
            Some(Duration::from_secs(10))
        );
        let later = now + Duration::from_secs(600);
        assert_eq!(rl.wait_for(&b, later), Some(Duration::from_secs(2400)));
        assert_eq!(rl.wait_for(&typing(4000).route, later), None);
        assert!(rl.buckets.len() <= 2);
        assert!(rl.blocked_until.len() <= 1);
    }

    #[test]
    fn waits_when_remaining_zero() {
        let mut rl = RateLimiter::new();
        let now = Instant::now();
        let r = get_messages(1, None).route;
        assert_eq!(rl.wait_for(&r, now), None);
        rl.update(
            &r,
            &RateHeaders {
                remaining: Some(0),
                reset_after: Some(1.5),
                bucket: None,
            },
            now,
        );
        let w = rl.wait_for(&r, now).unwrap();
        assert!((w.as_secs_f64() - 1.5).abs() < 0.01);
        assert_eq!(rl.wait_for(&r, now + Duration::from_secs(2)), None);
    }

    #[test]
    fn remaining_positive_does_not_wait() {
        let mut rl = RateLimiter::new();
        let now = Instant::now();
        let r = typing(1).route;
        rl.update(
            &r,
            &RateHeaders {
                remaining: Some(3),
                reset_after: Some(5.0),
                bucket: None,
            },
            now,
        );
        assert_eq!(rl.wait_for(&r, now), None);
    }

    #[test]
    fn global_429_blocks_all_routes() {
        let mut rl = RateLimiter::new();
        let now = Instant::now();
        let a = get_messages(1, None).route;
        let b = typing(2).route;
        rl.on_429(&a, 2.0, true, now);
        assert!(rl.wait_for(&a, now).is_some());
        assert!(rl.wait_for(&b, now).is_some());
        assert_eq!(rl.wait_for(&b, now + Duration::from_secs(3)), None);
    }

    #[test]
    fn route_429_blocks_only_that_route() {
        let mut rl = RateLimiter::new();
        let now = Instant::now();
        let a = get_messages(1, None).route;
        let b = typing(2).route;
        rl.on_429(&a, 2.0, false, now);
        assert!(rl.wait_for(&a, now).is_some());
        assert_eq!(rl.wait_for(&b, now), None);
    }

    #[test]
    fn routes_sharing_bucket_share_state() {
        let mut rl = RateLimiter::new();
        let now = Instant::now();
        let a = delete_message(1, 10).route;
        let b = delete_message(1, 11).route; // misma ruta {id}
        let c = typing(1).route;
        let h = |rem| RateHeaders {
            remaining: Some(rem),
            reset_after: Some(4.0),
            bucket: Some("abc".into()),
        };
        rl.update(&a, &h(5), now);
        rl.update(&c, &h(5), now);
        rl.update(&a, &h(0), now);
        assert!(rl.wait_for(&b, now).is_some());
        assert!(rl.wait_for(&c, now).is_some());
    }

    #[test]
    fn guild_buckets_isolate_local_but_not_global_limits() {
        let mut rl = RateLimiter::new();
        let now = Instant::now();
        let guild =
            |id| crate::rest::route_of(crate::rest::Method::Get, &format!("/guilds/{id}/roles"));
        let h = RateHeaders {
            bucket: Some("abc".into()),
            ..Default::default()
        };
        rl.update(&guild(1), &h, now);
        rl.update(&guild(2), &h, now);
        rl.on_429(&guild(1), 5.0, false, now);
        assert_eq!(rl.wait_for(&guild(2), now), None);
        rl.on_429(&guild(1), 2.0, true, now);
        assert_eq!(rl.wait_for(&guild(2), now), Some(Duration::from_secs(2)));
        assert_eq!(rl.wait_for(&guild(1), now), Some(Duration::from_secs(5)));
    }

    #[test]
    fn same_bucket_different_channels_independent() {
        let mut rl = RateLimiter::new();
        let now = Instant::now();
        let (a, b) = (typing(1).route, typing(2).route);
        let h = |rem| RateHeaders {
            remaining: Some(rem),
            reset_after: Some(4.0),
            bucket: Some("abc".into()),
        };
        rl.update(&a, &h(0), now);
        rl.update(&b, &h(5), now);
        assert!(rl.wait_for(&a, now).is_some());
        assert_eq!(rl.wait_for(&b, now), None);
    }

    #[test]
    fn shorter_429_cannot_reduce_wait() {
        let now = Instant::now();
        let later = now + Duration::from_secs(2);
        let r = typing(1).route;
        for global in [false, true] {
            let mut rl = RateLimiter::new();
            rl.on_429(&r, 10.0, global, now);
            rl.on_429(&r, 1.0, global, later);
            assert_eq!(rl.wait_for(&r, later), Some(Duration::from_secs(8)));
            rl.on_429(&r, 9.0, global, later);
            assert_eq!(rl.wait_for(&r, later), Some(Duration::from_secs(9)));
        }
    }

    #[test]
    fn learning_bucket_migrates_active_wait() {
        let mut rl = RateLimiter::new();
        let now = Instant::now();
        let a = typing(1).route;
        let b = get_messages(1, None).route;
        let h = RateHeaders {
            bucket: Some("abc".into()),
            ..RateHeaders::default()
        };
        rl.on_429(&a, 10.0, false, now);
        rl.update(&a, &h, now);
        rl.update(&b, &h, now);
        assert_eq!(rl.wait_for(&a, now), Some(Duration::from_secs(10)));
        assert_eq!(rl.wait_for(&b, now), Some(Duration::from_secs(10)));
        assert_eq!(rl.wait_for(&b, now + Duration::from_secs(10)), None);
    }

    #[test]
    fn bucket_migration_keeps_latest_deadline() {
        let now = Instant::now();
        let a = typing(1).route;
        let b = get_messages(1, None).route;
        for (old_wait, bucket_wait) in [(10.0, 2.0), (2.0, 10.0)] {
            let mut rl = RateLimiter::new();
            let h = RateHeaders {
                bucket: Some("abc".into()),
                remaining: Some(0),
                reset_after: Some(1.0),
            };
            rl.update(&b, &h, now);
            rl.on_429(&b, bucket_wait, false, now);
            rl.on_429(&a, old_wait, false, now);
            rl.update(&a, &h, now);
            assert_eq!(rl.wait_for(&b, now), Some(Duration::from_secs(10)));
        }
    }

    #[test]
    fn changing_bucket_preserves_shared_wait() {
        let mut rl = RateLimiter::new();
        let now = Instant::now();
        let a = typing(1).route;
        let b = get_messages(1, None).route;
        let mut h = RateHeaders {
            bucket: Some("abc".into()),
            ..RateHeaders::default()
        };
        rl.update(&a, &h, now);
        rl.update(&b, &h, now);
        rl.on_429(&a, 5.0, false, now);
        h.bucket = Some("other".into());
        rl.update(&a, &h, now);
        assert_eq!(rl.wait_for(&a, now), Some(Duration::from_secs(5)));
        assert_eq!(rl.wait_for(&b, now), Some(Duration::from_secs(5)));
    }

    #[test]
    fn headers_cannot_shorten_active_429() {
        let mut rl = RateLimiter::new();
        let now = Instant::now();
        let r = typing(1).route;
        rl.on_429(&r, 5.0, false, now);
        rl.update(
            &r,
            &RateHeaders {
                remaining: Some(1),
                reset_after: Some(0.5),
                bucket: None,
            },
            now,
        );
        rl.on_429(&r, 1.0, false, now);
        assert_eq!(rl.wait_for(&r, now), Some(Duration::from_secs(5)));
    }

    #[test]
    fn invalid_delays_wait_one_second() {
        let now = Instant::now();
        let r = typing(1).route;
        for delay in [f64::NAN, -1.0, f64::NEG_INFINITY] {
            let mut rl = RateLimiter::new();
            rl.on_429(&r, delay, false, now);
            assert_eq!(rl.wait_for(&r, now), Some(Duration::from_secs(1)));
            rl.update(
                &r,
                &RateHeaders {
                    remaining: Some(0),
                    reset_after: Some(delay),
                    bucket: None,
                },
                now + Duration::from_secs(1),
            );
            assert_eq!(
                rl.wait_for(&r, now + Duration::from_secs(1)),
                Some(Duration::from_secs(1))
            );
        }
    }

    #[test]
    fn huge_retry_after_does_not_panic() {
        let mut rl = RateLimiter::new();
        let now = Instant::now();
        let r = typing(1).route;
        rl.on_429(&r, 1e30, true, now);
        rl.on_429(&r, f64::NAN, false, now);
        rl.update(
            &r,
            &RateHeaders {
                remaining: Some(0),
                reset_after: Some(1e30),
                bucket: None,
            },
            now,
        );
        let hour = Duration::from_secs(3600);
        assert_eq!(rl.wait_chunk(&r, now), Some(hour));
        assert_eq!(rl.wait_chunk(&r, now + hour), Some(hour));
        assert_eq!(rl.wait_for(&r, now + hour * 24), None);
    }
}
