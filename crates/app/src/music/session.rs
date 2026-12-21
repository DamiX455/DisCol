use super::*;
use dl_music::{
    Queue, Track,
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
    google: bool,
    share: bool,
    keys: bool,
    embed: bool,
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
    accounts: [Option<Account>; 2],
    prefs: Profile,
    free: bool,
    queue: Queue,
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
fn now() -> u64 {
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
        .user_agent("DisCol YuTify/0.4")
        .build()
        .map_err(|_| t!("No se pudo iniciar la conexión segura."))?;
    let mut prefs: Profile = std::fs::read(dir()?.join("perfil.json"))
        .ok()
        .filter(|d| d.len() < 4096)
        .and_then(|d| serde_json::from_slice(&d).ok())
        .unwrap_or_default();
    let accounts = [load(false)?, load(true)?];
    prefs.spotify = accounts[0].is_some();
    prefs.google = accounts[1].is_some();
    let mut s = Session {
        w,
        send,
        http,
        accounts,
        prefs,
        free: false,
        queue: Default::default(),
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
        let poll = s.prefs.spotify && (s.playing || s.retry.is_some()) && !s.youtube();
        let sync = s.visible && s.tab == 3 && s.playing && !s.lines.is_empty();
        let position = s.position();
        let delay = s
            .lines
            .iter()
            .find(|l| l.0 > position)
            .map_or(4000, |l| l.0.saturating_sub(position).max(50));
        let result = tokio::select! {
        c=rx.recv()=>{
            let Some(c)=c else{break};
            if c.0=="connect" && c.1<2 {
                let http=s.http.clone();
                s.note(t!("Autoriza la cuenta en el navegador. Apagar YuTify cancela la espera."));
                auth=Some(Box::pin(async move {
                    let mut a=Account{google:c.1==1,id:c.2.trim().into(),secret:c.3,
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
        _=tokio::time::sleep(Duration::from_millis(delay)),if sync=>{s.show_lyrics();continue}
        };
        if let Err(e) = result {
            s.note(e)
        }
        s.render();
    }
    Ok(())
}
impl Session {
    fn ui(&self, f: impl FnOnce(Yutify<'_>) + Send + 'static) {
        update(&self.w, &self.send, f)
    }
    fn note(&self, msg: &'static str) {
        self.ui(move |y| y.set_note(t!(msg).into()))
    }
    fn youtube(&self) -> bool {
        self.track.as_ref().is_some_and(|t| t.youtube)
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
        let p = &self.prefs;
        let (sp, go, keys, share, embed, premium) =
            (p.spotify, p.google, p.keys, p.share, p.embed, p.premium);
        publish(if share && playing && !ad {
            self.track.as_ref().map(|t| t.activity(self.start))
        } else {
            None
        });
        self.ui(move |y| {
            y.set_title(title.into());
            y.set_artist(artist.into());
            y.set_playing(playing);
            y.set_ad(ad);
            y.set_free(free);
            y.set_spotify(sp);
            y.set_google(go);
            y.set_keys(keys);
            y.set_share(share);
            y.set_embed(embed);
            y.set_premium(premium);
        });
    }
    fn rows(&self) {
        if !self.visible {
            return;
        }
        let label = |track: &Track| track.label(t!("Lista"));
        let labels: Vec<String> = if self.tab == 0 {
            self.queue
                .items
                .iter()
                .enumerate()
                .map(|(i, t)| {
                    if Some(i) == self.queue.current {
                        format!("▶ {}", label(t))
                    } else {
                        label(t)
                    }
                })
                .collect()
        } else if !self.devices.is_empty() {
            self.devices.iter().map(|d| d.1.clone()).collect()
        } else {
            self.results.iter().map(label).collect()
        };
        let devices = !self.devices.is_empty();
        self.ui(move |y| {
            y.set_devices(devices);
            y.set_rows(
                std::rc::Rc::new(slint::VecModel::from(
                    labels
                        .into_iter()
                        .map(slint::SharedString::from)
                        .collect::<Vec<_>>(),
                ))
                .into(),
            );
        });
    }
    async fn api(&mut self, op: Op) -> Result<Value> {
        self.api_retry(op, &mut 0).await
    }
    async fn api_retry(&mut self, op: Op, retry: &mut u64) -> Result<Value> {
        let google = op.google();
        let a = self.accounts[google as usize]
            .as_mut()
            .ok_or(t!("Conecta la cuenta en los ajustes de YuTify."))?;
        for i in 0..2 {
            if a.access.is_empty() {
                a.renew(&self.http).await?;
                save(a)?;
            }
            match op.run(&self.http, &a.access, retry).await {
                Err(api::EXPIRED) if i == 0 => a.access = Default::default(),
                Err(api::DENIED) if google => {
                    return Err(t!(
                        "Google denegó el acceso. Revisa los permisos y la cuota."
                    ));
                }
                Err(api::DENIED) if !matches!(op, Op::Profile | Op::Playing) => {
                    self.prefs.premium = false;
                    return Err(api::DENIED);
                }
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
        let ended = self.playing
            && !self.ad
            && self.track.as_ref().is_some_and(|old| {
                old.duration > 0
                    && self.position().saturating_add(1200) >= old.duration
                    && track.as_ref().is_none_or(|t| t.id != old.id || at < 1500)
            });
        self.ad = ad;
        self.set_track(track, playing, at).await;
        if ended
            && !ad
            && let Some(i) = self.queue.step(true)
        {
            return self.select(i).await;
        }
        Ok(())
    }
    async fn set_track(&mut self, t: Option<Track>, playing: bool, at: u64) {
        let changed = self.track.as_ref().map(|t| (&t.id, t.youtube))
            != t.as_ref().map(|t| (&t.id, t.youtube));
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
            self.ui(|y| {
                y.set_art(Default::default());
                y.set_lyrics(Default::default());
            });
            self.render();
            if let Some(t) = &self.track
                && let Ok(bytes) = api::cover(&self.http, t).await
                && let Ok((w, h)) = image::ImageReader::new(std::io::Cursor::new(&bytes))
                    .with_guessed_format()
                    .map_err(|_| ())
                    .and_then(|r| r.into_dimensions().map_err(|_| ()))
                && w <= 320
                && h <= 320
                && let Ok(p) = crate::images::decode(&bytes, 24, 24)
            {
                self.ui(move |y| y.set_art(p.image()));
            }
            if self.visible
                && self.tab == 3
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
        let key = format!("{}:{}", t.youtube, t.id);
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
        self.ui(move |y| y.set_lyrics(text.into()));
    }

    async fn select(&mut self, i: usize) -> Result<()> {
        let mut track = self
            .queue
            .items
            .get(i)
            .cloned()
            .ok_or(t!("Elige una pista."))?;
        if self.ad {
            return Err(t!("Espera a que termine el anuncio."));
        }
        if track.youtube {
            if !self.youtube() && self.playing {
                self.control()?;
                self.api(Op::Pause).await?;
            }
            #[cfg(windows)]
            {
                self.player = None;
            }
            if track.duration == 0
                && let Ok(d) = self.api(Op::Duration(track.id.clone())).await
            {
                track.duration = dl_music::iso_duration(
                    d["items"][0]["contentDetails"]["duration"]
                        .as_str()
                        .unwrap_or_default(),
                );
            }
            if self.prefs.embed {
                #[cfg(windows)]
                {
                    self.serial = self.serial.wrapping_add(1);
                    self.player =
                        web::Player::start(track.id.clone(), self.send.clone(), self.serial);
                    if self.player.is_none() {
                        self.browser(&track)
                    }
                }
                #[cfg(not(windows))]
                self.browser(&track);
            } else {
                self.browser(&track)
            }
            self.set_track(Some(track), false, 0).await;
        } else {
            self.control()?;
            #[cfg(windows)]
            {
                self.player = None;
            }
            self.playing = false;
            self.api(Op::Play(track.id.clone())).await?;
            self.set_track(Some(track), true, 0).await;
        }
        self.queue.current = Some(i);
        if self.tab == 0 {
            self.rows();
        }
        Ok(())
    }
    fn browser(&self, t: &Track) {
        crate::system::open_url(&format!("https://music.youtube.com/watch?v={}", t.id));
        self.note(t!(
            "El navegador controla esta pista. Pausa la pestaña antes de cambiar de fuente."
        ));
    }
    async fn browse(&mut self, op: Op) -> Result<()> {
        if !op.google() {
            self.control()?;
        }
        self.results.clear();
        self.devices.clear();
        self.rows();
        let v = self.api(op.clone()).await?;
        if matches!(op, Op::Devices) {
            self.devices = v["devices"]
                .as_array()
                .into_iter()
                .flatten()
                .take(32)
                .filter_map(|d| Some((d["id"].as_str()?.into(), d["name"].as_str()?.into())))
                .collect();
        } else {
            self.results = op.tracks(&v);
        }
        if self.devices.is_empty() && self.results.is_empty() {
            self.note(t!("No hay resultados."))
        }
        self.rows();
        Ok(())
    }
    async fn connected(&mut self, a: Account) -> Result<()> {
        save(&a)?;
        let google = a.google;
        self.accounts[google as usize] = Some(a);
        if google {
            self.prefs.google = true;
        } else {
            self.prefs.spotify = true;
            self.prefs.premium = false;
            self.free = false;
        }
        self.prefs.save()?;
        self.note(t!("Cuenta conectada."));
        if !google && !self.youtube() {
            self.init_spotify().await?;
        }
        Ok(())
    }
    async fn command(&mut self, Command(name, i, text, _): Command) -> Result<()> {
        if !name.starts_with("web-") && name != "close" && name != "open" {
            self.note("");
        }
        match name.as_str() {
            "open" => {
                self.visible = true;
                self.tab = 0;
                self.rows();
                if !self.prefs.spotify && !self.prefs.google {
                    self.note(t!("Abre Ajustes para conectar una cuenta."))
                }
            }
            "close" | "tab" => {
                self.visible = name == "tab";
                self.tab = i;
                self.results = vec![];
                self.devices = vec![];
                self.plain = String::new();
                self.lines = vec![];
                self.ui(|y| {
                    y.set_rows(Default::default());
                    y.set_lyrics(Default::default());
                });
                if self.visible {
                    self.rows();
                    if i == 3 {
                        self.lyrics().await?
                    }
                }
            }
            "disconnect" if i < 2 => {
                match entry(i == 1)?.delete_credential() {
                    Ok(()) | Err(keyring::Error::NoEntry) => {}
                    Err(_) => return Err(t!(STORE)),
                }
                self.accounts[i] = None;
                if i == 0 {
                    self.retry = None;
                    self.prefs.spotify = false;
                    self.prefs.premium = false;
                    self.free = false;
                    self.ad = false;
                    #[cfg(windows)]
                    self.silence.set(false);
                } else {
                    self.prefs.google = false;
                    #[cfg(windows)]
                    {
                        self.player = None;
                    }
                }
                if self.youtube() == (i == 1) {
                    self.set_track(None, false, 0).await;
                }
                self.queue = Queue::default();
                self.cache.clear();
                self.prefs.save()?;
            }
            "share" | "embed" | "keys" | "premium" => {
                match name.as_str() {
                    "share" => self.prefs.share = !self.prefs.share,
                    "embed" => self.prefs.embed = !self.prefs.embed,
                    "keys" => self.keys(!self.prefs.keys),
                    _ => self.prefs.premium = !self.prefs.premium && !self.free,
                }
                self.prefs.save()?;
            }
            "refresh" => {
                if self.youtube() {
                    #[cfg(windows)]
                    {
                        self.player = None;
                    }
                }
                self.init_spotify().await?;
            }
            "search" if !text.trim().is_empty() => {
                self.browse(if i == 1 {
                    Op::Find(text)
                } else {
                    Op::Search(text)
                })
                .await?
            }
            "web-search" => {
                let mut url = reqwest::Url::parse("https://music.youtube.com/search")
                    .map_err(|_| t!("No se pudo abrir YouTube Music."))?;
                url.query_pairs_mut().append_pair("q", text.trim());
                crate::system::open_url(url.as_str());
            }
            "saved" => self.browse(Op::Saved).await?,
            "remote" => self.browse(Op::Queue).await?,
            "lists" => self.browse(Op::Lists).await?,
            "likes" => self.browse(Op::Likes).await?,
            "devices" => self.browse(Op::Devices).await?,
            "volume" => {
                self.control()?;
                self.api(Op::Volume(i.min(100) as u8)).await?;
            }
            "remove" => {
                self.queue.remove(i);
                self.rows();
            }
            "select" | "add" | "enqueue" | "browser" => {
                if !self.devices.is_empty() {
                    if let Some((id, _)) = self.devices.get(i) {
                        self.control()?;
                        self.api(Op::Transfer(id.clone())).await?;
                        self.note(t!("Dispositivo seleccionado."));
                    }
                } else {
                    let Some(t) = (if self.tab == 0 {
                        &self.queue.items
                    } else {
                        &self.results
                    })
                    .get(i)
                    .cloned() else {
                        return Ok(());
                    };
                    if t.list {
                        self.browse(Op::Videos(t.id)).await?;
                    } else if name == "enqueue" {
                        if t.youtube {
                            return Err(t!(
                                "Solo las pistas de Spotify se pueden enviar a Connect."
                            ));
                        }
                        self.control()?;
                        self.api(Op::Enqueue(t.id)).await?;
                        self.note(t!("Pista enviada a Spotify Connect."));
                    } else if name == "add" {
                        self.queue.add(t)?;
                        self.note(t!("Pista añadida a la cola."));
                    } else {
                        let j = if self.tab == 0 { i } else { self.queue.add(t)? };
                        let embed = self.prefs.embed;
                        if name == "browser" {
                            self.prefs.embed = false;
                        }
                        let result = self.select(j).await;
                        self.prefs.embed = embed;
                        result?;
                    }
                }
            }
            "next" | "prev" => {
                let next = name == "next";
                if let Some(j) = self.queue.step(next) {
                    self.select(j).await?;
                } else if !self.youtube() {
                    self.control()?;
                    self.api(if next { Op::Next } else { Op::Previous }).await?;
                    self.poll().await?;
                }
            }
            "toggle" => {
                if self.youtube() {
                    #[cfg(windows)]
                    if let Some(p) = &self.player {
                        p.play(!self.playing);
                        return Ok(());
                    }
                    if let Some(t) = &self.track {
                        self.browser(t)
                    }
                } else if self.track.is_none() && !self.queue.items.is_empty() {
                    self.select(0).await?;
                } else {
                    self.control()?;
                    self.api(if self.playing {
                        Op::Pause
                    } else {
                        Op::Play(String::new())
                    })
                    .await?;
                    self.at = self.position();
                    self.updated = Instant::now();
                    self.playing = !self.playing;
                    self.start = now().saturating_sub(self.at);
                }
            }
            #[cfg(windows)]
            "web-close" | "web-error" | "web-state"
                if self.player.as_ref().is_some_and(|p| p.serial == i) =>
            {
                if name != "web-state" || text == "error" {
                    self.player = None;
                    self.playing = false;
                    if name == "web-error" || text == "error" {
                        if let Some(t) = &self.track {
                            self.browser(t)
                        }
                    } else {
                        self.set_track(None, false, 0).await;
                    }
                } else {
                    let mut fields = text.split(',');
                    let state = fields.next().unwrap_or("");
                    let at = fields
                        .next()
                        .and_then(|v| v.parse::<u64>().ok())
                        .unwrap_or_default()
                        .min(86400000);
                    let mut track = self.track.clone();
                    if let Some(t) = &mut track
                        && let Some(d) = fields
                            .next()
                            .and_then(|v| v.parse::<u64>().ok())
                            .filter(|v| *v > 0)
                    {
                        t.duration = d.min(86400000);
                    }
                    self.set_track(track, state == "1", at).await;
                    if state == "0"
                        && let Some(j) = self.queue.step(true)
                    {
                        self.select(j).await?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}
