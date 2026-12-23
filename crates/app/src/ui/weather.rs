//! Clima de la ciudad que escribe el usuario, con Open-Meteo: sin clave, sin
//! cuenta y sin ubicación automática. Apagado no hace ninguna petición;
//! encendido, una por ciudad cada 30 minutos como mucho y solo con la ventana
//! a la vista. Lo único que sale de este PC es el nombre buscado y, después,
//! las coordenadas de esa ciudad con dos decimales.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use dl_core::idioma::{Idioma, actual};
use dl_home::weather::{self, Day, Place, Report, Sky};
use slint::{ComponentHandle, ModelRc, Timer, TimerMode, VecModel};

use super::super::{Controller, current, now_ms};
use super::{Now, change, prefs};
use crate::{DayItem, HourItem, PlaceItem, Theme, Weather};

/// Lo más que se lee de una respuesta (las de verdad ocupan unos 2 KB).
const MAX_BODY: usize = 256 * 1024;
/// Entre una búsqueda y la siguiente.
const SEARCH_GAP: u64 = 1000;
/// Ciudades de las que se recuerda el último pronóstico: volver a una no la
/// pregunta otra vez antes de tiempo.
const REMEMBERED: usize = 8;

#[derive(Default)]
struct State {
    found: Vec<Place>,
    /// Descartan la respuesta de una ciudad o de una búsqueda de antes.
    seq: u32,
    search: u32,
    /// Cuándo se hizo la última búsqueda.
    searched: u64,
    failed: bool,
    before: Vec<(Place, Option<u64>, Option<Report>)>,
}

impl State {
    /// Se deja una ciudad: su pronóstico queda por si se vuelve a ella.
    fn keep(&mut self, place: Place, asked: Option<u64>, report: Option<Report>) {
        self.before.retain(|b| !b.0.same(&place));
        self.before.insert(0, (place, asked, report));
        self.before.truncate(REMEMBERED);
    }

    fn back(&mut self, place: &Place) -> (Option<u64>, Option<Report>) {
        match self.before.iter().position(|b| b.0.same(place)) {
            Some(i) => {
                let (_, asked, report) = self.before.remove(i);
                (asked, report)
            }
            None => (None, None),
        }
    }
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
    static TIMER: Timer = Timer::default();
    static BUSY: Cell<bool> = const { Cell::new(false) };
}

fn ops(c: &Controller) -> Weather<'_> {
    c.window.global::<Weather>()
}

pub(super) fn connect(c: &Rc<Controller>) {
    TIMER.with(Timer::stop);
    BUSY.set(false);
    STATE.with_borrow_mut(|s| {
        *s = State {
            seq: s.seq.wrapping_add(1),
            search: s.search.wrapping_add(1),
            searched: s.searched,
            before: std::mem::take(&mut s.before),
            ..State::default()
        }
    });
    let weak = Rc::downgrade(c);
    ops(c).on_act(move |what, arg| {
        if let Some(c) = weak.upgrade() {
            act(&c, &what, &arg);
        }
    });
    publish(c);
}

fn act(c: &Controller, what: &str, arg: &str) {
    let g = ops(c);
    match what {
        "enabled" => change(|p| p.weather = !p.weather),
        "effect" => change(|p| p.effect = !p.effect),
        "units" => change(|p| p.fahrenheit = !p.fahrenheit),
        "search" => return search(c, arg),
        "pick" => {
            let Some(place) = arg
                .parse()
                .ok()
                .and_then(|i: usize| STATE.with_borrow(|s| s.found.get(i).cloned()))
            else {
                return;
            };
            end_search(c);
            // La misma: no hay nada nuevo que preguntar.
            if !prefs(|p| p.place.as_ref().is_some_and(|p| p.same(&place))) {
                moved(Some(place));
            }
        }
        "forget" => moved(None),
        _ => return,
    }
    g.set_error("".into());
    publish(c);
    check(c);
    // El minuto puede tener ahora algo que poner al día, o ya nada.
    super::tick(c);
}

/// Otra ciudad, o ninguna. El pronóstico que estuviera en camino ya no vale,
/// pero hasta que no llega no se pide otro.
fn moved(to: Option<Place>) {
    change(|p| {
        STATE.with_borrow_mut(|s| {
            s.seq = s.seq.wrapping_add(1);
            s.failed = false;
            if let Some(left) = p.place.take() {
                s.keep(left, p.asked.take(), p.report.take());
            }
            (p.asked, p.report) = to.as_ref().map_or((None, None), |to| s.back(to));
        });
        p.weather |= to.is_some();
        p.place = to;
    });
}

fn end_search(c: &Controller) -> u32 {
    let g = ops(c);
    g.set_places(ModelRc::default());
    g.set_searching(false);
    STATE.with_borrow_mut(|s| {
        s.found = Vec::new();
        s.search = s.search.wrapping_add(1);
        s.search
    })
}

pub(super) fn sleep() {
    TIMER.with(Timer::stop);
}

/// Hay un pronóstico cuya antigüedad se enseña.
pub(super) fn showing(c: &Controller) -> bool {
    let g = ops(c);
    g.get_enabled() && g.get_ready() && super::covering(c)
}

// ---------------------------------------------------------------- consulta

/// Pregunta si toca; si no, se apunta para cuando toque.
pub(super) fn check(c: &Controller) {
    TIMER.with(Timer::stop);
    let (on, place, asked) = prefs(|p| (p.weather, p.place.clone(), p.asked));
    let Some(place) = place.filter(|_| on && c.visible.get()) else {
        return;
    };
    let wait = weather::wait_ms(asked, now_ms());
    if wait > 0 {
        let generation = c.generation;
        return TIMER.with(|t| {
            t.start(
                TimerMode::SingleShot,
                Duration::from_millis(wait + 500),
                move || {
                    if let Some(c) = current().filter(|c| c.generation == generation) {
                        check(&c);
                    }
                },
            );
        });
    }
    if BUSY.replace(true) {
        return;
    }
    // Cuenta desde que se pregunta: un fallo también espera.
    change(|p| p.asked = Some(now_ms()));
    let seq = STATE.with_borrow(|s| s.seq);
    let sent = fetch(c, weather::forecast_url(&place), move |c, body| {
        BUSY.set(false);
        if STATE.with_borrow(|s| s.seq) != seq {
            // Era de la ciudad de antes: ahora le toca a la de ahora.
            return check(c);
        }
        arrived(c, body.and_then(|b| weather::parse_report(&b)));
    });
    if !sent {
        BUSY.set(false);
        arrived(c, None);
    }
}

fn arrived(c: &Controller, report: Option<Report>) {
    STATE.with_borrow_mut(|s| s.failed = report.is_none());
    if let Some(r) = report {
        change(|p| p.report = Some(r));
    }
    publish(c);
    check(c);
}

/// Una búsqueda cada vez, aunque se repita Intro.
fn may_search(searching: bool, enabled: bool, last: u64, now: u64) -> bool {
    // Si el reloj retrocedió, `last` queda por delante: no se espera a él.
    enabled && !searching && !(last..last.saturating_add(SEARCH_GAP)).contains(&now)
}

fn search(c: &Controller, city: &str) {
    let g = ops(c);
    let (last, now) = (STATE.with_borrow(|s| s.searched), now_ms());
    if !may_search(g.get_searching(), g.get_enabled(), last, now) {
        return;
    }
    let lang = match actual() {
        Idioma::Es => "es",
        Idioma::En => "en",
        Idioma::Pt => "pt",
    };
    let Some(url) = weather::search_url(city, lang) else {
        g.set_error(t!("Escribe al menos dos letras de la ciudad.").into());
        return;
    };
    let turn = end_search(c);
    STATE.with_borrow_mut(|s| s.searched = now);
    g.set_error("".into());
    g.set_searching(true);
    let sent = fetch(c, url, move |c, body| {
        if STATE.with_borrow(|s| s.search) == turn {
            found(c, body.and_then(|b| weather::parse_places(&b)));
        }
    });
    if !sent {
        found(c, None);
    }
}

fn found(c: &Controller, places: Option<Vec<Place>>) {
    let g = ops(c);
    g.set_searching(false);
    g.set_error(
        match &places {
            None => t!("No se pudo buscar la ciudad. Comprueba la conexión."),
            Some(p) if p.is_empty() => t!("Ninguna ciudad se llama así."),
            Some(_) => "",
        }
        .into(),
    );
    let places = places.unwrap_or_default();
    let rows: Vec<PlaceItem> = places
        .iter()
        .map(|p| PlaceItem {
            name: p.name.as_str().into(),
            region: p.region.as_str().into(),
        })
        .collect();
    g.set_places(ModelRc::new(VecModel::from(rows)));
    STATE.with_borrow_mut(|s| s.found = places);
}

/// Baja `url` en un hilo propio que acaba con la respuesta. `false`: no hay
/// hilo, o es la app falsa, que nunca sale a internet.
fn fetch(
    c: &Controller,
    url: String,
    done: impl FnOnce(&Controller, Option<Vec<u8>>) + Send + 'static,
) -> bool {
    if cfg!(any(test, feature = "mock")) {
        return false;
    }
    let generation = c.generation;
    std::thread::Builder::new()
        .name("clima".into())
        .stack_size(512 * 1024)
        .spawn(move || {
            let body = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()
                .and_then(|rt| rt.block_on(get(&url)));
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(c) = current().filter(|c| c.generation == generation) {
                    done(&c, body);
                }
            });
        })
        .is_ok()
}

async fn get(url: &str) -> Option<Vec<u8>> {
    crate::guard::contact(url, t!("Clima"));
    // Cliente aislado: no lleva nada de la sesión de Discord.
    let http = crate::tls::client()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()
        .ok()?;
    let mut r = http.get(url).send().await.ok()?;
    if !r.status().is_success() {
        return None;
    }
    let mut body = Vec::new();
    while let Some(part) = r.chunk().await.ok()? {
        if body.len() + part.len() > MAX_BODY {
            return None;
        }
        body.extend_from_slice(&part);
    }
    Some(body)
}

// ---------------------------------------------------------------- pantalla

fn label(sky: Sky) -> &'static str {
    match sky.index() {
        0 => t!("Despejado"),
        1 => t!("Algo de nubes"),
        2 => t!("Nublado"),
        3 => t!("Niebla"),
        4 => t!("Llovizna"),
        5 => t!("Lluvia"),
        6 => t!("Nieve"),
        _ => t!("Tormenta"),
    }
}

fn weekday(day: u32) -> &'static str {
    match day % 7 {
        0 => t!("Dom"),
        1 => t!("Lun"),
        2 => t!("Mar"),
        3 => t!("Mié"),
        4 => t!("Jue"),
        5 => t!("Vie"),
        _ => t!("Sáb"),
    }
}

/// «22» o «10 PM»; `mode` es el formato del reloj de la barra.
fn hour_label(hour: u32, mode: i32) -> String {
    let twelve = (hour + 11) % 12 + 1;
    match mode {
        0 => format!("{hour:02}"),
        1 => format!("{twelve} {}", if hour < 12 { "AM" } else { "PM" }),
        _ => twelve.to_string(),
    }
}

/// Principio y fin de la barra de cada día, de 0 a 1, sobre el mínimo y el
/// máximo de todos.
fn spans(days: &[Day]) -> Vec<(f32, f32)> {
    let low = days.iter().map(|d| d.low).fold(f32::INFINITY, f32::min);
    let high = days
        .iter()
        .map(|d| d.high)
        .fold(f32::NEG_INFINITY, f32::max);
    let room = (high - low).max(1.);
    days.iter()
        .map(|d| ((d.low - low) / room, (d.high - low) / room))
        .collect()
}

/// «Actualizado hace 12 min», o por qué no hay datos.
fn note(asked: Option<u64>, failed: bool, now: u64) -> String {
    if failed {
        return t!("No se pudo consultar el clima. Se vuelve a intentar en media hora.").into();
    }
    let Some(minutes) = asked.map(|t| now.saturating_sub(t) / 60_000) else {
        return String::new();
    };
    match minutes {
        0 => t!("Actualizado ahora mismo").into(),
        1..=59 => tf!("Actualizado hace {} min", minutes),
        _ => tf!("Actualizado hace {} h", minutes / 60),
    }
}

fn publish(c: &Controller) {
    let g = ops(c);
    let mode = c.window.global::<Theme>().get_clock_format();
    prefs(|p| {
        g.set_enabled(p.weather);
        g.set_effect(p.effect);
        g.set_fahrenheit(p.fahrenheit);
        let place = p.place.clone().unwrap_or_default();
        g.set_place(place.name.into());
        g.set_region(place.region.into());
        let Some(r) = &p.report else {
            g.set_ready(false);
            g.set_hours(ModelRc::default());
            g.set_days(ModelRc::default());
            return;
        };
        let show = |t: f32| slint::SharedString::from(weather::degrees(t, p.fahrenheit));
        g.set_temp(show(r.temp));
        g.set_feels(show(r.feels));
        let today = r.days.first();
        g.set_low(today.map(|d| show(d.low)).unwrap_or_default());
        g.set_high(today.map(|d| show(d.high)).unwrap_or_default());
        g.set_wind(tf!("{} km/h", r.wind.round() as i32).into());
        g.set_label(label(r.sky).into());
        g.set_sky(r.sky.index());
        g.set_day(r.day);
        let hours: Vec<HourItem> = r
            .hours
            .iter()
            .map(|h| HourItem {
                label: hour_label(h.hour, mode).into(),
                temp: show(h.temp),
                sky: h.sky.index(),
                day: h.day,
            })
            .collect();
        g.set_hours(ModelRc::new(VecModel::from(hours)));
        let days: Vec<DayItem> = r
            .days
            .iter()
            .zip(spans(&r.days))
            .enumerate()
            .map(|(i, (d, (from, to)))| DayItem {
                label: if i == 0 {
                    t!("Hoy")
                } else {
                    weekday(d.weekday)
                }
                .into(),
                low: show(d.low),
                high: show(d.high),
                rain: d.rain as i32,
                sky: d.sky.index(),
                from,
                to,
            })
            .collect();
        g.set_days(ModelRc::new(VecModel::from(days)));
        g.set_ready(true);
    });
    put_note(c, now_ms());
}

fn put_note(c: &Controller, now: u64) {
    let failed = STATE.with_borrow(|s| s.failed);
    let text = note(
        prefs(|p| p.asked.filter(|_| p.report.is_some())),
        failed,
        now,
    );
    let g = ops(c);
    if g.get_note() != text {
        g.set_note(text.into());
    }
}

pub(super) fn tick(c: &Controller, now: &Now) {
    if ops(c).get_enabled() {
        put_note(c, now.ms);
    }
}

/// Un pronóstico inventado para `city` (`sky` de 0 a 7; con 10 más, de noche).
#[cfg(feature = "mock")]
#[allow(dead_code)] // solo la app falsa
pub(super) fn demo(c: &Controller, city: &str, sky: i32) {
    use dl_home::weather::Hour;
    // Códigos de la OMM, en el orden de `Sky::index`.
    let of = |i: i32| Sky::from_code([0, 2, 3, 45, 53, 63, 73, 95][i.rem_euclid(8) as usize]);
    let (now, day) = (of(sky % 10), sky < 10);
    let start = super::now().hour;
    let report = Report {
        temp: 14.2,
        feels: 13.1,
        wind: 8.4,
        sky: now,
        day,
        hours: (0..6)
            .map(|i| Hour {
                hour: (start + 1 + i) % 24,
                temp: 14. - i as f32 * 0.7,
                sky: of(sky % 10 - i as i32 / 2),
                day,
            })
            .collect(),
        days: (0..4u32)
            .map(|i| Day {
                weekday: (3 + i) % 7,
                low: 8. + i as f32,
                high: 18. + (i % 3) as f32 * 1.5,
                rain: 70 - i * 20,
                sky: of(sky % 10 + i as i32),
            })
            .collect(),
    };
    change(|p| {
        p.weather = true;
        p.effect = true;
        p.place = Some(Place {
            name: city.to_owned(),
            ..Place::default()
        });
        p.asked = Some(now_ms().saturating_sub(12 * 60_000));
        p.report = Some(report);
    });
    publish(c);
    super::tick(c);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hours_follow_the_clock_format() {
        assert_eq!(hour_label(0, 0), "00");
        assert_eq!(hour_label(22, 0), "22");
        assert_eq!(hour_label(0, 1), "12 AM");
        assert_eq!(hour_label(22, 1), "10 PM");
        assert_eq!(hour_label(13, 2), "1");
    }

    fn city(name: &str, lat: f64) -> Place {
        Place {
            name: name.into(),
            lat,
            ..Place::default()
        }
    }

    #[test]
    fn a_city_is_not_asked_again_before_its_time() {
        let asked = || prefs(|p| p.asked);
        moved(Some(city("Lima", -12.05)));
        assert!(prefs(|p| p.weather) && asked().is_none());
        change(|p| (p.asked, p.report) = (Some(500), Some(Report::default())));
        // Otra se pregunta enseguida; al volver, vale lo que había.
        moved(Some(city("Quito", -0.18)));
        assert!(asked().is_none() && prefs(|p| p.report.is_none()));
        moved(Some(city("Lima", -12.049)));
        assert_eq!(asked(), Some(500));
        assert!(prefs(|p| p.report.is_some()));
        // Olvidarla tampoco sirve para preguntar antes.
        moved(None);
        assert!(prefs(|p| p.place.is_none()) && asked().is_none());
        moved(Some(city("Lima", -12.05)));
        assert_eq!(asked(), Some(500));
    }

    #[test]
    fn one_search_at_a_time() {
        assert!(may_search(false, true, 0, 5000));
        assert!(!may_search(true, true, 0, 5000), "hay una en camino");
        assert!(!may_search(false, false, 0, 5000), "apagado");
        assert!(!may_search(false, true, 5000, 5000 + SEARCH_GAP - 1));
        assert!(may_search(false, true, 5000, 5000 + SEARCH_GAP));
        assert!(may_search(false, true, 5000, 10), "el reloj retrocedió");
    }

    #[test]
    fn day_bars_share_one_scale() {
        let d = |low, high| Day {
            low,
            high,
            ..Day::default()
        };
        assert_eq!(
            spans(&[d(10., 20.), d(5., 25.), d(15., 15.)]),
            [(0.25, 0.75), (0., 1.), (0.5, 0.5)]
        );
        // Todos iguales: nada se divide entre cero.
        assert_eq!(spans(&[d(7., 7.)]), [(0., 0.)]);
        assert!(spans(&[]).is_empty());
    }

    #[test]
    fn the_note_says_how_old_it_is() {
        let min = 60_000;
        assert_eq!(note(None, false, 5), "");
        assert_eq!(note(Some(0), false, min - 1), "Actualizado ahora mismo");
        assert_eq!(note(Some(0), false, 12 * min), "Actualizado hace 12 min");
        assert_eq!(note(Some(0), false, 150 * min), "Actualizado hace 2 h");
        assert!(note(Some(0), true, min).starts_with("No se pudo"));
        // Un reloj que retrocede no da números absurdos.
        assert_eq!(note(Some(min), false, 0), "Actualizado ahora mismo");
    }
}
