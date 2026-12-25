//! De dónde sale la música. Cada fuente va por su lado: si una falla o
//! tarda, las demás contestan igual.

pub mod archive;
pub mod audius;
pub mod commons;
pub mod funkwhale;
pub mod jamendo;
pub mod radio;
pub mod rights;

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use lily_proto::{Code, Fault, Rights, Source, Track, Version, valid_isrc};

use crate::catalog::apple;
use crate::db::Db;
use crate::deck::Input;
use crate::net::{Net, Result};

/// Carátulas recordadas de las últimas búsquedas.
const SEEN: usize = 300;
/// Lo que se espera antes de insistir a quien dice que está ocupado.
const BREATH: Duration = Duration::from_secs(2);

/// Una canción de una fuente, con lo que hace falta para juntarla con otras.
#[derive(Clone, Debug)]
pub struct Hit {
    pub track: Track,
    /// Con qué permiso se oye y de quién es.
    pub rights: Rights,
    /// La puso ahí su autor, o alguien lo revisa. Si no, puede no ser lo que
    /// dice su título.
    pub sure: bool,
    /// Solo si la fuente lo dice; si no, se mira en el título.
    pub version: Option<Version>,
    pub isrc: String,
    pub year: u16,
    pub bpm: u16,
    /// Dos letras.
    pub language: String,
    /// Veces que se oyó en esa fuente.
    pub plays: u64,
}

impl From<Track> for Hit {
    fn from(track: Track) -> Self {
        Self {
            track,
            rights: Rights::default(),
            sure: true,
            version: None,
            isrc: String::new(),
            year: 0,
            bpm: 0,
            language: String::new(),
            plays: 0,
        }
    }
}

impl Hit {
    pub fn clean(mut self) -> Option<Self> {
        self.track = self.track.clean()?;
        self.rights = self.rights.clean();
        self.isrc.retain(|c| c.is_ascii_alphanumeric());
        self.isrc.make_ascii_uppercase();
        if !valid_isrc(&self.isrc) {
            self.isrc.clear();
        }
        Some(self)
    }
}

/// «240.9» o «4:00», en segundos.
fn seconds(text: &str) -> f64 {
    text.split(':')
        .try_fold(0., |sum, part| {
            Some(sum * 60. + part.trim().parse::<f64>().ok()?)
        })
        .unwrap_or(0.)
}

/// El año de «2007-06-19…», o 0.
pub fn year(date: &str) -> u16 {
    let year = date.get(..4).and_then(|y| y.parse().ok()).unwrap_or(0);
    if (1860..=2200).contains(&year) {
        year
    } else {
        0
    }
}

/// Golpes por minuto, si pueden ser verdad.
pub fn bpm(value: f64) -> u16 {
    if (30. ..=300.).contains(&value) {
        value.round() as u16
    } else {
        0
    }
}

/// ccMixter contesta 403 a quien pide sus archivos fuera de su página. No se
/// rodea: ni se busca allí ni suena.
fn closed() -> Fault {
    Fault::new(Code::Unsupported, "ccMixter solo se oye en su página.")
}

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
    /// De qué tienda salen los fragmentos de Apple Music; `None`, apagados.
    previews: Option<String>,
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
                previews: None,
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

    /// Enciende los fragmentos de Apple Music con el país de su tienda.
    pub fn set_previews(&self, country: Option<String>) {
        self.settings().previews = country;
    }

    /// Las que se pueden usar ahora.
    pub fn active(&self) -> Vec<Source> {
        let settings = self.settings();
        let mut list = settings.enabled.clone();
        list.retain(|s| match s {
            Source::Ccmixter => false,
            Source::Jamendo => settings.jamendo.is_some(),
            _ => true,
        });
        list.dedup();
        list
    }

    /// Comprueba que la fuente está encendida; con Jamendo, da su clave, y con
    /// los fragmentos, el país.
    fn allow(&self, source: Source) -> Result<String> {
        let settings = self.settings();
        if source == Source::Ccmixter {
            return Err(closed());
        }
        if source == Source::Preview {
            return settings
                .previews
                .clone()
                .ok_or_else(|| Fault::new(Code::Disabled, "Los fragmentos están desactivados."));
        }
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
        let hits = self.hits(source, query, limit, page)?;
        Ok(hits.into_iter().map(|h| h.track).collect())
    }

    /// Lo mismo, con todo lo que la fuente dice de cada una.
    pub fn hits(&self, source: Source, query: &str, limit: u32, page: u32) -> Result<Vec<Hit>> {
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
                Source::Radio => {
                    let stations = radio::search(&self.net, &query, limit, page)?;
                    Ok(stations.into_iter().map(Hit::from).collect())
                }
                Source::Local => self.db.local_hits(&query, limit, page * limit),
                Source::Commons => commons::search(&self.net, &query, limit, page),
                Source::Funkwhale => funkwhale::search(&self.net, &query, limit, page),
                // No es un sitio donde buscar: salen con el catálogo.
                Source::Preview => Ok(Vec::new()),
                Source::Ccmixter => Err(closed()),
            }
        };
        self.keep(run().map_err(|f| f.of(source))?)
    }

    /// Las canciones de una lista pública.
    pub fn list(&self, source: Source, id: &str) -> Result<Vec<Track>> {
        let run = || {
            self.allow(source)?;
            if !lily_proto::valid_id(source, id) {
                return Err(Fault::new(Code::Invalid, "Esa lista no es válida."));
            }
            if self.mock {
                return Ok(crate::mock::search(source, "x", 10, 0));
            }
            match source {
                Source::Audius => audius::list(&self.net, id),
                _ => Err(Fault::new(Code::Unsupported, "Esa fuente no tiene listas.")),
            }
        };
        let hits = self.keep(run().map_err(|f| f.of(source))?)?;
        Ok(hits.into_iter().map(|h| h.track).collect())
    }

    /// Datos al día. Un elemento de Internet Archive da todas sus canciones.
    pub fn resolve(&self, track: &Track) -> Result<Vec<Track>> {
        Ok(self.fresh(track)?.into_iter().map(|h| h.track).collect())
    }

    fn fresh(&self, track: &Track) -> Result<Vec<Hit>> {
        let run = || {
            let key = self.allow(track.source)?;
            if self.mock {
                return Ok(vec![crate::mock::hit(track.clone())]);
            }
            match track.source {
                Source::Audius => Ok(vec![audius::track(&self.net, &track.id)?]),
                Source::Jamendo => Ok(vec![jamendo::track(&self.net, &key, &track.id)?]),
                Source::Archive => archive::tracks(&self.net, &track.id),
                Source::Radio => Ok(vec![radio::station(&self.net, &track.id)?.track.into()]),
                Source::Local => Ok(vec![self.db.local(&track.id)?.0.into()]),
                Source::Ccmixter => Err(closed()),
                Source::Commons => Ok(vec![commons::track(&self.net, &track.id)?]),
                Source::Funkwhale => Ok(vec![funkwhale::track(&self.net, &track.id)?]),
                Source::Preview => Ok(vec![apple::piece(&self.net, &key, &track.id)?.0.into()]),
            }
        };
        self.keep(run().map_err(|f| f.of(track.source))?)
    }

    /// Con qué permiso se oye y de quién es: lo que ya se sabe, o lo que diga
    /// ahora la fuente. Vacío en las del disco y en las emisoras.
    pub fn rights(&self, track: &Track) -> Result<Rights> {
        if matches!(
            track.source,
            Source::Local | Source::Radio | Source::Preview
        ) {
            return Ok(Rights::default());
        }
        if let Some(rights) = self.db.rights(track) {
            return Ok(rights);
        }
        let hits = self.fresh(track)?;
        let mine = hits.iter().find(|h| h.track.same(track)).or(hits.first());
        let rights = mine.map(|h| h.rights.clone()).unwrap_or_default();
        self.db.save_rights(track, &rights);
        Ok(rights)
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
                Source::Ccmixter => Err(closed()),
                Source::Commons => commons::input(&self.net, &track.id),
                Source::Funkwhale => funkwhale::input(&self.net, &track.id),
                Source::Preview => Ok(apple::piece(&self.net, &key, &track.id)?.1),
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

    /// Limpia lo que llegó de fuera y recuerda sus carátulas y sus licencias.
    fn keep(&self, hits: Vec<Hit>) -> Result<Vec<Hit>> {
        let hits: Vec<Hit> = hits.into_iter().filter_map(Hit::clean).collect();
        self.db.remember(&hits);
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        for track in hits.iter().map(|h| &h.track) {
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
        Ok(hits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::out::Out;

    #[test]
    fn nothing_is_offered_that_will_not_sound() {
        let net = Arc::new(Net::new(Out::new(std::io::sink())));
        let sources = Sources::new(net, Arc::new(Db::memory()), false);
        // Aunque la app la encienda; y Jamendo, solo con su clave.
        let asked = [Source::Jamendo, Source::Ccmixter, Source::Commons];
        sources.enable(asked.to_vec());
        assert_eq!(sources.active(), [Source::Commons]);
        let code = |found: Result<Vec<Track>>| found.unwrap_err().code;
        assert_eq!(
            code(sources.search(Source::Ccmixter, "piano", 5, 0)),
            Code::Unsupported
        );
    }
}
