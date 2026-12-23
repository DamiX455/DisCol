//! «Adivina la canción»: suena un trozo y las respuestas llegan por el chat.
//! Aquí solo están las reglas y los puntos.

use lily_proto::{Track, plain};

/// Lo que dura el trozo de cada canción.
pub const SNIPPET_MS: u64 = 30_000;
/// Personas en el marcador. Es una llamada: de sobra.
const MAX_PLAYERS: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// No es, o no había ronda.
    Miss,
    /// Acertó la canción: cuántos puntos se lleva.
    Song(u32),
    /// Dijo solo el artista.
    Artist,
    /// Ya la había acertado.
    Again,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Player {
    pub id: u64,
    pub name: String,
    pub points: u32,
}

#[derive(Debug)]
pub struct Game {
    songs: Vec<Track>,
    round: usize,
    open: bool,
    /// Quién acertó ya en esta ronda, en orden.
    hits: Vec<u64>,
    artist: Vec<u64>,
    players: Vec<Player>,
}

impl Game {
    /// Entre 3 y 15 canciones con título.
    pub fn new(songs: Vec<Track>) -> Option<Self> {
        let mut songs: Vec<Track> = songs
            .into_iter()
            .filter(|t| t.dur_ms > 0 && !key(&t.title).is_empty())
            .collect();
        songs.truncate(15);
        (songs.len() >= 3).then_some(Self {
            songs,
            round: 0,
            open: false,
            hits: Vec::new(),
            artist: Vec::new(),
            players: Vec::new(),
        })
    }

    pub fn rounds(&self) -> usize {
        self.songs.len()
    }

    /// La ronda en curso, desde 0.
    pub fn round(&self) -> usize {
        self.round
    }

    pub fn song(&self) -> Option<&Track> {
        self.songs.get(self.round)
    }

    /// Dónde empieza el trozo: pasada la introducción, y con sitio para acabar.
    pub fn starts_at(&self) -> u64 {
        self.song().map_or(0, |t| {
            (t.dur_ms / 4).min(t.dur_ms.saturating_sub(SNIPPET_MS))
        })
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Empieza a sonar: ya valen las respuestas.
    pub fn listen(&mut self) {
        self.open = self.round < self.songs.len();
        self.hits.clear();
        self.artist.clear();
    }

    /// Se acabó el tiempo. Devuelve la canción que era.
    pub fn reveal(&mut self) -> Option<&Track> {
        self.open = false;
        self.songs.get(self.round)
    }

    /// Pasa a la siguiente; `false` si era la última.
    pub fn advance(&mut self) -> bool {
        self.open = false;
        self.round = (self.round + 1).min(self.songs.len());
        self.round < self.songs.len()
    }

    /// Alguien escribe en el chat.
    pub fn answer(&mut self, who: u64, name: &str, text: &str) -> Verdict {
        let Some(song) = self.songs.get(self.round).filter(|_| self.open) else {
            return Verdict::Miss;
        };
        // Una parrafada no es una respuesta.
        if text.chars().count() > 120 {
            return Verdict::Miss;
        }
        let said = key(text);
        let (title, artist) = (key(&song.title), key(&song.artist));
        if matches(&said, &title) {
            if self.hits.contains(&who) {
                return Verdict::Again;
            }
            let points = 3u32.saturating_sub(self.hits.len() as u32).max(1);
            self.hits.push(who);
            self.give(who, name, points);
            return Verdict::Song(points);
        }
        if !artist.is_empty()
            && matches(&said, &artist)
            && !self.artist.contains(&who)
            && !self.hits.contains(&who)
        {
            self.artist.push(who);
            self.give(who, name, 1);
            return Verdict::Artist;
        }
        Verdict::Miss
    }

    fn give(&mut self, who: u64, name: &str, points: u32) {
        if let Some(p) = self.players.iter_mut().find(|p| p.id == who) {
            p.points += points;
        } else if self.players.len() < MAX_PLAYERS {
            self.players.push(Player {
                id: who,
                name: plain(name, 40),
                points,
            });
        }
    }

    /// El marcador, de más a menos puntos.
    pub fn table(&self) -> Vec<Player> {
        let mut out = self.players.clone();
        out.sort_by(|a, b| b.points.cmp(&a.points).then_with(|| a.name.cmp(&b.name)));
        out
    }

    /// El marcador como mensaje, para enviarlo si el usuario quiere.
    pub fn report(&self) -> String {
        let mut out = String::from("**Adivina la canción: marcador**");
        for (i, p) in self.table().iter().take(10).enumerate() {
            let name = crate::friends::quote(&p.name, 40);
            out.push_str(&format!("\n{}. {name}: {}", i + 1, p.points));
        }
        if self.players.is_empty() {
            out.push_str("\nNadie ha acertado todavía.");
        }
        out
    }
}

/// Lo que dijo se parece lo bastante a lo que era.
fn matches(said: &str, right: &str) -> bool {
    if right.is_empty() || said.is_empty() {
        return false;
    }
    if said == right {
        return true;
    }
    let letters = right.chars().count();
    // «creo que es luz de luna»: dentro de una frase, si no es una palabra suelta corta.
    if letters >= 5 && format!(" {said} ").contains(&format!(" {right} ")) {
        return true;
    }
    // Un despiste cada seis letras.
    let slack = letters / 6;
    slack > 0 && said.chars().count().abs_diff(letters) <= slack && distance(said, right) <= slack
}

/// Título o respuesta para comparar: sin tildes, mayúsculas ni lo que va
/// entre paréntesis o detrás de «feat.».
fn key(text: &str) -> String {
    let mut depth = 0;
    let mut out = String::new();
    for c in plain(text, 300).chars() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = (depth - 1).max(0),
            _ if depth > 0 => {}
            '\'' | '’' => {}
            c if c.is_alphanumeric() => out.extend(c.to_lowercase().map(bare)),
            _ if !out.is_empty() && !out.ends_with(' ') => out.push(' '),
            _ => {}
        }
    }
    for mark in [" feat ", " ft ", " remaster"] {
        if let Some(at) = out.find(mark) {
            out.truncate(at);
        }
    }
    out.truncate(out.trim_end().len());
    out
}

fn bare(c: char) -> char {
    match c {
        'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' => 'a',
        'é' | 'è' | 'ê' | 'ë' => 'e',
        'í' | 'ì' | 'î' | 'ï' => 'i',
        'ó' | 'ò' | 'ô' | 'ö' | 'õ' => 'o',
        'ú' | 'ù' | 'û' | 'ü' => 'u',
        'ñ' => 'n',
        'ç' => 'c',
        c => c,
    }
}

/// Cambios de una letra para ir de una a otra.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.chars().enumerate() {
        let mut corner = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let next = (corner + usize::from(x != *y))
                .min(row[j] + 1)
                .min(row[j + 1] + 1);
            corner = std::mem::replace(&mut row[j + 1], next);
        }
    }
    row[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use lily_proto::Source;

    fn song(title: &str, artist: &str) -> Track {
        Track {
            source: Source::Audius,
            id: "a".into(),
            title: title.into(),
            artist: artist.into(),
            album: String::new(),
            dur_ms: 200_000,
            art: String::new(),
            genre: String::new(),
            link: String::new(),
        }
    }

    fn game() -> Game {
        Game::new(vec![
            song("Luz de Luna (Remix) feat. Otro", "Rosalía"),
            song("Sí", "Dúo"),
            song("Tercera", "Nadie"),
        ])
        .unwrap()
    }

    #[test]
    fn points_go_down_with_each_hit() {
        let mut g = game();
        assert_eq!(g.answer(1, "Ana", "luz de luna"), Verdict::Miss);
        g.listen();
        assert_eq!(g.answer(1, "Ana", "rosalia!"), Verdict::Artist);
        assert_eq!(g.answer(1, "Ana", "Rosalía"), Verdict::Miss);
        assert_eq!(
            g.answer(1, "Ana", "creo que es LUZ DE LUNA"),
            Verdict::Song(3)
        );
        assert_eq!(g.answer(1, "Ana", "luz de luna"), Verdict::Again);
        assert_eq!(g.answer(2, "Beto", "lus de luna"), Verdict::Song(2));
        assert_eq!(g.answer(3, "Cira", "luz de luna"), Verdict::Song(1));
        assert_eq!(g.answer(4, "Dani", "luz de luna"), Verdict::Song(1));
        assert_eq!(g.answer(5, "Eva", "sol"), Verdict::Miss);
        assert_eq!(g.reveal().unwrap().artist, "Rosalía");
        assert_eq!(g.answer(5, "Eva", "luz de luna"), Verdict::Miss);
        let table: Vec<_> = g.table().into_iter().map(|p| (p.name, p.points)).collect();
        assert_eq!(table[0], ("Ana".into(), 4));
        assert_eq!(table[1], ("Beto".into(), 2));
        assert!(g.report().contains("1. Ana: 4"));
    }

    #[test]
    fn short_titles_need_the_exact_word() {
        let mut g = game();
        assert!(g.advance());
        g.listen();
        assert_eq!(g.answer(1, "A", "sí claro, espera"), Verdict::Miss);
        assert_eq!(g.answer(1, "A", "no"), Verdict::Miss);
        assert_eq!(g.answer(1, "A", "SI"), Verdict::Song(3));
        assert!(g.advance());
        assert!(!g.advance());
        g.listen();
        assert!(!g.is_open() && g.song().is_none());
    }

    #[test]
    fn it_needs_songs_with_an_end() {
        let mut radio = song("Radio", "x");
        radio.dur_ms = 0;
        assert!(Game::new(vec![radio, song("a", ""), song("b", "")]).is_none());
        let g = game();
        assert_eq!(g.starts_at(), 50_000);
        assert_eq!((g.rounds(), g.round()), (3, 0));
    }

    #[test]
    fn floods_are_not_answers() {
        let mut g = game();
        g.listen();
        assert_eq!(g.answer(1, "x", &"luz de luna ".repeat(50)), Verdict::Miss);
        for who in 0..500 {
            g.answer(who, "bot", "luz de luna");
        }
        assert_eq!(g.table().len(), MAX_PLAYERS);
    }
}
