#[cfg(windows)]
use super::web::{Do, Player};
use super::*;
use crate::KaraokeRow;
use dl_music::{Line, State, Track, api};
use std::{
    collections::VecDeque,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::time::Instant;

/// Con la música bajada queda este tanto del volumen elegido.
const DUCK: u32 = 25;
/// Margen tras la última voz antes de volver a subir.
const HOLD: Duration = Duration::from_millis(700);
const SUSPEND: Duration = Duration::from_secs(20);

#[derive(serde::Serialize, serde::Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
struct Profile {
    colors: bool,
    duck: bool,
    vinyl: bool,
    wave: bool,
    volume: u8,
    /// Adelanto o retraso de la letra, en milisegundos.
    offset: i32,
    /// Minutos en pausa y sin verse antes de cerrar el motor.
    rest: u8,
    last: String,
    last_at: u64,
}
impl Default for Profile {
    fn default() -> Self {
        Self {
            colors: true,
            duck: false,
            vinyl: false,
            wave: true,
            volume: 70,
            offset: 0,
            rest: 3,
            last: String::new(),
            last_at: 0,
        }
    }
}
impl Profile {
    fn load() -> Self {
        dir()
            .ok()
            .and_then(|d| std::fs::read(d.join("musica.json")).ok())
            .filter(|d| d.len() < 4096)
            .and_then(|d| serde_json::from_slice(&d).ok())
            .map(Self::checked)
            .unwrap_or_default()
    }
    fn checked(mut self) -> Self {
        self.volume = self.volume.min(100);
        self.offset = self.offset.clamp(-5000, 5000);
        self.rest = self.rest.clamp(1, 60);
        if !dl_music::video_id(&self.last) {
            self.last.clear();
        }
        self
    }
    fn save(&self) {
        if let Ok(path) = dir()
            && std::fs::create_dir_all(&path).is_ok()
            && let Ok(data) = serde_json::to_vec(self)
        {
            let _ = std::fs::write(path.join("musica.json"), data);
        }
    }
}

enum Found {
    Cover(String, crate::bridge::Pixels),
    Lyrics(String, Result<(String, bool)>),
}
struct Session {
    w: Weak<AppWindow>,
    send: Sender,
    /// La ventana de DisCol; 0 mientras está en la bandeja.
    owner: isize,
    http: reqwest::Client,
    found: mpsc::Sender<Found>,
    prefs: Profile,
    state: State,
    updated: Instant,
    start: u64,
    /// El cajón está abierto, y en qué pestaña.
    open: bool,
    tab: usize,
    karaoke: bool,
    area: Option<[i32; 4]>,
    ducked: bool,
    /// Nadie habla: cuándo vuelve el volumen, para no subir entre palabras.
    release: Option<Instant>,
    paused_by_panic: bool,
    asked: String,
    cache: VecDeque<(String, String, bool)>,
    lines: Vec<Line>,
    shown: Option<usize>,
    /// Desde cuándo nadie la ve ni la oye.
    idle: Option<Instant>,
    suspended: bool,
    /// Falta poner el volumen: la página estaba suspendida o recién abierta.
    late_volume: bool,
    /// Punto al que ir en cuanto cargue esa canción.
    seek: Option<(String, u64)>,
    serial: usize,
    #[cfg(windows)]
    player: Option<Player>,
}

pub(super) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
fn key(t: &Track) -> String {
    format!("{}\n{}\n{}", t.title, t.artist, t.duration / 1000)
}

pub(super) async fn run(
    w: Weak<AppWindow>,
    send: Sender,
    mut rx: mpsc::Receiver<Command>,
    owner: isize,
) -> Result<()> {
    let http = crate::tls::client()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(9))
        .pool_max_idle_per_host(0)
        .user_agent("DisCol DiscolFy/0.5.1")
        .build()
        .map_err(|_| t!("No se pudo iniciar la conexión segura."))?;
    let (found, mut results) = mpsc::channel(4);
    let mut s = Session::new(w, send, owner, http, found, Profile::load());
    s.settings();
    loop {
        let line = s.next_line();
        let rest = s.idle.map(|at| {
            at + if s.suspended {
                Duration::from_secs(s.prefs.rest as u64 * 60)
            } else {
                SUSPEND
            }
        });
        tokio::select! {
            biased;
            c = rx.recv() => {
                let Some(c) = c else { break };
                s.command(c);
            }
            Some(f) = results.recv() => s.arrived(f),
            _ = tokio::time::sleep(line.unwrap_or_default()), if line.is_some() => s.verse(false),
            _ = tokio::time::sleep_until(s.release.unwrap_or(s.updated)), if s.release.is_some() => {
                s.release = None;
                s.lower(false);
            }
            _ = tokio::time::sleep_until(rest.unwrap_or(s.updated)), if rest.is_some() => s.sleep(),
        }
    }
    Ok(())
}

impl Session {
    fn new(
        w: Weak<AppWindow>,
        send: Sender,
        owner: isize,
        http: reqwest::Client,
        found: mpsc::Sender<Found>,
        prefs: Profile,
    ) -> Self {
        Session {
            w,
            send,
            owner,
            http,
            found,
            prefs,
            state: Default::default(),
            updated: Instant::now(),
            start: 0,
            open: false,
            tab: 0,
            karaoke: false,
            area: None,
            ducked: false,
            release: None,
            paused_by_panic: false,
            asked: String::new(),
            cache: Default::default(),
            lines: vec![],
            shown: None,
            idle: None,
            suspended: false,
            late_volume: false,
            seek: None,
            serial: 0,
            #[cfg(windows)]
            player: None,
        }
    }
    fn ui(&self, f: impl FnOnce(DiscolFy<'_>) + Send + 'static) {
        update(&self.w, &self.send, f)
    }
    fn note(&self, msg: &'static str) {
        self.ui(move |y| y.set_note(msg.into()))
    }
    fn position(&self) -> u64 {
        self.state.at.saturating_add(if self.state.playing {
            self.updated.elapsed().as_millis() as u64
        } else {
            0
        })
    }
    /// Por dónde va la letra, con el ajuste del usuario.
    fn sung(&self) -> u64 {
        self.position()
            .saturating_add_signed(self.prefs.offset as i64)
    }
    /// En la bandeja no se ve nada de lo que haya abierto.
    fn hidden(&self) -> bool {
        self.owner == 0
    }
    /// La letra solo se mueve si se está viendo.
    fn reading(&self) -> bool {
        !self.hidden() && (self.karaoke || (self.open && self.tab == 2))
    }
    fn next_line(&self) -> Option<Duration> {
        if !self.reading() || !self.state.playing || self.lines.is_empty() {
            return None;
        }
        let at = self.sung();
        let next = self.lines.iter().find(|l| l.at > at)?.at;
        Some(Duration::from_millis((next - at).max(15)))
    }

    #[cfg(windows)]
    fn order(&mut self, order: Do) {
        if order.wakes() {
            self.suspended = false;
        }
        if let Some(p) = &self.player {
            p.send(order);
        }
    }
    /// Abre el motor si no lo está. `url` es la primera página.
    #[cfg(windows)]
    fn wake(&mut self, url: Option<String>) -> bool {
        if self.player.is_some() {
            if let Some(url) = url {
                self.order(Do::Go(url));
            }
            return true;
        }
        let last = self.prefs.last.clone();
        let url = url.unwrap_or_else(|| {
            if last.is_empty() {
                web::HOME.to_owned()
            } else {
                self.seek = Some((last.clone(), self.prefs.last_at));
                format!("{}watch?v={last}", web::HOME)
            }
        });
        self.serial += 1;
        crate::guard::contact(web::HOME, "YouTube Music");
        self.player = Player::start(self.send.clone(), self.serial, self.owner, url);
        self.suspended = false;
        self.late_volume = true;
        if self.player.is_none() {
            self.note(t!(
                "Falta WebView2. Instálalo desde Microsoft y vuelve a abrir DiscolFy."
            ));
        }
        self.pace();
        self.player.is_some()
    }
    #[cfg(not(windows))]
    fn wake(&mut self, _: Option<String>) -> bool {
        self.note(t!("La música solo está disponible en Windows."));
        false
    }
    /// Se mira más a menudo solo cuando hay algo que mover en pantalla.
    fn pace(&mut self) {
        #[cfg(windows)]
        {
            let seen = !self.hidden() && (self.open || self.karaoke);
            let ms = match (self.state.playing, seen) {
                (true, true) => 500,
                (true, false) => 2000,
                (false, true) => 1000,
                (false, false) => 4000,
            };
            self.order(Do::Every(ms));
        }
    }
    /// Suspendida no suena nada: el volumen espera a que vuelva a sonar.
    fn volume(&mut self) {
        self.late_volume = self.suspended;
        #[cfg(windows)]
        if !self.suspended {
            let n = self.prefs.volume as u32;
            let n = if self.ducked && self.prefs.duck {
                n * DUCK / 100
            } else {
                n
            };
            self.order(Do::Volume(n as u8));
        }
    }

    /// Alguien habla, o ya no. Sin esa opción no se toca la página.
    fn lower(&mut self, on: bool) {
        self.ducked = on;
        if self.prefs.duck {
            self.volume();
        }
    }

    fn command(&mut self, Command(name, n, text): Command) {
        #[cfg(windows)]
        match name.as_str() {
            "state" if self.player.as_ref().is_some_and(|p| p.serial == n) => {
                if let Some(state) = dl_music::state(&text) {
                    self.arrive(state);
                }
                return;
            }
            "web-error" | "web-close" if self.player.as_ref().is_some_and(|p| p.serial == n) => {
                self.player = None;
                self.stopped();
                if name == "web-error" {
                    self.note(t!(
                        "YouTube Music se cerró. Comprueba WebView2 y la conexión, y vuelve a intentarlo."
                    ));
                }
                return;
            }
            "area" => {
                let v: Vec<i32> = text.split(',').filter_map(|n| n.parse().ok()).collect();
                self.area = <[i32; 4]>::try_from(v).ok();
                if self.area.is_some() {
                    self.wake(None);
                }
                self.order(Do::Area(self.area));
                self.watch_idle();
                return;
            }
            // Con el motor cerrado por reposo, tocar «reproducir» lo reabre donde estaba.
            "toggle" if self.player.is_none() => {
                self.wake(None);
                return;
            }
            "toggle" => return self.order(Do::Toggle),
            "next" => return self.order(Do::Next),
            "prev" => return self.order(Do::Previous),
            "seek" => {
                self.order(Do::Seek(n as u64));
                return;
            }
            "search" => {
                let q = text.trim();
                if !q.is_empty() {
                    let mut url = reqwest::Url::parse(web::HOME).expect("dirección fija");
                    url.set_path("search");
                    url.query_pairs_mut().append_pair("q", q);
                    self.wake(Some(url.into()));
                }
                return;
            }
            "link" => {
                if dl_music::video_id(&text) {
                    self.seek = (n > 0).then(|| (text.clone(), n as u64));
                    self.wake(Some(format!("{}watch?v={text}", web::HOME)));
                }
                return;
            }
            "panic-pause" => {
                self.paused_by_panic = self.state.playing;
                return self.order(Do::Pause);
            }
            "panic-resume" => {
                if std::mem::take(&mut self.paused_by_panic) {
                    self.order(Do::Play);
                }
                return;
            }
            _ => {}
        }
        match name.as_str() {
            "open" => self.open = true,
            "close" => self.open = false,
            // DisCol se fue a la bandeja (0) o volvió con otra ventana.
            "window" => {
                self.owner = n as isize;
                #[cfg(windows)]
                {
                    self.order(Do::Owner(self.owner));
                    if n != 0 && self.area.is_some() {
                        self.order(Do::Area(self.area));
                    }
                }
            }
            "tab" => self.tab = n,
            "karaoke" => self.karaoke = n == 1,
            "volume" => {
                self.prefs.volume = n.min(100) as u8;
                self.volume();
                self.settings();
                return;
            }
            "duck" => {
                if n == 0 {
                    self.release = self.ducked.then(|| Instant::now() + HOLD);
                } else {
                    self.release = None;
                    if !self.ducked {
                        self.lower(true);
                    }
                }
                return;
            }
            "offset" => {
                self.prefs.offset = if n == 1 {
                    0
                } else {
                    text.parse::<i32>().unwrap_or(0) + self.prefs.offset
                };
                self.prefs = self.prefs.clone().checked();
                self.settings();
                self.verse(true);
                return;
            }
            "pref" => {
                let p = &mut self.prefs;
                match text.as_str() {
                    "colors" => p.colors ^= true,
                    "duck" => p.duck ^= true,
                    "vinyl" => p.vinyl ^= true,
                    "wave" => p.wave ^= true,
                    _ => return,
                }
                self.settings();
                self.volume();
                return;
            }
            _ => return,
        }
        self.pace();
        if self.reading() {
            self.lyrics();
            self.verse(true);
        }
        self.watch_idle();
    }

    fn settings(&self) {
        self.prefs.save();
        let p = self.prefs.clone();
        self.ui(move |y| {
            y.set_colors(p.colors);
            y.set_duck(p.duck);
            y.set_vinyl(p.vinyl);
            y.set_wave(p.wave);
            y.set_volume(p.volume as f32);
            y.set_offset(p.offset);
        });
    }

    /// Llegó el estado de la página.
    fn arrive(&mut self, new: State) {
        // Una respuesta que ya venía de camino no despierta lo suspendido.
        let drift = new.at.abs_diff(self.position());
        let changed = new.track.as_ref().map(key) != self.state.track.as_ref().map(key);
        let moved =
            changed || new.playing != self.state.playing || new.ad != self.state.ad || drift > 350;
        if changed || !self.state.playing || drift > 1800 {
            self.start = now().saturating_sub(new.at);
        }
        let first = self.state.track.is_none() && new.track.is_some();
        let pace = new.playing != self.state.playing;
        self.state = new;
        self.updated = Instant::now();
        if first || (self.late_volume && self.state.track.is_some()) {
            self.volume();
        }
        if let Some(t) = &self.state.track
            && self.seek.as_ref().is_some_and(|s| s.0 == t.id)
            && t.duration > 0
        {
            let at = self.seek.take().map_or(0, |s| s.1);
            if at > 0 && at < t.duration {
                #[cfg(windows)]
                self.order(Do::Seek(at));
            }
        }
        if changed {
            self.changed();
        }
        if pace {
            self.pace();
        }
        if moved {
            self.render();
            self.verse(true);
        }
        self.watch_idle();
    }
    fn changed(&mut self) {
        self.lines.clear();
        self.shown = None;
        self.ui(|y| {
            y.set_art(Default::default());
            y.set_tint(Default::default());
            y.set_lyrics(Default::default());
            y.set_verses(Default::default());
            y.set_verse_times(Default::default());
            y.set_rows(Default::default());
            y.set_line_index(-1);
        });
        let Some(t) = self.state.track.clone() else {
            return;
        };
        let (http, found) = (self.http.clone(), self.found.clone());
        if let Some(url) = api::cover_url(&t.art) {
            crate::guard::contact(url.as_str(), t!("Carátulas de YouTube"));
            tokio::spawn(async move {
                if let Some(p) = thumbnail(&http, &t).await {
                    let _ = found.send(Found::Cover(key(&t), p)).await;
                }
            });
        }
        if self.reading() {
            self.lyrics();
        }
    }
    /// Pide la letra una vez por canción, y solo si se va a ver.
    fn lyrics(&mut self) {
        let Some(t) = self.state.track.clone() else {
            return;
        };
        let k = key(&t);
        if let Some((_, text, synced)) = self.cache.iter().find(|c| c.0 == k).cloned() {
            if self.lines.is_empty() {
                self.letter(&text, synced);
            }
            return;
        }
        if self.asked == k {
            return;
        }
        self.asked = k.clone();
        self.ui(|y| y.set_lyrics(t!("Buscando la letra…").into()));
        crate::guard::contact("https://lrclib.net", t!("Letras de canciones"));
        let (http, found) = (self.http.clone(), self.found.clone());
        tokio::spawn(async move {
            let result = api::lyrics(&http, &t).await;
            let _ = found.send(Found::Lyrics(k, result)).await;
        });
    }
    fn letter(&mut self, text: &str, synced: bool) {
        self.lines = if synced { dl_music::lrc(text) } else { vec![] };
        self.shown = None;
        let verses: Vec<slint::SharedString> =
            self.lines.iter().map(|l| l.text.as_str().into()).collect();
        let times: Vec<i32> = self.lines.iter().map(|l| l.at as i32).collect();
        let plain = if synced {
            String::new()
        } else {
            text.to_owned()
        };
        self.ui(move |y| {
            y.set_lyrics(plain.into());
            y.set_verses(std::rc::Rc::new(slint::VecModel::from(verses)).into());
            y.set_verse_times(std::rc::Rc::new(slint::VecModel::from(times)).into());
        });
        self.verse(true);
    }
    fn arrived(&mut self, f: Found) {
        let playing = self.state.track.as_ref().map(key);
        match f {
            Found::Cover(k, p) if playing.as_ref() == Some(&k) => {
                let tint = dominant(&p);
                self.ui(move |y| {
                    y.set_art(p.image());
                    y.set_tint(tint);
                });
            }
            Found::Lyrics(k, result) => {
                if self.asked == k {
                    self.asked.clear();
                }
                match result {
                    Ok((text, synced)) => {
                        if self.cache.len() == 4 {
                            self.cache.pop_front();
                        }
                        self.cache.push_back((k.clone(), text.clone(), synced));
                        if playing == Some(k) {
                            self.letter(&text, synced);
                        }
                    }
                    Err(e) if playing.as_ref() == Some(&k) => {
                        // Sin letra no se insiste; sin red, al volver a abrirla.
                        if e == api::NO_LYRICS {
                            self.asked = k;
                        }
                        self.ui(move |y| y.set_lyrics(t!(e).into()));
                    }
                    Err(_) => {}
                }
            }
            Found::Cover(..) => {}
        }
    }
    /// Marca la línea que suena y reparte sus renglones.
    fn verse(&mut self, force: bool) {
        if !self.reading() || self.lines.is_empty() {
            return;
        }
        let at = self.sung();
        let line = dl_music::current(&self.lines, at);
        if !force && line == self.shown {
            return;
        }
        let rows: Vec<KaraokeRow> = line
            .filter(|_| line != self.shown || force)
            .map(|i| dl_music::rows(&self.lines, i, 30))
            .unwrap_or_default()
            .into_iter()
            .map(|r| KaraokeRow {
                text: r.text.into(),
                from: r.from as i32,
                to: r.to as i32,
            })
            .collect();
        self.shown = line;
        let next = line.map_or(0, |i| i + 1);
        let next = self.lines.get(next).map_or(-1, |l| l.at as i32);
        let resting = dl_music::pause(&self.lines, at).is_some();
        self.ui(move |y| {
            y.set_line_index(line.map_or(-1, |i| i as i32));
            y.set_rows(std::rc::Rc::new(slint::VecModel::from(rows)).into());
            y.set_next_at(next);
            y.set_resting(resting);
            y.set_clock(at as i32);
            y.set_sync(y.get_sync().wrapping_add(1));
        });
    }
    fn render(&self) {
        let s = &self.state;
        let t = s.track.clone().unwrap_or_default();
        let (playing, ad, at) = (s.playing, s.ad, self.position() as i32);
        let started = self.start.to_string();
        publish(
            s.track
                .as_ref()
                .filter(|_| playing)
                .map(|t| t.activity(self.start)),
        );
        self.ui(move |y| {
            y.set_title(if ad {
                t!("Anuncio").into()
            } else {
                t.title.into()
            });
            y.set_artist(if ad {
                "YouTube Music".into()
            } else {
                t.artist.into()
            });
            y.set_track_id(t.id.into());
            y.set_started(started.into());
            y.set_duration(t.duration as i32);
            y.set_place(at);
            y.set_playing(playing);
            y.set_ad(ad);
            y.set_place_sync(y.get_place_sync().wrapping_add(1));
        });
    }
    /// En pausa y sin verse empieza a contar el reposo.
    fn watch_idle(&mut self) {
        #[cfg(windows)]
        {
            // Con la página abierta en el cajón, en la bandeja solo se suspende:
            // cerrada habría que recargarla, y volvería sonando sola.
            let page = self.area.is_some() && (!self.hidden() || self.suspended);
            let used = self.player.is_none() || self.state.playing || page;
            if used {
                self.idle = None;
            } else if self.idle.is_none() {
                self.idle = Some(Instant::now());
            }
        }
    }
    /// Primero se suspende; pasado el plazo se cierra y no gasta nada.
    fn sleep(&mut self) {
        #[cfg(windows)]
        if !self.suspended {
            self.order(Do::Suspend);
            self.suspended = true;
            self.watch_idle();
        } else {
            if let Some(t) = &self.state.track {
                self.prefs.last.clone_from(&t.id);
                self.prefs.last_at = self.state.at;
                self.prefs.save();
            }
            self.player = None;
            self.idle = None;
            self.suspended = false;
        }
    }
    fn stopped(&mut self) {
        self.state = State::default();
        self.idle = None;
        self.suspended = false;
        self.changed();
        self.render();
    }
}

async fn thumbnail(http: &reqwest::Client, t: &Track) -> Option<crate::bridge::Pixels> {
    let bytes = api::cover(http, t).await.ok()?;
    let (w, h) = image::ImageReader::new(std::io::Cursor::new(&bytes))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()?;
    if w > 640 || h > 640 {
        return None;
    }
    crate::images::decode(&bytes, 240, 240).ok()
}
/// El color que más se repite, dentro de un brillo cómodo.
fn dominant(p: &crate::bridge::Pixels) -> slint::Color {
    let mut bins = [(0u32, 0u32, 0u32, 0u32); 512];
    let stride = if matches!(p, crate::bridge::Pixels::Rgb(_)) {
        3
    } else {
        4
    };
    for rgb in p.as_bytes().chunks_exact(stride) {
        let [r, g, b] = [rgb[0], rgb[1], rgb[2]].map(u32::from);
        // Los grises y negros de los bordes no mandan sobre un color vivo.
        let weight = 1 + (r.max(g).max(b) - r.min(g).min(b)) / 24;
        let bin = &mut bins[((r >> 5) * 64 + (g >> 5) * 8 + (b >> 5)) as usize];
        bin.0 += weight;
        bin.1 += r * weight;
        bin.2 += g * weight;
        bin.3 += b * weight;
    }
    let (n, r, g, b) = bins.into_iter().max().unwrap_or_default();
    if n == 0 {
        return Default::default();
    }
    let channel = |v: u32| ((v / n) * 3 / 4 + 60) as u8;
    slint::Color::from_rgb_u8(channel(r), channel(g), channel(b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::{Rgb8Pixel, SharedPixelBuffer};

    #[test]
    fn saved_profile_is_checked() {
        let p: Profile =
            serde_json::from_str(r#"{"volume":200,"offset":90000,"rest":0,"last":"../x"}"#)
                .unwrap();
        let p = p.checked();
        assert_eq!((p.volume, p.offset, p.rest), (100, 5000, 1));
        assert!(p.last.is_empty() && p.colors && !p.duck);
    }
    #[cfg(windows)]
    fn session() -> (Session, std::sync::mpsc::Receiver<Do>) {
        let http = crate::tls::client().build().unwrap();
        let (send, found) = (mpsc::channel(4).0, mpsc::channel(4).0);
        let mut s = Session::new(Weak::default(), send, 7, http, found, Profile::default());
        let (player, orders) = Player::fake();
        s.player = Some(player);
        (s, orders)
    }
    #[cfg(windows)]
    fn command(s: &mut Session, name: &str, n: usize, text: &str) {
        s.command(Command(name.into(), n, text.into()));
    }
    #[cfg(windows)]
    #[test]
    fn voices_neither_touch_the_page_nor_wake_it() {
        let (mut s, orders) = session();
        s.state = State {
            playing: true,
            track: Some(Track::default()),
            ..Default::default()
        };
        // De fábrica la música no baja: hablar no le dice nada a la página.
        command(&mut s, "duck", 1, "");
        assert!(orders.try_recv().is_err());

        s.prefs.duck = true;
        s.lower(false);
        assert_eq!(orders.try_recv(), Ok(Do::Volume(70)));
        s.suspended = true;
        command(&mut s, "duck", 1, "");
        assert!(orders.try_recv().is_err());
        assert!(s.suspended && s.late_volume);

        // Al volver a sonar se pone el que toca.
        s.order(Do::Play);
        s.arrive(s.state.clone());
        let sent: Vec<Do> = orders.try_iter().collect();
        assert!(sent.contains(&Do::Volume(17)), "{sent:?}");
        assert!(!s.late_volume);
    }
    #[cfg(windows)]
    #[test]
    fn the_page_follows_the_window_rebuilt_from_the_tray() {
        let (mut s, orders) = session();
        command(&mut s, "area", 0, "10,20,300,400");
        assert_eq!(s.idle, None);
        orders.try_iter().for_each(drop);

        // En la bandeja y en pausa se suspende, y no se cierra.
        command(&mut s, "window", 0, "");
        assert_eq!(orders.try_recv(), Ok(Do::Owner(0)));
        assert!(s.idle.is_some());
        s.sleep();
        assert!(s.suspended && s.idle.is_none());
        orders.try_iter().for_each(drop);

        // Vuelve otra ventana: la vista la sigue y se despierta en su hueco.
        command(&mut s, "window", 9, "");
        let sent: Vec<Do> = orders.try_iter().take(2).collect();
        assert_eq!(sent, [Do::Owner(9), Do::Area(Some([10, 20, 300, 400]))]);
        assert!(!s.suspended && s.idle.is_none() && s.owner == 9);
    }
    #[test]
    fn a_vivid_color_beats_the_black_frame() {
        let mut b = SharedPixelBuffer::<Rgb8Pixel>::new(10, 10);
        for (i, p) in b.make_mut_slice().iter_mut().enumerate() {
            *p = if i < 60 {
                Rgb8Pixel::new(0, 0, 0)
            } else {
                Rgb8Pixel::new(220, 30, 40)
            };
        }
        let c = dominant(&crate::bridge::Pixels::Rgb(b));
        assert!(c.red() > c.green() + 60, "{c:?}");
    }
}
