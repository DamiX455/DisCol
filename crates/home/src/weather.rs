//! Clima con Open-Meteo (sin clave). Aquí no hay red: se arma la dirección, se
//! lee la respuesta y se decide cuándo toca volver a preguntar.
//!
//! Lo único que sale del PC es el nombre que se escribió al buscar la ciudad
//! y, después, sus coordenadas con dos decimales. Nunca la ubicación.

use serde_json::Value;

/// Una consulta cada media hora como mucho, también si la última falló.
pub const EVERY_MS: u64 = 30 * 60_000;
/// Horas que se guardan para la tira de «próximas horas».
pub const HOURS: usize = 6;
pub const DAYS: usize = 4;
const MAX_NAME: usize = 80;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Sky {
    #[default]
    Clear,
    Partly,
    Cloudy,
    Fog,
    Drizzle,
    Rain,
    Snow,
    Storm,
}

impl Sky {
    /// Código WMO de Open-Meteo.
    pub fn from_code(code: u64) -> Sky {
        match code {
            0 | 1 => Sky::Clear,
            2 => Sky::Partly,
            45 | 48 => Sky::Fog,
            51..=57 => Sky::Drizzle,
            61..=67 | 80..=82 => Sky::Rain,
            71..=77 | 85 | 86 => Sky::Snow,
            95..=99 => Sky::Storm,
            _ => Sky::Cloudy,
        }
    }

    pub fn index(self) -> i32 {
        self as i32
    }

    fn from_index(i: u64) -> Sky {
        [
            Sky::Clear,
            Sky::Partly,
            Sky::Cloudy,
            Sky::Fog,
            Sky::Drizzle,
            Sky::Rain,
            Sky::Snow,
            Sky::Storm,
        ]
        .get(i as usize)
        .copied()
        .unwrap_or_default()
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Place {
    pub name: String,
    /// Región y país, para distinguir dos ciudades iguales.
    pub region: String,
    pub lat: f64,
    pub lon: f64,
}

impl Place {
    /// El mismo sitio, con los dos decimales que se guardan y se preguntan:
    /// el nombre puede venir recortado del archivo.
    pub fn same(&self, other: &Place) -> bool {
        let near = |a: f64, b: f64| (a * 100.).round() == (b * 100.).round();
        near(self.lat, other.lat) && near(self.lon, other.lon)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Hour {
    pub hour: u32,
    pub temp: f32,
    pub sky: Sky,
    pub day: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Day {
    /// 0 domingo … 6 sábado.
    pub weekday: u32,
    pub low: f32,
    pub high: f32,
    /// Probabilidad de lluvia, en %.
    pub rain: u32,
    pub sky: Sky,
}

/// Siempre en grados Celsius y km/h; se convierte al mostrarlo.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Report {
    pub temp: f32,
    pub feels: f32,
    pub wind: f32,
    pub sky: Sky,
    pub day: bool,
    pub hours: Vec<Hour>,
    pub days: Vec<Day>,
}

pub fn fahrenheit(c: f32) -> f32 {
    c * 9. / 5. + 32.
}

/// «−3°», redondeado y sin menos cero.
pub fn degrees(c: f32, f: bool) -> String {
    let v = if f { fahrenheit(c) } else { c }.round() as i32;
    if v < 0 {
        format!("−{}°", -v)
    } else {
        format!("{v}°")
    }
}

/// Solo lo que cabe en una dirección.
fn encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// `None` si no hay al menos dos letras que buscar.
pub fn search_url(city: &str, lang: &str) -> Option<String> {
    let city: String = city
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_NAME)
        .collect();
    let lang = if lang.len() == 2 && lang.bytes().all(|b| b.is_ascii_lowercase()) {
        lang
    } else {
        "es"
    };
    (city.chars().count() >= 2).then(|| {
        format!(
            "https://geocoding-api.open-meteo.com/v1/search?name={}&count=5&language={lang}&format=json",
            encode(&city)
        )
    })
}

pub fn forecast_url(place: &Place) -> String {
    format!(
        "https://api.open-meteo.com/v1/forecast?latitude={:.2}&longitude={:.2}\
         &current=temperature_2m,apparent_temperature,is_day,weather_code,wind_speed_10m\
         &hourly=temperature_2m,weather_code,is_day&forecast_hours={HOURS}\
         &daily=weather_code,temperature_2m_max,temperature_2m_min,precipitation_probability_max\
         &forecast_days={DAYS}&timezone=auto",
        place.lat, place.lon
    )
}

fn text(v: &Value) -> String {
    v.as_str()
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_NAME)
        .collect()
}

/// Ciudades encontradas. `None` si la respuesta no es la esperada.
pub fn parse_places(body: &[u8]) -> Option<Vec<Place>> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let v = v.as_object()?;
    let Some(list) = v.get("results") else {
        // Sin resultados, Open-Meteo no manda la lista.
        return v.contains_key("generationtime_ms").then(Vec::new);
    };
    Some(
        list.as_array()?
            .iter()
            .filter_map(|r| {
                let (lat, lon) = (r["latitude"].as_f64()?, r["longitude"].as_f64()?);
                let name = text(&r["name"]);
                let mut region = text(&r["admin1"]);
                let country = text(&r["country"]);
                if !country.is_empty() && region != country {
                    if !region.is_empty() {
                        region.push_str(", ");
                    }
                    region.push_str(&country);
                }
                valid(lat, lon).then_some(Place {
                    name,
                    region,
                    lat,
                    lon,
                })
            })
            .filter(|p| !p.name.is_empty())
            .take(5)
            .collect(),
    )
}

fn valid(lat: f64, lon: f64) -> bool {
    (-90. ..=90.).contains(&lat) && (-180. ..=180.).contains(&lon)
}

fn number(v: &Value) -> Option<f32> {
    v.as_f64()
        .map(|n| n as f32)
        .filter(|n| n.is_finite() && n.abs() < 1000.)
}

/// Día de la semana de «AAAA-MM-DD» (0 domingo).
fn weekday(date: &str) -> Option<u32> {
    let mut p = date.get(..10)?.split('-').map(str::parse::<i64>);
    let (y, m, d) = (p.next()?.ok()?, p.next()?.ok()?, p.next()?.ok()?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // Congruencia de Sakamoto.
    let t = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4][m as usize - 1];
    let y = if m < 3 { y - 1 } else { y };
    Some((y + y / 4 - y / 100 + y / 400 + t + d).rem_euclid(7) as u32)
}

pub fn parse_report(body: &[u8]) -> Option<Report> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let now = &v["current"];
    let temp = number(&now["temperature_2m"])?;
    let code = now["weather_code"].as_u64()?;
    let hourly = &v["hourly"];
    let hours = hourly["time"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .take(HOURS)
        .filter_map(|(i, t)| {
            Some(Hour {
                hour: t.as_str()?.get(11..13)?.parse().ok()?,
                temp: number(&hourly["temperature_2m"][i])?,
                sky: Sky::from_code(hourly["weather_code"][i].as_u64()?),
                day: hourly["is_day"][i].as_u64() != Some(0),
            })
        })
        .collect();
    let daily = &v["daily"];
    let days = daily["time"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .take(DAYS)
        .filter_map(|(i, t)| {
            Some(Day {
                weekday: weekday(t.as_str()?)?,
                low: number(&daily["temperature_2m_min"][i])?,
                high: number(&daily["temperature_2m_max"][i])?,
                rain: daily["precipitation_probability_max"][i]
                    .as_u64()
                    .unwrap_or(0)
                    .min(100) as u32,
                sky: Sky::from_code(daily["weather_code"][i].as_u64()?),
            })
        })
        .collect();
    Some(Report {
        temp,
        feels: number(&now["apparent_temperature"]).unwrap_or(temp),
        wind: number(&now["wind_speed_10m"]).unwrap_or(0.).max(0.),
        sky: Sky::from_code(code),
        day: now["is_day"].as_u64() != Some(0),
        hours,
        days,
    })
}

/// Lo que falta para poder volver a preguntar; 0, ya. Un reloj que retrocede
/// no bloquea el clima para siempre.
pub fn wait_ms(last_try: Option<u64>, now: u64) -> u64 {
    match last_try {
        Some(t) if t <= now => (t + EVERY_MS).saturating_sub(now),
        _ => 0,
    }
}

/// En una línea, para no preguntar de nuevo al reabrir DisCol.
pub fn save(r: &Report) -> String {
    let mut s = format!(
        "{:.1};{:.1};{:.1};{};{}",
        r.temp,
        r.feels,
        r.wind,
        r.sky.index(),
        u8::from(r.day)
    );
    for h in &r.hours {
        s.push_str(&format!(
            "|h;{};{:.1};{};{}",
            h.hour,
            h.temp,
            h.sky.index(),
            u8::from(h.day)
        ));
    }
    for d in &r.days {
        s.push_str(&format!(
            "|d;{};{:.1};{:.1};{};{}",
            d.weekday,
            d.low,
            d.high,
            d.rain,
            d.sky.index()
        ));
    }
    s
}

pub fn load(s: &str) -> Option<Report> {
    let mut parts = s.split('|');
    let f = |v: &str| v.parse::<f32>().ok().filter(|n| n.is_finite());
    let u = |v: &str| v.parse::<u64>().ok();
    let head: Vec<&str> = parts.next()?.split(';').collect();
    let [temp, feels, wind, sky, day] = head[..] else {
        return None;
    };
    let mut r = Report {
        temp: f(temp)?,
        feels: f(feels)?,
        wind: f(wind)?,
        sky: Sky::from_index(u(sky)?),
        day: day == "1",
        ..Default::default()
    };
    for p in parts {
        match p.split(';').collect::<Vec<_>>()[..] {
            ["h", hour, temp, sky, day] if r.hours.len() < HOURS => r.hours.push(Hour {
                hour: u(hour)? as u32 % 24,
                temp: f(temp)?,
                sky: Sky::from_index(u(sky)?),
                day: day == "1",
            }),
            ["d", weekday, low, high, rain, sky] if r.days.len() < DAYS => r.days.push(Day {
                weekday: u(weekday)? as u32 % 7,
                low: f(low)?,
                high: f(high)?,
                rain: u(rain)?.min(100) as u32,
                sky: Sky::from_index(u(sky)?),
            }),
            _ => return None,
        }
    }
    Some(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FORECAST: &str = r#"{"latitude":2.93,"current":{"time":"2026-12-23T14:15",
        "temperature_2m":27.4,"apparent_temperature":29.1,"is_day":1,"weather_code":61,"wind_speed_10m":8.6},
        "hourly":{"time":["2026-12-23T14:00","2026-12-23T15:00"],"temperature_2m":[27.4,null],
        "weather_code":[61,3],"is_day":[1,1]},
        "daily":{"time":["2026-12-23","2026-12-24"],"weather_code":[61,95],
        "temperature_2m_max":[31.2,30.0],"temperature_2m_min":[21.0,20.4],
        "precipitation_probability_max":[80,null]}}"#;

    #[test]
    fn reads_the_forecast() {
        let r = parse_report(FORECAST.as_bytes()).unwrap();
        assert_eq!(
            (r.temp, r.feels, r.sky, r.day),
            (27.4, 29.1, Sky::Rain, true)
        );
        // Una hora sin dato se salta.
        assert_eq!(r.hours.len(), 1);
        assert_eq!(r.hours[0].hour, 14);
        assert_eq!(r.days.len(), 2);
        assert_eq!(
            r.days[0].weekday, 3,
            "el 23 de diciembre de 2026 es miércoles"
        );
        assert_eq!((r.days[0].rain, r.days[1].rain), (80, 0));
        assert_eq!(r.days[1].sky, Sky::Storm);
    }

    #[test]
    fn broken_answers_are_not_a_forecast() {
        for s in [
            "",
            "{}",
            "[]",
            r#"{"error":true,"reason":"x"}"#,
            r#"{"current":{}}"#,
        ] {
            assert_eq!(parse_report(s.as_bytes()), None, "{s}");
        }
        let only_now = r#"{"current":{"temperature_2m":1,"weather_code":0}}"#;
        let r = parse_report(only_now.as_bytes()).unwrap();
        assert!(r.hours.is_empty() && r.days.is_empty() && r.feels == 1.);
    }

    #[test]
    fn reads_cities() {
        let body = r#"{"results":[{"name":"Santiago","latitude":-33.45,"longitude":-70.66,
            "country":"Chile","admin1":"Región Metropolitana"},
            {"name":"Rota","latitude":95,"longitude":0},{"latitude":1,"longitude":1},
            {"name":"Mónaco","latitude":43.7,"longitude":7.4,"country":"Mónaco","admin1":"Mónaco"}],
            "generationtime_ms":0.5}"#;
        let p = parse_places(body.as_bytes()).unwrap();
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].region, "Región Metropolitana, Chile");
        assert_eq!(p[1].region, "Mónaco");
        assert_eq!(parse_places(br#"{"generationtime_ms":0.3}"#), Some(vec![]));
        assert_eq!(parse_places(b"<html>"), None);
        assert_eq!(parse_places(br#"{"error":true}"#), None);
    }

    #[test]
    fn addresses_only_carry_the_city() {
        let url = search_url(" Bogotá & co ", "es").unwrap();
        assert!(url.contains("name=Bogot%C3%A1%20%26%20co&"), "{url}");
        assert!(search_url(" a ", "es").is_none());
        assert!(search_url("Lima", "x&y").unwrap().contains("language=es"));
        let place = Place {
            lat: 4.609_71,
            lon: -74.081_75,
            ..Default::default()
        };
        let url = forecast_url(&place);
        assert!(url.contains("latitude=4.61&longitude=-74.08&"), "{url}");
        assert!(!url.contains(' '), "{url}");
        // Al volver del archivo trae dos decimales: es la misma ciudad.
        let saved = Place {
            name: "Bogotá".into(),
            lat: 4.61,
            lon: -74.08,
            ..Default::default()
        };
        assert!(place.same(&saved) && forecast_url(&saved) == url);
        assert!(!place.same(&Place { lat: 4.62, ..saved }));
    }

    #[test]
    fn asks_twice_an_hour_at_most() {
        assert_eq!(wait_ms(None, 5), 0);
        assert_eq!(wait_ms(Some(1000), 1000), EVERY_MS);
        assert_eq!(wait_ms(Some(1000), 1000 + EVERY_MS - 1), 1);
        assert_eq!(wait_ms(Some(1000), 1000 + EVERY_MS), 0);
        assert_eq!(wait_ms(Some(9_000), 10), 0, "el reloj retrocedió");
    }

    #[test]
    fn saved_forecast_comes_back() {
        let r = parse_report(FORECAST.as_bytes()).unwrap();
        assert_eq!(load(&save(&r)), Some(r));
        for s in ["", "1;2", "1;2;3;0;1|x;1", "nan;2;3;0;1"] {
            assert_eq!(load(s), None, "{s}");
        }
    }

    #[test]
    fn degrees_round_without_minus_zero() {
        assert_eq!(degrees(-0.3, false), "0°");
        assert_eq!(degrees(-3.6, false), "−4°");
        assert_eq!(degrees(100., true), "212°");
    }
}
