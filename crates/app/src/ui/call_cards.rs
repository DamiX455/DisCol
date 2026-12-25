//! Lo que decide la vista de llamada, sin ventana: qué tarjetas hay y en qué
//! orden, en cuántas columnas quedan más grandes, qué alto toca y lo que se
//! guarda en `llamada.ini`.

use slint::{Model, VecModel};

use crate::{CallCard, CallTile};

/// Hueco entre tarjetas y ancho mínimo (px lógicos), como en
/// `call-screen.slint`.
const GAP: f32 = 8.0;
const MIN_WIDTH: f32 = 112.0;

/// Lo que ocupa en el escenario una cara de lado 1: a lo ancho con su hueco y a
/// lo alto con sitio para subir y crecer al hablar. Debajo, el nombre (px).
/// Como en `call-stage.slint`.
const SEAT_WIDE: f32 = 1.25;
const SEAT_RISE: f32 = 1.19;
const SEAT_FOOT: f32 = 30.0;
const MIN_FACE: f32 = 44.0;

/// Ancho de la tarjeta 16:9 con `n` en `cols` columnas.
fn tile(n: i32, cols: i32, w: f32, h: f32) -> f32 {
    let rows = (n + cols - 1) / cols;
    let by_width = (w - (cols - 1) as f32 * GAP) / cols as f32;
    let by_height = (h - (rows - 1) as f32 * GAP) / rows as f32 * 16.0 / 9.0;
    by_width.min(by_height)
}

/// Lado de la cara con `n` en `cols` columnas.
fn face(n: i32, cols: i32, w: f32, h: f32) -> f32 {
    let rows = (n + cols - 1) / cols;
    (w / cols as f32 / SEAT_WIDE).min((h / rows as f32 - SEAT_FOOT) / SEAT_RISE)
}

/// Columnas con las que `n` tarjetas 16:9 quedan más grandes en `w`×`h`; con
/// `n` negativo, `-n` caras del escenario. Si ni así llegan al tamaño mínimo,
/// las que caben a lo ancho (se desplaza).
pub fn columns(n: i32, w: f32, h: f32) -> i32 {
    type Size = fn(i32, i32, f32, f32) -> f32;
    let (size, least, across): (Size, f32, f32) = if n < 0 {
        (face, MIN_FACE, w / (MIN_FACE * SEAT_WIDE))
    } else {
        (tile, MIN_WIDTH, (w + GAP) / (MIN_WIDTH + GAP))
    };
    let n = n.saturating_abs().clamp(1, 64);
    let mut best = (1, size(n, 1, w, h));
    for cols in 2..=n {
        let side = size(n, cols, w, h);
        if side > best.1 {
            best = (cols, side);
        }
    }
    if best.1 >= least {
        return best.0;
    }
    (across.floor() as i32).clamp(1, n)
}

fn card(t: &CallTile, stream: bool, focused: bool) -> CallCard {
    CallCard {
        id: t.id.clone(),
        name: t.name.clone(),
        avatar: t.avatar.clone(),
        initials: t.initials.clone(),
        stream,
        camera: t.camera && !stream,
        speaking: t.speaking && !stream,
        level: if stream { 0 } else { t.level },
        tinted: t.tinted,
        tint: t.tint,
        mute: t.mute,
        deaf: t.deaf,
        pending: t.pending,
        me: t.me,
        focused,
    }
}

/// Las tarjetas de la llamada: primero los directos, cada uno en la suya;
/// luego las personas. Solo la cámara ampliada va al final para la tira. Con
/// `hide_idle`, sin quien no tiene vídeo, salvo que no quedara nadie.
pub fn cards(tiles: &[CallTile], focus: Option<(u64, bool)>, hide_idle: bool) -> Vec<CallCard> {
    let on = |t: &CallTile, stream: bool| {
        focus.is_some_and(|(user, s)| s == stream && t.id.parse() == Ok(user))
    };
    let mut out: Vec<CallCard> = tiles
        .iter()
        .filter(|t| t.stream)
        .map(|t| card(t, true, on(t, true)))
        .collect();
    let seen = |t: &&CallTile| !hide_idle || t.camera || t.pending;
    let people: Vec<CallCard> = tiles
        .iter()
        .filter(seen)
        .map(|t| card(t, false, on(t, false)))
        .collect();
    if out.is_empty() && people.is_empty() {
        out.extend(tiles.iter().map(|t| card(t, false, false)));
    } else {
        out.extend(people);
    }
    if let Some(at) = out.iter().position(|c| c.focused && !c.stream) {
        let focused = out.remove(at);
        out.push(focused);
    }
    out
}

/// Pone `new` en la lista tocando solo lo que cambia: quien sigue conserva su
/// tarjeta (y puede deslizarse a su sitio nuevo), quien llega se añade y quien
/// se va se quita.
pub fn sync(model: &VecModel<CallCard>, new: Vec<CallCard>) {
    let same = |a: &CallCard, b: &CallCard| a.id == b.id && a.stream == b.stream;
    for i in (0..model.row_count()).rev() {
        let old = model.row_data(i);
        if !old.is_some_and(|old| new.iter().any(|card| same(card, &old))) {
            model.remove(i);
        }
    }
    for (i, card) in new.into_iter().enumerate() {
        let at = (i..model.row_count())
            .find(|&j| model.row_data(j).is_some_and(|old| same(&old, &card)));
        if at != Some(i) {
            if let Some(at) = at {
                model.remove(at);
            }
            model.insert(i, card);
        } else if model.row_data(i).as_ref() != Some(&card) {
            model.set_row_data(i, card);
        }
    }
}

/// Lados a los que se pide la foto de cada persona (px lógicos, con las de
/// llamada a 64): el que toca y el que vale mientras llega. El grande es el de
/// una cara del escenario al hablar; con más de nueve personas no, para no
/// guardar más píxeles que con 25 de las pequeñas.
pub fn face_sides(people: usize) -> [u32; 2] {
    if people <= 9 { [130, 80] } else { [80, 130] }
}

/// El primer directo de otra persona que no se está viendo.
pub fn unwatched(cards: &[CallCard]) -> String {
    cards
        .iter()
        .find(|c| c.stream && !c.me && !c.focused)
        .map(|c| c.id.to_string())
        .unwrap_or_default()
}

// ------------------------------------------------------------------ altos

/// Cada situación recuerda su alto.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Un MD o grupo sin nada en grande.
    Plain = 0,
    /// Algo en grande.
    Video = 1,
    /// Un canal de voz de servidor sin nada en grande.
    Guild = 2,
}

/// Alto por defecto, en milésimas del sitio libre. En un servidor la llamada
/// empieza plegada: ahí se leen otros canales. Si alguien tiene vídeo, se
/// abre lo justo para ver su tarjeta.
fn default_height(mode: Mode, any_video: bool) -> u16 {
    match mode {
        Mode::Plain => 450,
        Mode::Video => 680,
        Mode::Guild if any_video => 340,
        Mode::Guild => 0,
    }
}

/// «Grande»: casi todo; la vista deja siempre sitio al editor.
pub const BIG: u16 = 1000;

/// Lo que guarda `llamada.ini`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prefs {
    /// Ventana flotante al salir de DisCol.
    pub overlay: bool,
    pub game_overlay: bool,
    /// Alto por [`Mode`], en milésimas; 0 plegada, `None` el de siempre.
    pub heights: [Option<u16>; 3],
    /// El último alto sin plegar, para desplegarla como estaba.
    last: [Option<u16>; 3],
    pub strip: bool,
    pub hide_idle: bool,
    /// Sonido del directo: 0–200 % y silenciado aparte.
    pub stream_volume: u16,
    pub stream_silent: bool,
    /// La ventana aparte, siempre encima.
    pub topmost: bool,
    /// Huella de la cámara elegida (0: la primera).
    pub camera: u64,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            overlay: true,
            game_overlay: false,
            heights: [None; 3],
            last: [None; 3],
            strip: true,
            hide_idle: false,
            stream_volume: 100,
            stream_silent: false,
            topmost: true,
            camera: 0,
        }
    }
}

const HEIGHT_KEYS: [&str; 3] = ["alto_sin_video", "alto_con_video", "alto_servidor"];

impl Prefs {
    pub fn parse(s: &str) -> Self {
        let mut p = Self::default();
        for (k, v) in s.lines().filter_map(|l| l.split_once('=')) {
            let (k, v) = (k.trim(), v.trim());
            let on = |def: bool| match v {
                "0" => false,
                "1" => true,
                _ => def,
            };
            match k {
                // Como siempre: solo un «0» la apaga.
                "flotante" => p.overlay = v != "0",
                "solo_voces" => p.game_overlay = on(false),
                "tira" => p.strip = on(true),
                "ocultar_sin_video" => p.hide_idle = on(false),
                "directo_silenciado" => p.stream_silent = on(false),
                "directo_volumen" => {
                    p.stream_volume = v.parse().unwrap_or(100).min(200);
                }
                "ventana_encima" => p.topmost = on(true),
                "camara" => p.camera = u64::from_str_radix(v, 16).unwrap_or(0),
                _ => {
                    if let Some(i) = HEIGHT_KEYS.iter().position(|h| *h == k) {
                        let h = v.parse::<u16>().ok().filter(|h| *h <= BIG);
                        p.heights[i] = h;
                        p.last[i] = h.filter(|h| *h > 0);
                    }
                }
            }
        }
        // Lo que se elige ver no puede salir plegado la próxima vez.
        if p.heights[Mode::Video as usize] == Some(0) {
            p.heights[Mode::Video as usize] = None;
        }
        p
    }

    /// El archivo entero; `old` es lo que había, por si tiene líneas que no
    /// son nuestras.
    pub fn text(&self, old: &str) -> String {
        let mut out = format!(
            "flotante={}\nsolo_voces={}\ntira={}\nocultar_sin_video={}\ndirecto_volumen={}\n\
             directo_silenciado={}\nventana_encima={}\ncamara={:x}\n",
            u8::from(self.overlay),
            u8::from(self.game_overlay),
            u8::from(self.strip),
            u8::from(self.hide_idle),
            self.stream_volume,
            u8::from(self.stream_silent),
            u8::from(self.topmost),
            self.camera,
        );
        for (i, key) in HEIGHT_KEYS.iter().enumerate() {
            let h = if i == Mode::Video as usize {
                self.last[i]
            } else {
                self.heights[i]
            };
            if let Some(h) = h {
                out.push_str(&format!("{key}={h}\n"));
            }
        }
        let ours = out.clone();
        let known = |k: &str| {
            HEIGHT_KEYS.contains(&k)
                || ours
                    .lines()
                    .any(|l| l.split_once('=').is_some_and(|(o, _)| o == k))
        };
        for line in old.lines() {
            if line.split_once('=').is_some_and(|(k, _)| !known(k.trim())) {
                out.push_str(line);
                out.push('\n');
            }
        }
        out
    }

    /// Fracción del sitio libre para `mode`; 0: plegada.
    pub fn height(&self, mode: Mode, any_video: bool) -> f32 {
        let h = self.heights[mode as usize].unwrap_or_else(|| default_height(mode, any_video));
        f32::from(h) / 1000.0
    }

    pub fn set_height(&mut self, mode: Mode, fraction: f32) {
        let h = (fraction.clamp(0.0, 1.0) * 1000.0).round() as u16;
        self.heights[mode as usize] = Some(h);
        if h > 0 {
            self.last[mode as usize] = Some(h);
        }
    }

    /// El tamaño de siempre (doble clic en el tirador).
    pub fn reset(&mut self, mode: Mode) {
        self.heights[mode as usize] = None;
        self.last[mode as usize] = None;
    }

    /// Como estaba antes de plegarla; nunca plegada.
    pub fn unfold(&mut self, mode: Mode, any_video: bool) {
        let i = mode as usize;
        self.heights[i] = self.last[i].or_else(|| {
            (default_height(mode, any_video) == 0).then(|| default_height(Mode::Plain, any_video))
        });
    }

    /// «Grande» y, otra vez, el tamaño de siempre.
    pub fn toggle_big(&mut self, mode: Mode) {
        if self.heights[mode as usize] == Some(BIG) {
            self.reset(mode);
            if default_height(mode, false) == 0 {
                self.heights[mode as usize] = Some(default_height(Mode::Plain, false));
            }
        } else {
            self.set_height(mode, 1.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tile(id: u64, camera: bool, stream: bool) -> CallTile {
        CallTile {
            id: id.to_string().into(),
            camera,
            stream,
            speaking: true,
            level: 2,
            ..CallTile::default()
        }
    }

    fn keys(cards: &[CallCard]) -> Vec<(String, bool)> {
        cards.iter().map(|c| (c.id.to_string(), c.stream)).collect()
    }

    #[test]
    fn tiles_grow_to_fill_the_space() {
        // Una sola, dos una al lado de otra, cinco en 3 + 2.
        assert_eq!(columns(1, 780.0, 200.0), 1);
        assert_eq!(columns(2, 780.0, 200.0), 2);
        assert_eq!(columns(5, 900.0, 340.0), 3);
        // Más alto que ancho: en una columna.
        assert_eq!(columns(2, 300.0, 600.0), 1);
        // Doce en poco sitio: las que caben con 112 px, y se desplaza.
        assert_eq!(columns(12, 428.0, 90.0), 3);
        // Nunca cero ni más columnas que tarjetas.
        assert_eq!(columns(0, 0.0, 0.0), 1);
        assert_eq!(columns(2, 4000.0, 20.0), 2);
    }

    #[test]
    fn the_stage_seats_everyone() {
        // Sin vídeo hay caras (`n` negativo): 1, 2, 5, 12 y 25 personas.
        let seats = |w, h| [1, 2, 5, 12, 25].map(|n| columns(-n, w, h));
        assert_eq!(seats(928.0, 225.0), [1, 2, 5, 6, 13]);
        assert_eq!(seats(748.0, 225.0), [1, 2, 5, 6, 13]);
        // Grande: en varias filas, para que las caras crezcan.
        assert_eq!(seats(928.0, 570.0), [1, 2, 3, 4, 7]);
        // Ventana pequeña: 25 no caben ni a 44 px y se desplaza.
        assert_eq!(seats(348.0, 300.0), [1, 2, 3, 4, 6]);
        for n in 1..=25 {
            for (w, h) in [(1570.0, 330.0), (928.0, 225.0), (348.0, 300.0)] {
                let cols = columns(-n, w, h);
                let size = face(n, cols, w, h);
                assert!((1..=n).contains(&cols));
                // La mayor posible, o la más pequeña que se admite.
                assert!(size < MIN_FACE || (1..=n).all(|c| face(n, c, w, h) <= size));
                // Caben con su hueco, su nombre y sitio para crecer.
                let rows = (n + cols - 1) / cols;
                let size = size.max(MIN_FACE);
                assert!(cols as f32 * size * SEAT_WIDE <= w + 0.1);
                assert!(
                    size <= MIN_FACE || rows as f32 * (size * SEAT_RISE + SEAT_FOOT) <= h + 0.1
                );
            }
        }
        assert_eq!(columns(-4, 0.0, 0.0), 1);
    }

    #[test]
    fn every_stream_has_its_own_card() {
        let tiles = [
            tile(1, false, false),
            tile(2, true, true),
            tile(3, false, true),
        ];
        let all = cards(&tiles, None, false);
        assert_eq!(
            keys(&all),
            [
                ("2", true),
                ("3", true),
                ("1", false),
                ("2", false),
                ("3", false)
            ]
            .map(|(id, s)| (id.to_owned(), s))
        );
        // El directo no habla ni es una cámara; la persona, sí.
        assert!(!all[0].speaking && !all[0].camera && all[0].level == 0);
        assert!(all[3].speaking && all[3].camera);
        assert_eq!(unwatched(&all), "2");
    }

    #[test]
    fn watching_keeps_the_stream_in_place_but_moves_an_expanded_camera_last() {
        let tiles = [tile(1, true, false), tile(2, true, true)];
        let all = cards(&tiles, Some((2, true)), false);
        assert_eq!(all.len(), 3);
        assert_eq!(keys(&all), keys(&cards(&tiles, None, false)));
        assert!(all[0].stream && all[0].focused);
        assert_eq!(all.iter().filter(|c| c.focused).count(), 1);
        // Ya se ve: no se ofrece otra vez.
        assert_eq!(unwatched(&all), "");
        // Una cámara ampliada deja libre su hueco en la tira.
        let all = cards(&tiles, Some((1, false)), false);
        assert_eq!(all[2].id.as_str(), "1");
        assert!(!all[2].stream && all[2].focused);
        assert_eq!(unwatched(&all), "2");
    }

    #[test]
    fn who_comes_and_goes_leaves_the_others_alone() {
        let list = |ids: &[u64]| {
            let tiles: Vec<_> = ids.iter().map(|id| tile(*id, false, *id == 9)).collect();
            cards(&tiles, None, false)
        };
        let model = VecModel::default();
        for ids in [
            &[1, 2, 3][..],
            &[1, 2, 3, 4],
            &[1, 3, 4],
            &[1, 3, 4, 9],
            &[9, 4, 1, 5],
            &[],
            &[2],
        ] {
            sync(&model, list(ids));
            assert_eq!(model.iter().collect::<Vec<_>>(), list(ids));
        }
    }

    #[test]
    fn bigger_faces_need_no_more_memory() {
        let px = |people: usize| people as u32 * face_sides(people)[0].pow(2);
        assert!((1..=25).all(|people| px(people) <= 25 * 80 * 80));
        // El lado en reposo es 1,9 veces la foto de llamada; al hablar, un 7 % más.
        assert_eq!(face_sides(9)[0], (64.0_f32 * 1.9 * 1.07).round() as u32);
        assert_eq!(face_sides(10), [80, 130]);
    }

    #[test]
    fn people_without_video_can_be_hidden() {
        let tiles = [tile(1, false, false), tile(2, true, false)];
        assert_eq!(keys(&cards(&tiles, None, true)), [("2".to_owned(), false)]);
        // Nadie con vídeo: se ven todos, no una llamada vacía.
        assert_eq!(cards(&tiles[..1], None, true).len(), 1);
        assert_eq!(cards(&tiles[..1], None, true)[0].id, "1");
        assert!(cards(&[], None, true).is_empty());
    }

    #[test]
    fn heights_are_kept_apart() {
        let mut p = Prefs::default();
        assert_eq!(p.height(Mode::Plain, false), 0.45);
        assert_eq!(p.height(Mode::Guild, false), 0.0);
        assert!(p.height(Mode::Guild, true) > 0.0);
        p.set_height(Mode::Video, 0.8);
        assert_eq!(p.height(Mode::Video, true), 0.8);
        assert_eq!(p.height(Mode::Plain, false), 0.45);
        // Plegar y desplegar vuelve a lo elegido.
        p.set_height(Mode::Video, 0.0);
        assert_eq!(p.height(Mode::Video, true), 0.0);
        p.unfold(Mode::Video, true);
        assert_eq!(p.height(Mode::Video, true), 0.8);
        // Un servidor empieza plegado, pero desplegar siempre la abre.
        p.unfold(Mode::Guild, false);
        assert!(p.height(Mode::Guild, false) > 0.0);
        p.toggle_big(Mode::Plain);
        assert_eq!(p.height(Mode::Plain, false), 1.0);
        p.toggle_big(Mode::Plain);
        assert_eq!(p.height(Mode::Plain, false), 0.45);
        p.toggle_big(Mode::Guild);
        p.toggle_big(Mode::Guild);
        assert!(p.height(Mode::Guild, false) > 0.0);
    }

    #[test]
    fn prefs_default_on() {
        assert!(Prefs::parse("").overlay);
        assert!(Prefs::parse("otra=0\n").overlay);
        assert!(!Prefs::parse("flotante=0\n").overlay);
        assert!(Prefs::parse("flotante=1\n").overlay);
        assert!(Prefs::parse("flotante=basura").overlay);
    }

    #[test]
    fn prefs_survive_the_file() {
        assert!(!Prefs::parse("flotante=1").game_overlay);
        let mut p = Prefs {
            overlay: false,
            game_overlay: true,
            strip: false,
            hide_idle: true,
            stream_volume: 140,
            stream_silent: true,
            topmost: false,
            camera: 0xfeed_beef_0123_4567,
            ..Prefs::default()
        };
        p.set_height(Mode::Plain, 0.0);
        p.set_height(Mode::Video, 0.75);
        // El archivo de una versión anterior, con algo que no es nuestro.
        let text = p.text("flotante=1\nalto_servidor=500\nde_otro=hola\n");
        assert_eq!(text.matches("flotante=").count(), 1);
        assert!(text.contains("de_otro=hola\n") && !text.contains("alto_servidor"));
        let back = Prefs::parse(&text);
        assert_eq!(back, p);
        assert_eq!(back.text(&text), text);
        // Plegado a propósito con vídeo: se guarda el alto, no el pliegue.
        p.set_height(Mode::Video, 0.0);
        assert_eq!(Prefs::parse(&p.text("")).height(Mode::Video, true), 0.75);
        // Basura o fuera de rango: lo de siempre.
        let odd = Prefs::parse("alto_sin_video=9999\ndirecto_volumen=900\ncamara=zz\nsin signo");
        assert_eq!(odd.height(Mode::Plain, false), 0.45);
        assert_eq!((odd.stream_volume, odd.camera), (200, 0));
    }
}
