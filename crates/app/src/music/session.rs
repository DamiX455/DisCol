use super::*;
use dl_music::{
    Track,
    api::{self, Op},
};
use serde_json::Value;
use std::collections::VecDeque;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::time::Instant;

#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct Profile {
    spotify: bool,
    colors: bool,
    share: bool,
    keys: bool,
    premium: bool,
}
impl Profile {
    fn save(&self) -> Result<()> {
        let path = dir()?;
        std::fs::create_dir_all(&path)
            .and_then(|_| std::fs::write(path.join("perfil.json"), serde_json::to_vec(self)?))
            .map_err(|_| t!("No se pudo guardar el perfil."))
    }
}
struct Session {
    w: Weak<AppWindow>,
    send: Sender,
    http: reqwest::Client,
    account: Option<Account>,
    prefs: Profile,
    free: bool,
    liked: bool,
    tint: slint::Color,
    cover_index: usize,

    results: Vec<Track>,
    devices: Vec<(String, String)>,
    tab: usize,
    visible: bool,
    track: Option<Track>,
    playing: bool,
    ad: bool,
    at: u64,
    updated: Instant,
    retry: Option<Instant>,
    start: u64,
    cache: VecDeque<(String, String, bool)>,
    lines: Vec<(u64, String)>,
    plain: String,
    #[cfg(windows)]
    silence: native::Silence,
    #[cfg(windows)]
    keys: Option<native::Keys>,
    #[cfg(windows)]
    player: Option<web::Player>,
    serial: usize,
}
// Un error no equivale a una respuesta 204 (sin reproducción).
fn polled(
    result: Result<Value>,
    retry: &mut Option<Instant>,
    now: Instant,
    wait: u64,
) -> Result<Value> {
    *retry = result.is_err().then(|| now + Duration::from_secs(wait));
    result
}

#[test]
fn failed_poll_is_retried_and_empty_success_is_not() {
    let now = Instant::now();
    let mut retry = None;
    for wait in [4, 37] {
        assert!(polled(Err("timeout"), &mut retry, now, wait).is_err());
        assert_eq!(retry, Some(now + Duration::from_secs(wait)));
    }
    assert_eq!(polled(Ok(Value::Null), &mut retry, now, 4), Ok(Value::Null));
    assert_eq!(retry, None);
}
fn progress(position: u64, duration: u64) -> f32 {
    if duration == 0 {
        return 0.0;
    }
    position.min(duration) as f32 / duration as f32
}

#[test]
fn progress_handles_unknown_duration_and_overrun() {
    assert_eq!(progress(50, 0), 0.0);
    assert_eq!(progress(50, 200), 0.25);
    assert_eq!(progress(201, 200), 1.0);
}

pub(super) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
pub(super) async fn run(
    w: Weak<AppWindow>,
    send: Sender,
    mut rx: mpsc::Receiver<Command>,
) -> Result<()> {
    let http = crate::tls::client()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(9))
        .pool_max_idle_per_host(0)
        .user_agent("DisCol DiscolFy/0.5")
        .build()
        .map_err(|_| t!("No se pudo iniciar la conexión segura."))?;
    let path = dir()?;
    let old = path.with_file_name("YuTify").join("perfil.json");
    let migrated = !path.join("perfil.json").exists() && old.is_file();
    let mut prefs: Profile = std::fs::read(if migrated {
        old
    } else {
        path.join("perfil.json")
    })
    .ok()
    .filter(|d| d.len() < 4096)
    .and_then(|d| serde_json::from_slice(&d).ok())
    .unwrap_or_default();
    let account = load()?;
    prefs.spotify = account.is_some();
    if migrated {
        prefs.save()?;
    }
    let mut s = Session {
        w,
        send,
        http,
        account,
        prefs,
        free: false,
        liked: false,
        tint: Default::default(),
        cover_index: 0,
        results: vec![],
        devices: vec![],
        tab: 0,
        visible: true,
        track: None,
        playing: false,
        ad: false,
        at: 0,
        start: 0,
        updated: Instant::now(),
        retry: None,
        cache: Default::default(),
        lines: vec![],
        plain: String::new(),
        serial: 0,
        #[cfg(windows)]
        silence: Default::default(),
        #[cfg(windows)]
        keys: None,
        #[cfg(windows)]
        player: None,
    };
    if s.prefs.keys {
        s.keys(true);
    }
    s.render();
    if s.prefs.spotify
        && let Err(e) = s.init_spotify().await
    {
        s.note(e);
    }
    // La autorización puede tardar minutos. Se espera a la vez que los
    // eventos del reproductor, sin bloquear el fin de un anuncio.
    let mut auth: Option<std::pin::Pin<Box<dyn std::future::Future<Output = Result<Account>>>>> =
        None;
    loop {
        let poll = s.prefs.spotify && (s.playing || s.retry.is_some());
        let sync = s.visible && s.tab == 3 && s.playing && !s.lines.is_empty();
        let position = s.position();
        let delay = s
            .lines
            .iter()
            .find(|l| l.0 > position)
            .map_or(4000, |l| l.0.saturating_sub(position).max(50));
        let pending = s.results.get(s.cover_index).cloned();
        let http = s.http.clone();
        let result = tokio::select! {
        biased;
        c=rx.recv()=>{
            let Some(c)=c else{break};
            if c.0=="connect" {
                let id=if c.2.trim().is_empty(){dl_music::oauth::SPOTIFY_CLIENT_ID}else{c.2.trim()}.to_owned();
                if id.is_empty(){s.note(t!("En Avanzado, introduce el Client ID de tu aplicación de Spotify."));continue;}
                let http=s.http.clone();
                s.note(t!("En Spotify, elige «Continuar con Google» en el navegador."));
                auth=Some(Box::pin(async move {
                    let mut a=Account{id,
                        refresh:Default::default(),access:Default::default()};
                    a.connect(&http, crate::system::open_url, (
                        t!("Puedes cerrar esta ventana y volver a DisCol."),
                        t!("Solicitud no válida."),
                    )).await?;
                    Ok(a)
                }));
                continue
            }
            if c.0=="disconnect"{auth=None;}
            s.command(c).await
        },
        result=async{auth.as_mut().expect("autorización pendiente").await},if auth.is_some()=>{
            auth=None;
            match result{Ok(account)=>s.connected(account).await,Err(e)=>Err(e)}
        },
        _=tokio::time::sleep_until(s.retry.unwrap_or(s.updated+Duration::from_secs(4))),if poll=>s.poll().await,
        _=tokio::time::sleep(Duration::from_millis(delay)),if sync=>{s.show_lyrics();continue},
        image=async { thumbnail(&http,pending.as_ref()?).await }, if pending.is_some()=>{
            let index=s.cover_index;s.cover_index+=1;
            if let Some(pixel)=image{
                s.ui(move|y|y.get_covers().set_row_data(index,pixel.image()));
            }
            continue
        }
        };
        if let Err(e) = result {
            s.note(e)
        }
        s.render();
    }
    Ok(())
}
impl Session {
    fn ui(&self, f: impl FnOnce(DiscolFy<'_>) + Send + 'static) {
        update(&self.w, &self.send, f)
    }
    fn note(&self, msg: &'static str) {
        self.ui(move |y| y.set_note(t!(msg).into()))
    }
    fn position(&self) -> u64 {
        self.at.saturating_add(if self.playing {
            self.updated.elapsed().as_millis() as u64
        } else {
            0
        })
    }
    fn keys(&mut self, on: bool) {
        #[cfg(windows)]
        {
            self.keys = None;
            if on {
                self.keys = native::Keys::start(self.send.clone());
                if self.keys.is_none() {
                    self.note(t!("Otra aplicación usa las teclas multimedia."));
                }
            }
            self.prefs.keys = self.keys.is_some();
        }
        #[cfg(not(windows))]
        {
            let _ = on;
            self.prefs.keys = false;
        }
    }
    fn render(&self) {
        let (title, artist) = if self.ad {
            (t!("Anuncio").to_owned(), "Spotify".to_owned())
        } else {
            self.track
                .as_ref()
                .map(|t| (t.title.clone(), t.artist.clone()))
                .unwrap_or_default()
        };
        let (playing, ad, free) = (self.playing, self.ad, self.free);
        let fraction = self
            .track
            .as_ref()
            .filter(|_| self.visible && !ad)
            .map_or(0.0, |t| progress(self.position(), t.duration));
        let p = &self.prefs;
        let (sp, keys, share, premium, colors) = (p.spotify, p.keys, p.share, p.premium, p.colors);
        let liked = self.liked;
        let tint = if colors {
            self.tint
        } else {
            Default::default()
        };
        let id = self
            .track
            .as_ref()
            .map(|t| t.id.clone())
            .unwrap_or_default();
        let started = self.start.to_string();
        #[cfg(windows)]
        let local = self.player.is_some();
        #[cfg(not(windows))]
        let local = false;
        publish(if share && playing && !ad {
            self.track.as_ref().map(|t| t.activity(self.start))
        } else {
            None
        });
        self.ui(move |y| {
            y.set_title(title.into());
            y.set_artist(artist.into());
            y.set_progress(fraction);
            y.set_playing(playing);
            y.set_ad(ad);
            y.set_free(free);
            y.set_spotify(sp);
            y.set_colors(colors);
            y.set_tint(tint);
            y.set_track_id(id.into());
            y.set_started(started.into());
            y.set_liked(liked);
            y.set_local(local);
            y.set_keys(keys);
            y.set_share(share);
            y.set_premium(premium);
        });
    }
    fn rows(&mut self) {
        self.cover_index = 0;
        let labels: Vec<slint::SharedString> = if self.devices.is_empty() {
            self.results
                .iter()
                .map(|t| {
                    format!(
                        "{}   ·   {}",
                        t.title,
                        match t.kind.as_str() {
                            "artist" => t!("Artista"),
                            "playlist" => t!("Lista"),
                            _ => t.artist.as_str(),
                        }
                    )
                    .into()
                })
                .collect()
        } else {
            self.devices.iter().map(|d| d.1.clone().into()).collect()
        };
        let can_add: Vec<bool> = if self.devices.is_empty() {
            self.results.iter().map(|t| t.kind == "track").collect()
        } else {
            vec![false; labels.len()]
        };
        self.ui(move |y| {
            y.set_covers(
                std::rc::Rc::new(slint::VecModel::from(vec![
                    slint::Image::default();
                    labels.len()
                ]))
                .into(),
            );
            y.set_rows(std::rc::Rc::new(slint::VecModel::from(labels)).into());
            y.set_can_add(std::rc::Rc::new(slint::VecModel::from(can_add)).into());
        });
    }
    async fn api(&mut self, op: Op) -> Result<Value> {
        self.api_retry(op, &mut 0).await
    }
    async fn api_retry(&mut self, op: Op, retry: &mut u64) -> Result<Value> {
        let a = self
            .account
            .as_mut()
            .ok_or(t!("Conecta la cuenta en los ajustes de DiscolFy."))?;
        for i in 0..2 {
            if a.access.is_empty() {
                a.renew(&self.http).await?;
                save(a)?;
            }
            match op.run(&self.http, &a.access, retry).await {
                Err(api::EXPIRED) if i == 0 => a.access = Default::default(),
                r => return r,
            }
        }
        Err(api::EXPIRED)
    }
    async fn init_spotify(&mut self) -> Result<()> {
        let v = self.api(Op::Profile).await?;
        self.free = matches!(v["product"].as_str(), Some("free" | "open"));
        if let Some(product) = v["product"].as_str() {
            self.prefs.premium = product == "premium";
        }
        self.poll().await
    }
    fn control(&self) -> Result<()> {
        if self.ad {
            return Err(t!("Los anuncios de Spotify no se saltan."));
        }
        if !self.prefs.premium || self.free {
            return Err(t!(
                "Spotify gratis permite consultar lo que suena. El control requiere Premium."
            ));
        }
        Ok(())
    }
    async fn poll(&mut self) -> Result<()> {
        if self.retry.is_some_and(|at| at > Instant::now()) {
            return Ok(());
        }
        let mut wait = 4;
        let result = self.api_retry(Op::Playing, &mut wait).await;
        let v = polled(result, &mut self.retry, Instant::now(), wait)?;
        let (playing, ad, at, track) = dl_music::playback(&v);
        #[cfg(windows)]
        self.silence.set(playing && ad && !self.prefs.premium);
        self.ad = ad;
        self.set_track(track, playing, at).await;
        Ok(())
    }
    async fn set_track(&mut self, t: Option<Track>, playing: bool, at: u64) {
        let changed = self.track.as_ref().map(|t| &t.id) != t.as_ref().map(|t| &t.id);
        if changed || !self.playing || at.abs_diff(self.position()) > 1800 {
            self.start = now().saturating_sub(at);
        }
        self.track = t;
        self.playing = playing;
        self.at = at;
        self.updated = Instant::now();
        if changed {
            self.lines.clear();
            self.plain.clear();
            self.liked = false;
            self.tint = Default::default();
            self.ui(|y| {
                y.set_art(Default::default());
                y.set_lyrics(Default::default());
                y.set_verses(Default::default());
                y.set_line_index(-1);
            });
            self.render();
            if let Some(t) = self.track.clone() {
                if let Some(p) = thumbnail(&self.http, &t).await {
                    self.tint = dominant(&p);
                    self.ui(move |y| y.set_art(p.image()));
                }
                if let Ok(v) = self.api(Op::Contains(t.id)).await {
                    self.liked = v[0] == true;
                }
            }
            if self.visible
                && self.tab == 3
                && self.track.is_some()
                && let Err(e) = self.lyrics().await
            {
                self.note(e)
            }
        }
        if self.visible && self.tab == 3 {
            self.show_lyrics();
        }
    }
    async fn lyrics(&mut self) -> Result<()> {
        let t = self
            .track
            .as_ref()
            .ok_or(t!("Elige una canción para ver la letra."))?;
        let key = t.id.clone();
        if !self.cache.iter().any(|c| c.0 == key) {
            let (text, synced) = api::lyrics(&self.http, t).await?;
            if self.cache.len() == 4 {
                self.cache.pop_front();
            }
            self.cache.push_back((key.clone(), text, synced));
        }
        if let Some((_, text, synced)) = self.cache.iter().find(|c| c.0 == key) {
            self.lines = if *synced { dl_music::lrc(text) } else { vec![] };
            self.plain = if self.lines.is_empty() {
                text.clone()
            } else {
                String::new()
            };
        }
        let verses = self
            .lines
            .iter()
            .map(|(_, text)| slint::SharedString::from(text.as_str()))
            .collect::<Vec<_>>();
        self.ui(move |y| y.set_verses(std::rc::Rc::new(slint::VecModel::from(verses)).into()));
        self.show_lyrics();
        Ok(())
    }
    fn show_lyrics(&self) {
        let pos = self.position();
        let i = self.lines.partition_point(|l| l.0 <= pos);
        let text = if self.lines.is_empty() {
            self.plain.clone()
        } else {
            self.lines
                .iter()
                .enumerate()
                .skip(i.saturating_sub(2))
                .take(12)
                .map(|(j, l)| {
                    if j + 1 == i {
                        format!("▶ {}", l.1)
                    } else {
                        l.1.clone()
                    }
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        self.ui(move |y| {
            y.set_line_index(i as i32 - 1);
            y.set_lyrics(text.into());
        });
    }

    async fn connected(&mut self, a: Account) -> Result<()> {
        save(&a)?;
        self.account = Some(a);
        self.prefs.spotify = true;
        self.free = false;
        self.prefs.premium = false;
        self.prefs.save()?;
        self.ui(|y| y.set_tab(0));
        self.note(t!("Cuenta conectada."));
        self.init_spotify().await?;
        if self.visible {
            self.tab = 0;
            self.browse().await?;
        }
        Ok(())
    }
    fn clear_panel(&mut self) {
        self.results = vec![];
        self.devices = vec![];
        self.cache = Default::default();
        self.lines = vec![];
        self.plain = String::new();
        self.ui(|y| {
            y.set_profile(Default::default());
            y.set_lyrics(Default::default());
            y.set_verses(Default::default());
            y.set_line_index(-1);
            y.set_rows(Default::default());
            y.set_covers(Default::default());
            y.set_can_add(Default::default());
        });
    }
    async fn browse(&mut self) -> Result<()> {
        if !self.prefs.spotify {
            return Ok(());
        }
        let ops = match self.tab {
            0 => vec![Op::Recent, Op::Lists, Op::Top],
            1 => vec![Op::Saved],
            3 => return self.lyrics().await,
            5 => vec![Op::Lists],
            6 => vec![Op::Albums],
            7 => vec![Op::Artists],
            8 => vec![Op::Queue],
            9 => vec![Op::Devices],
            10 => vec![Op::TopArtists],
            _ => return Ok(()),
        };
        for op in ops {
            let v = match self.api(op.clone()).await {
                Ok(v) => v,
                Err(e) => {
                    self.note(if e==api::DENIED {t!("Spotify denegó el acceso. Si migraste tu cuenta, vuelve a autorizar los permisos desde Ajustes.")}else{e});
                    continue;
                }
            };
            if matches!(op, Op::Devices) {
                self.devices = v["devices"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|d| d["is_restricted"] != true)
                    .take(32)
                    .filter_map(|d| Some((d["id"].as_str()?.into(), d["name"].as_str()?.into())))
                    .collect();
            } else {
                let mut tracks = op.tracks(&v);
                if self.tab == 0 {
                    let section = match op {
                        Op::Recent => t!("Recientes"),
                        Op::Lists => t!("Tus listas"),
                        _ => t!("Más escuchadas"),
                    };
                    tracks.truncate(6);
                    for t in &mut tracks {
                        t.title = format!("{section}  ·  {}", t.title);
                    }
                }
                if self.tab == 10 {
                    let names = tracks
                        .iter()
                        .map(|t| t.title.as_str())
                        .take(4)
                        .collect::<Vec<_>>()
                        .join(", ");
                    let mut genres = Vec::new();
                    for g in v["items"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .flat_map(|x| x["genres"].as_array().into_iter().flatten())
                        .filter_map(Value::as_str)
                    {
                        if !genres.contains(&g) {
                            genres.push(g);
                        }
                        if genres.len() == 4 {
                            break;
                        }
                    }
                    let profile = format!("DiscolFy · {names}  {}", genres.join(", "))
                        .chars()
                        .take(180)
                        .collect::<String>();
                    if !tracks.is_empty() {
                        self.ui(move |y| y.set_profile(profile.into()));
                    }
                }
                self.results.extend(tracks);
            }
        }
        if self.devices.is_empty() && self.results.is_empty() {
            self.ui(|y| {
                if y.get_note().is_empty() {
                    y.set_note(t!("No hay elementos disponibles.").into());
                }
            });
        }
        self.rows();
        Ok(())
    }
    async fn play(&mut self, id: String, ms: usize) -> Result<()> {
        self.control()?;
        self.api(Op::Play(id, ms.min(86400000) as u64)).await?;
        self.retry = Some(Instant::now() + Duration::from_millis(600));
        Ok(())
    }
    async fn command(&mut self, Command(name, i, text): Command) -> Result<()> {
        if !name.starts_with("web-") && name != "open" && name != "close" {
            self.note("");
        }
        match name.as_str() {
            "open" | "tab" | "close" => {
                self.visible = name != "close";
                self.tab = i;
                self.clear_panel();
                if self.visible {
                    self.browse().await?;
                }
            }
            "disconnect" => {
                for service in [OLD, SERVICE] {
                    match entry(service)?.delete_credential() {
                        Ok(()) | Err(keyring::Error::NoEntry) => {}
                        Err(_) => return Err(t!(STORE)),
                    }
                }
                self.account = None;
                self.prefs.spotify = false;
                self.prefs.premium = false;
                self.free = false;
                self.retry = None;
                self.ad = false;
                #[cfg(windows)]
                {
                    self.silence.set(false);
                    self.player = None;
                }
                self.clear_panel();
                self.ui(|y| y.set_tab(0));
                self.tab = 0;
                self.set_track(None, false, 0).await;
                self.prefs.save()?;
            }
            "share" | "keys" | "colors" | "premium" => {
                match name.as_str() {
                    "share" => self.prefs.share = !self.prefs.share,
                    "keys" => self.keys(!self.prefs.keys),
                    "colors" => self.prefs.colors = !self.prefs.colors,
                    _ => self.prefs.premium = !self.prefs.premium && !self.free,
                }
                self.prefs.save()?;
            }
            "refresh" => self.init_spotify().await?,
            "search" if !text.trim().is_empty() => {
                self.clear_panel();
                let op = Op::Search(text);
                self.results = op.tracks(&self.api(op.clone()).await?);
                if self.results.is_empty() {
                    self.note(t!("No hay resultados."));
                }
                self.rows();
            }
            "select" | "enqueue" => {
                if let Some((id, _)) = self.devices.get(i) {
                    self.control()?;
                    self.api(Op::Transfer(id.clone(), false)).await?;
                    self.retry = Some(Instant::now() + Duration::from_secs(1));
                    self.note(t!("Dispositivo seleccionado."));
                } else if let Some(t) = self.results.get(i).cloned() {
                    if name == "enqueue" && t.kind == "track" {
                        self.control()?;
                        self.api(Op::Enqueue(t.id)).await?;
                        self.note(t!("Canción añadida a la cola de Spotify."));
                    } else {
                        let id = if t.kind == "track" {
                            t.id
                        } else {
                            format!("spotify:{}:{}", t.kind, t.id)
                        };
                        self.play(id, 0).await?;
                    }
                }
            }
            "link" if dl_music::valid(&text) => {
                self.visible = true;
                if !self.prefs.spotify {
                    return Err(t!("Inicia sesión en Spotify y vuelve a pulsar la canción."));
                }
                self.play(text, i).await?;
            }
            "like" if !self.ad => {
                let id = self
                    .track
                    .as_ref()
                    .ok_or(t!("Elige una canción."))?
                    .id
                    .clone();
                self.api(Op::Like(id, !self.liked)).await?;
                self.liked = !self.liked;
            }
            "volume" => {
                self.control()?;
                self.api(Op::Volume(i.min(100) as u8)).await?;
            }
            "next" | "prev" => {
                self.control()?;
                self.api(if name == "next" {
                    Op::Next
                } else {
                    Op::Previous
                })
                .await?;
                self.retry = Some(Instant::now() + Duration::from_millis(600));
            }
            "toggle" => {
                self.control()?;
                self.api(if self.playing {
                    Op::Pause
                } else {
                    Op::Play(String::new(), 0)
                })
                .await?;
                self.at = self.position();
                self.updated = Instant::now();
                self.playing = !self.playing;
                self.start = now().saturating_sub(self.at);
            }
            #[cfg(windows)]
            "local" => {
                self.control()?;
                self.serial = self.serial.wrapping_add(1);
                self.player = web::Player::start(self.send.clone(), self.serial);
                if self.player.is_none() {
                    return Err(t!("WebView2 no está disponible. Usa Spotify Connect."));
                }
                self.note(t!("Conectando el reproductor de Spotify…"));
            }
            #[cfg(not(windows))]
            "local" => return Err(t!("La reproducción local necesita WebView2 en Windows.")),
            #[cfg(windows)]
            "stop" => {
                self.player = None;
                self.retry = Some(Instant::now() + Duration::from_secs(1));
            }
            #[cfg(windows)]
            "web-ready" | "web-error" | "web-close" | "web-token"
                if self.player.as_ref().is_some_and(|p| p.serial == i) =>
            {
                match name.as_str() {
                    "web-token" => {
                        if let Some(a) = self.account.as_mut()
                            && a.renew(&self.http).await.is_ok()
                            && save(a).is_ok()
                            && self.player.as_ref().is_some_and(|p| p.token(&a.access))
                        {
                            return Ok(());
                        }
                    }
                    "web-ready"
                        if !self.ad && self.api(Op::Transfer(text.clone(), true)).await.is_ok() =>
                    {
                        self.note(t!("DiscolFy es el dispositivo activo."));
                        self.retry = Some(Instant::now() + Duration::from_secs(1));
                        return Ok(());
                    }
                    _ => {}
                }
                self.player = None;
                return Err(match text.as_str() {
                    "account_error" => {
                        t!("Spotify exige Premium para sonar aquí. Se mantiene Connect.")
                    }
                    "eme" | "initialization_error" => t!(
                        "WebView2 no pudo iniciar el audio protegido (EME/Widevine). Usa Spotify Connect."
                    ),
                    _ => t!(
                        "No se pudo mantener el reproductor local. Selecciona otro dispositivo en Connect."
                    ),
                });
            }
            _ => {}
        }
        Ok(())
    }
}
async fn thumbnail(http: &reqwest::Client, t: &Track) -> Option<crate::bridge::Pixels> {
    let bytes = api::cover(http, t).await.ok()?;
    let (w, h) = image::ImageReader::new(std::io::Cursor::new(&bytes))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()?;
    if w > 320 || h > 320 {
        return None;
    }
    crate::images::decode(&bytes, 32, 32).ok()
}
fn dominant(p: &crate::bridge::Pixels) -> slint::Color {
    let mut bins = [(0u32, 0u32, 0u32, 0u32); 512];
    let stride = if matches!(p, crate::bridge::Pixels::Rgb(_)) {
        3
    } else {
        4
    };
    for rgb in p.as_bytes().chunks_exact(stride) {
        let [r, g, b] = [rgb[0], rgb[1], rgb[2]].map(u32::from);
        let bin = &mut bins[((r >> 5) * 64 + (g >> 5) * 8 + (b >> 5)) as usize];
        bin.0 += 1;
        bin.1 += r;
        bin.2 += g;
        bin.3 += b;
    }
    let (n, r, g, b) = bins.into_iter().max().unwrap_or_default();
    if n == 0 {
        return Default::default();
    }
    let channel = |v: u32| ((v / n) * 3 / 4 + 60) as u8;
    slint::Color::from_rgb_u8(channel(r), channel(g), channel(b))
}
#[test]
fn old_profile() {
    let p: Profile = serde_json::from_str(
        r#"{"spotify":true,"google":true,"keys":true,"embed":true,"share":true}"#,
    )
    .unwrap();
    assert!(p.spotify && p.keys && p.share && !p.colors);
    let v = serde_json::to_value(p).unwrap();
    assert!(v.get("google").is_none() && v.get("embed").is_none());
}
