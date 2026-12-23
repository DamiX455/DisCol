//! De dónde sale la música. Cada fuente va por su lado: si una falla o
//! tarda, las demás contestan igual.

pub mod archive;
pub mod audius;
pub mod jamendo;
pub mod radio;

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use lily_proto::{Code, Fault, Source, Track};

use crate::db::Db;
use crate::deck::Input;
use crate::net::{Net, Result};

/// Carátulas recordadas de las últimas búsquedas.
const SEEN: usize = 300;

pub struct Sources {
    pub net: Arc<Net>,
    pub db: Arc<Db>,
    settings: Mutex<Settings>,
    /// Dirección de la carátula de lo que devolvieron las fuentes. La que
    /// trae una canción de fuera no vale: podría llevar a cualquier sitio.
    seen: Mutex<Seen>,
    /// Sin red: contesta datos de prueba.
    pub mock: bool,
}

struct Settings {
    enabled: Vec<Source>,
    jamendo: Option<String>,
}

#[derive(Default)]
struct Seen {
    art: HashMap<(Source, String), String>,
    order: VecDeque<(Source, String)>,
}

impl Sources {
    pub fn new(net: Arc<Net>, db: Arc<Db>, mock: bool) -> Self {
        Self {
            net,
            db,
            settings: Mutex::new(Settings {
                enabled: Source::ALL.to_vec(),
                jamendo: None,
            }),
            seen: Mutex::default(),
            mock,
        }
    }

    fn settings(&self) -> MutexGuard<'_, Settings> {
        self.settings.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn enable(&self, sources: Vec<Source>) {
        self.settings().enabled = sources;
    }

    pub fn set_jamendo(&self, client: &str) -> Result<()> {
        let client = client.trim();
        // Va en la dirección: solo letras y números.
        if client.len() > 64 || !client.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err(
                Fault::new(Code::Invalid, "Ese client_id no es válido.").of(Source::Jamendo)
            );
        }
        self.settings().jamendo = (!client.is_empty()).then(|| client.to_owned());
        Ok(())
    }

    /// Las que se pueden usar ahora.
    pub fn active(&self) -> Vec<Source> {
        let settings = self.settings();
        let mut list = settings.enabled.clone();
        list.retain(|s| *s != Source::Jamendo || settings.jamendo.is_some());
        list.dedup();
        list
    }

    /// Comprueba que la fuente está encendida; con Jamendo, da su clave.
    fn allow(&self, source: Source) -> Result<String> {
        let settings = self.settings();
        if !settings.enabled.contains(&source) {
            return Err(Fault::new(Code::Disabled, "Esa fuente está desactivada."));
        }
        match source {
            Source::Jamendo => settings
                .jamendo
                .clone()
                .ok_or_else(|| Fault::new(Code::Disabled, "Jamendo necesita tu client_id.")),
            _ => Ok(String::new()),
        }
    }

    pub fn search(&self, source: Source, query: &str, limit: u32, page: u32) -> Result<Vec<Track>> {
        let query = lily_proto::plain(query, 200);
        let limit = limit.clamp(1, 50);
        let run = || {
            let key = self.allow(source)?;
            if query.is_empty() {
                return Err(Fault::new(Code::Invalid, "Escribe algo que buscar."));
            }
            // La música local de prueba está en la biblioteca, como la de verdad.
            if self.mock && source != Source::Local {
                return Ok(crate::mock::search(source, &query, limit, page));
            }
            match source {
                Source::Audius => audius::search(&self.net, &query, limit, page),
                Source::Jamendo => jamendo::search(&self.net, &key, &query, limit, page),
                Source::Archive => archive::search(&self.net, &query, limit, page),
                Source::Radio => radio::search(&self.net, &query, limit, page),
                Source::Local => self.db.search_local(&query, limit, page * limit),
            }
        };
        self.keep(run().map_err(|f| f.of(source))?)
    }

    /// Datos al día. Un elemento de Internet Archive da todas sus canciones.
    pub fn resolve(&self, track: &Track) -> Result<Vec<Track>> {
        let run = || {
            let key = self.allow(track.source)?;
            if self.mock {
                return Ok(vec![track.clone()]);
            }
            match track.source {
                Source::Audius => Ok(vec![audius::track(&self.net, &track.id)?]),
                Source::Jamendo => Ok(vec![jamendo::track(&self.net, &key, &track.id)?]),
                Source::Archive => archive::tracks(&self.net, &track.id),
                Source::Radio => Ok(vec![radio::station(&self.net, &track.id)?.track]),
                Source::Local => Ok(vec![self.db.local(&track.id)?.0]),
            }
        };
        self.keep(run().map_err(|f| f.of(track.source))?)
    }

    /// Dónde está su sonido. Solo se fía de `source` y de `id`.
    pub fn input(&self, track: &Track) -> Result<Input> {
        let run = || {
            let key = self.allow(track.source)?;
            if self.mock {
                return Ok(Input::Tone {
                    ms: track.dur_ms.clamp(5_000, 600_000),
                });
            }
            match track.source {
                Source::Audius => Ok(audius::input(&track.id)),
                Source::Jamendo => jamendo::input(&self.net, &key, &track.id),
                Source::Archive => archive::input(&self.net, &track.id),
                Source::Radio => radio::input(&self.net, &track.id),
                Source::Local => Ok(Input::File(self.db.local(&track.id)?.1)),
            }
        };
        run().map_err(|f| f.of(track.source))
    }

    /// Dirección de su carátula, preguntando a la fuente si hace falta.
    pub fn art(&self, track: &Track) -> Result<String> {
        let known = {
            let seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
            seen.art.get(&(track.source, track.id.clone())).cloned()
        };
        let art = match (known, track.source) {
            (Some(art), _) => art,
            (None, Source::Archive) => archive::art(&track.id),
            (None, _) => self
                .resolve(track)?
                .into_iter()
                .next()
                .map(|t| t.art)
                .unwrap_or_default(),
        };
        if art.is_empty() {
            return Err(Fault::new(Code::NotFound, "No tiene carátula.").of(track.source));
        }
        Ok(art)
    }

    /// Dónde más está esa carátula, por si el primer servidor no contesta.
    pub fn art_copies(&self, track: &Track) -> Vec<String> {
        match track.source {
            Source::Audius => audius::mirrors(&self.net, &track.id),
            _ => Vec::new(),
        }
    }

    /// Limpia lo que llegó de fuera y recuerda sus carátulas.
    fn keep(&self, tracks: Vec<Track>) -> Result<Vec<Track>> {
        let tracks: Vec<Track> = tracks.into_iter().filter_map(Track::clean).collect();
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        for track in &tracks {
            let key = (track.source, track.id.clone());
            if !track.art.is_empty() && seen.art.insert(key.clone(), track.art.clone()).is_none() {
                seen.order.push_back(key);
            }
        }
        while seen.order.len() > SEEN {
            if let Some(old) = seen.order.pop_front() {
                seen.art.remove(&old);
            }
        }
        Ok(tracks)
    }
}
