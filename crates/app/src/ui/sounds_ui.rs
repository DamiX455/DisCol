//! Sonidos propios, avisos de un servidor, ecualizador y «bajar el juego» en
//! la interfaz: une los globales `SoundOps`, `Equalizer` y `Ducking` con
//! `crate::{sounds, audio_prefs, duck}`.

use std::cell::Cell;
use std::rc::Rc;

use dl_core::channel_ops::MuteFor;
use dl_core::relationships::RelKind;
use dl_core::store::Store;
use dl_core::text::display_line;
use dl_voice::{Bands, CHIMES};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use super::{Controller, current, lock, menu, now_ms};
use crate::audio_prefs::{self, EQ_PRESETS};
use crate::bridge::{UiCommand, UiUpdate};
use crate::duck;
use crate::sounds::{self, Choice, Kind};
use crate::{Ducking, Equalizer, SoundOps, SoundRow};

/// Resultados de la búsqueda de Ajustes.
const MAX_FOUND: usize = 6;

thread_local! {
    /// Servidor o persona del diálogo abierto.
    static OPEN: Cell<Option<(Kind, u64)>> = const { Cell::new(None) };
    /// Descarta un archivo elegido para un diálogo que ya se cerró.
    static TURN: Cell<u64> = const { Cell::new(0) };
}

fn strings(list: impl IntoIterator<Item = impl Into<SharedString>>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(
        list.into_iter().map(Into::into).collect::<Vec<_>>(),
    ))
}

pub(super) fn connect(ctrl: &Rc<Controller>) {
    OPEN.set(None);
    let w = &ctrl.window;
    let weak = Rc::downgrade(ctrl);
    let with = move |f: &dyn Fn(&Controller)| {
        if let Some(c) = weak.upgrade() {
            f(&c);
        }
    };
    let on = with.clone();
    w.global::<SoundOps>()
        .on_action(move |what, arg, n| on(&|c| action(c, &what, &arg, n)));

    let eq = w.global::<Equalizer>();
    let on = with.clone();
    eq.on_band(move |user, i, db| {
        on(&|c| {
            let mut bands = bands(user);
            if let Some(b) = usize::try_from(i).ok().and_then(|i| bands.get_mut(i)) {
                *b = i8::try_from(db).unwrap_or(0);
                set_bands(user, bands);
                // Las bandas no se vuelven a escribir: se está arrastrando.
                show_preset(c, user, bands);
            }
        });
    });
    let on = with.clone();
    eq.on_pick(move |user, i| {
        on(&|c| {
            if let Some(p) = usize::try_from(i).ok().and_then(|i| EQ_PRESETS.get(i)) {
                set_bands(user, p.1);
                fill_eq(c, user);
            }
        });
    });
    let on = with.clone();
    eq.on_set_own(move |own| {
        on(&|c| {
            if let Some((_, id)) = OPEN.get() {
                let general = audio_prefs::get().eq;
                audio_prefs::set_user_eq(id, own.then_some(general));
                fill_eq(c, true);
            }
        });
    });
    fill_eq(ctrl, false);

    let d = w.global::<Ducking>();
    let on = with.clone();
    d.on_set_on(move |v| {
        on(&|c| {
            duck_change(|p| p.on = v);
            c.window.global::<Ducking>().set_on(v);
        });
    });
    d.on_set_amount(|n| {
        duck_change(|p| p.amount = u8::try_from(n.clamp(10, 100)).unwrap_or(60));
    });
    let on = with.clone();
    d.on_set_program(move |i| {
        on(&|c| {
            // La primera fila son todas.
            let name = usize::try_from(i)
                .ok()
                .filter(|&i| i > 0)
                .and_then(|i| c.window.global::<Ducking>().get_programs().row_data(i));
            duck_change(|p| p.only = name.as_deref().unwrap_or_default().to_owned());
        });
    });
    d.on_look(move || with(&look));
    language_changed(ctrl);
}

pub(super) fn language_changed(c: &Controller) {
    let names = EQ_PRESETS.map(|p| t!(p.0));
    c.window.global::<Equalizer>().set_presets(strings(names));
    fill_duck(c, &[]);
}

// ------------------------------------------------------------- ecualizador

fn bands(user: bool) -> Bands {
    match OPEN.get().filter(|_| user) {
        Some((_, id)) => audio_prefs::user_bands(id),
        None => audio_prefs::get().eq,
    }
}

fn set_bands(user: bool, bands: Bands) {
    match OPEN.get() {
        Some((_, id)) if user => audio_prefs::set_user_eq(id, Some(bands)),
        _ if user => {}
        _ => audio_prefs::set_eq(bands),
    }
}

fn show_preset(c: &Controller, user: bool, bands: Bands) {
    let i = EQ_PRESETS
        .iter()
        .position(|p| p.1 == bands)
        .map_or(-1, |i| i as i32);
    let g = c.window.global::<Equalizer>();
    if user {
        g.set_user_preset(i);
    } else {
        g.set_preset(i);
    }
}

fn fill_eq(c: &Controller, user: bool) {
    let g = c.window.global::<Equalizer>();
    let now = bands(user);
    let model = ModelRc::new(VecModel::from(now.map(i32::from).to_vec()));
    if user {
        let own = OPEN.get().and_then(|o| audio_prefs::get().own_bands(o.1));
        g.set_own(own.is_some());
        g.set_user_bands(model);
    } else {
        g.set_bands(model);
    }
    show_preset(c, user, now);
}

// --------------------------------------------------------- bajar el juego

fn duck_change(f: impl FnOnce(&mut duck::Prefs)) {
    let mut p = duck::get();
    f(&mut p);
    duck::set(p);
}

/// «Todas», el programa elegido y los que suenan.
fn fill_duck(c: &Controller, running: &[String]) {
    let p = duck::get();
    let mut names = vec![t!("Todas las aplicaciones").to_owned()];
    if !p.only.is_empty() {
        names.push(p.only.clone());
    }
    for n in running {
        if !names.iter().any(|x| x.eq_ignore_ascii_case(n)) {
            names.push(n.clone());
        }
    }
    let g = c.window.global::<Ducking>();
    g.set_programs(strings(names));
    g.set_program(i32::from(!p.only.is_empty()));
    g.set_amount(i32::from(p.amount));
    g.set_on(p.on);
}

fn look(c: &Controller) {
    let generation = c.generation;
    let _ = std::thread::Builder::new()
        .name("programas".into())
        .spawn(move || {
            let list = duck::programs();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(c) = current().filter(|c| c.generation == generation) {
                    fill_duck(&c, &list);
                }
            });
        });
}

// ----------------------------------------------------------------- sonidos

fn key(kind: Kind, id: u64) -> SharedString {
    let k = match kind {
        Kind::Server => "s",
        Kind::Friend => "f",
        Kind::Join => "j",
    };
    format!("{k}{id}").into()
}

fn parse_key(s: &str) -> Option<(Kind, u64)> {
    let (k, id) = s.split_at_checked(1)?;
    let kind = match k {
        "s" => Kind::Server,
        "f" => Kind::Friend,
        "j" => Kind::Join,
        _ => return None,
    };
    Some((kind, id.parse().ok()?))
}

fn guild_name(s: &Store, id: u64) -> Option<String> {
    s.guilds()
        .iter()
        .find(|g| g.id == id)
        .map(|g| display_line(&g.name))
}

pub(super) fn person_name(s: &Store, id: u64) -> String {
    s.relations()
        .get(id)
        .map(|r| display_line(r.name()))
        .or_else(|| super::user_name(s, None, None, id))
        .unwrap_or_else(|| t!("Alguien que ya no ves").into())
}

/// Servidores y amigos que llevan `query` en el nombre.
fn search(s: &Store, query: &str) -> Vec<(Kind, u64, String)> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return Vec::new();
    }
    let guilds = s
        .guilds()
        .iter()
        .map(|g| (Kind::Server, g.id, display_line(&g.name)));
    let friends = s
        .relations()
        .all()
        .iter()
        .filter(|r| r.kind == RelKind::Friend)
        .map(|r| (Kind::Friend, r.id, display_line(r.name())));
    guilds
        .chain(friends)
        .filter(|x| x.2.to_lowercase().contains(&query))
        .take(MAX_FOUND)
        .collect()
}

/// «Como siempre», «Ninguno», los de fábrica y el archivo propio si lo hay.
fn options(choice: Option<&Choice>) -> (Vec<String>, i32) {
    let mut list = vec![t!("Como siempre").to_owned(), t!("Ninguno").to_owned()];
    list.extend(CHIMES.iter().map(|c| t!(c.name).to_owned()));
    let i = match choice {
        None => 0,
        Some(Choice::Silent) => 1,
        Some(Choice::Factory(i)) => 2 + usize::from(*i).min(CHIMES.len() - 1),
        Some(Choice::File(_, name)) => {
            list.push(tf!("Tu archivo: {}", name));
            list.len() - 1
        }
    };
    (list, i as i32)
}

/// La elección de una fila de [`options`]; `None`: se queda la que había.
fn choice_at(i: i32) -> Option<Option<Choice>> {
    match usize::try_from(i).ok()? {
        0 => Some(None),
        1 => Some(Some(Choice::Silent)),
        n if n < 2 + CHIMES.len() => Some(Some(Choice::Factory((n - 2) as u8))),
        _ => None,
    }
}

fn load(c: &Controller) {
    let s = lock(&c.store);
    let rows: Vec<SoundRow> = sounds::all()
        .into_iter()
        .map(|e| SoundRow {
            id: key(e.kind, e.id),
            name: match e.kind {
                Kind::Server => {
                    guild_name(&s, e.id).unwrap_or_else(|| t!("Un servidor que ya no ves").into())
                }
                _ => person_name(&s, e.id),
            }
            .into(),
            detail: match e.kind {
                Kind::Join => tf!("Al entrar en la llamada: {}", e.choice.label()),
                _ => tf!("Avisos: {}", e.choice.label()),
            }
            .into(),
        })
        .collect();
    drop(s);
    let g = c.window.global::<SoundOps>();
    g.set_rows(ModelRc::new(VecModel::from(rows)));
    g.set_found(ModelRc::default());
}

pub(super) fn open_server(c: &Controller, id: u64) {
    let name = guild_name(&lock(&c.store), id);
    if let Some(name) = name {
        open(c, Kind::Server, id, &name);
    }
}

pub(super) fn open_person(c: &Controller, id: u64) {
    let name = person_name(&lock(&c.store), id);
    open(c, Kind::Friend, id, &name);
}

fn open(c: &Controller, kind: Kind, id: u64, name: &str) {
    OPEN.set(Some((kind, id)));
    let g = c.window.global::<SoundOps>();
    g.set_name(name.into());
    g.set_error("".into());
    fill(c);
    if kind == Kind::Server {
        fill_server(c, id);
        g.set_open("server".into());
    } else {
        fill_eq(c, true);
        g.set_open("person".into());
    }
}

fn fill(c: &Controller) {
    let Some((kind, id)) = OPEN.get() else {
        return;
    };
    let g = c.window.global::<SoundOps>();
    let (list, i) = options(sounds::get(kind, id).as_ref());
    g.set_options(strings(list));
    g.set_notice_index(i);
    if kind == Kind::Friend {
        let (list, i) = options(sounds::get(Kind::Join, id).as_ref());
        g.set_join_options(strings(list));
        g.set_join_index(i);
    }
}

/// Los avisos del servidor, de los ajustes de la cuenta que guarda el Store.
fn fill_server(c: &Controller, id: u64) {
    let now = now_ms();
    let (level, mute) = {
        let s = lock(&c.store);
        let gs = s.settings().guild(Some(id));
        let level = gs
            .and_then(|g| g.level)
            .or_else(|| s.guild_default_notifications(id))
            .unwrap_or(0);
        (level, gs.map(|g| g.mute).filter(|m| m.active(now)))
    };
    let g = c.window.global::<SoundOps>();
    g.set_level(i32::from(level));
    g.set_muted(mute.is_some());
    let until = mute.map(|m| menu::until_text(m.end_ms, now, c.offset_min));
    g.set_muted_until(until.unwrap_or_default().into());
}

/// La cuenta cambió sus ajustes (aquí o en otro sitio).
pub(super) fn on_update(c: &Controller, u: &UiUpdate) {
    if let (UiUpdate::Guilds, Some((Kind::Server, id))) = (u, OPEN.get()) {
        fill_server(c, id);
    }
}

fn close(c: &Controller) {
    OPEN.set(None);
    TURN.set(TURN.get() + 1);
    let g = c.window.global::<SoundOps>();
    g.set_open("".into());
    g.set_options(ModelRc::default());
    g.set_join_options(ModelRc::default());
    load(c);
}

fn target(what: &str) -> Option<(Kind, u64)> {
    let (kind, id) = OPEN.get()?;
    Some((if what == "join" { Kind::Join } else { kind }, id))
}

fn action(c: &Controller, what: &str, arg: &str, n: i32) {
    let g = c.window.global::<SoundOps>();
    match what {
        "load" => {
            g.set_family(i32::from(sounds::events::old_family()));
            load(c);
        }
        "family" => {
            sounds::events::set_old_family(n == 1);
            g.set_family(i32::from(n == 1));
        }
        "search" => {
            let rows: Vec<SoundRow> = search(&lock(&c.store), arg)
                .into_iter()
                .map(|(kind, id, name)| SoundRow {
                    id: key(kind, id),
                    name: name.into(),
                    detail: if kind == Kind::Server {
                        t!("Servidor")
                    } else {
                        t!("Amigo")
                    }
                    .into(),
                })
                .collect();
            g.set_found(ModelRc::new(VecModel::from(rows)));
        }
        "open" => match parse_key(arg) {
            Some((Kind::Server, id)) => open_server(c, id),
            Some((_, id)) => open_person(c, id),
            None => {}
        },
        "close" => close(c),
        "pick" => {
            if let (Some((kind, id)), Some(choice)) = (target(arg), choice_at(n)) {
                sounds::set(kind, id, choice.clone());
                g.set_error("".into());
                fill(c);
                if let Some(choice) = choice {
                    sounds::play(&choice);
                }
            }
        }
        "listen" => {
            if let Some((kind, id)) = target(arg) {
                match sounds::get(kind, id) {
                    Some(choice) => sounds::play(&choice),
                    None => g.set_error(
                        t!(
                            "«Como siempre» es el sonido de Windows, o el de entrada de la llamada."
                        )
                        .into(),
                    ),
                }
            }
        }
        "file" => pick_file(c, arg),
        "level" => {
            if let (Some((Kind::Server, guild)), Ok(level)) = (OPEN.get(), u8::try_from(n))
                && c.command(UiCommand::NotifyLevel { guild, level })
            {
                g.set_level(n);
            }
        }
        "mute" => {
            if let (Some((Kind::Server, id)), Some(mute)) = (OPEN.get(), MuteFor::from_choice(n)) {
                c.command(UiCommand::MuteTarget {
                    guild: Some(id),
                    channel: None,
                    mute,
                });
            }
        }
        "row-listen" => {
            if let Some((kind, id)) = parse_key(arg)
                && let Some(choice) = sounds::get(kind, id)
            {
                sounds::play(&choice);
            }
        }
        "row-remove" => {
            if let Some((kind, id)) = parse_key(arg) {
                sounds::set(kind, id, None);
                load(c);
            }
        }
        _ => {}
    }
}

/// El selector de archivos; el archivo se comprueba en su hilo.
fn pick_file(c: &Controller, what: &str) {
    let Some((kind, id)) = target(what) else {
        return;
    };
    let turn = TURN.get();
    let generation = c.generation;
    let owner = crate::system::native_hwnd(c.window.window());
    let opened = crate::files::pick_sound(owner, move |path| {
        let Some(path) = path else { return };
        let result = sounds::import(&path);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(c) = current().filter(|c| c.generation == generation) else {
                return;
            };
            if TURN.get() != turn {
                return;
            }
            let error = match result {
                Ok(choice) => {
                    sounds::play(&choice);
                    sounds::set(kind, id, Some(choice));
                    ""
                }
                Err(e) => e,
            };
            c.window.global::<SoundOps>().set_error(error.into());
            fill(&c);
        });
    });
    if !opened {
        c.window
            .global::<SoundOps>()
            .set_error(t!("No se pudo abrir el selector de archivos.").into());
    }
}

/// Para la app falsa: lo mismo que los botones.
#[cfg(feature = "mock")]
#[allow(dead_code)]
pub fn sounds_script(what: &str, arg: &str, n: i32) {
    if let Some(c) = current() {
        match what {
            // Solo la tarjeta: nada baja el volumen de nadie.
            "duck" => return c.window.global::<Ducking>().set_on(true),
            // Suena con volumen 0: para medir sin molestar.
            "volume" => return audio_prefs::set_cues(true, u8::try_from(n).unwrap_or(0)),
            "import" => {
                if let Some((kind, id)) = OPEN.get() {
                    match sounds::import(std::path::Path::new(arg)) {
                        Ok(choice) => {
                            sounds::play(&choice);
                            sounds::set(kind, id, Some(choice));
                            fill(&c);
                        }
                        Err(e) => c.show_error(e),
                    }
                }
                return;
            }
            _ => {}
        }
        action(&c, what, arg, n);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_option_goes_back_to_its_choice() {
        for choice in [
            None,
            Some(Choice::Silent),
            Some(Choice::Factory(0)),
            Some(Choice::Factory(CHIMES.len() as u8 - 1)),
        ] {
            let (list, i) = options(choice.as_ref());
            assert_eq!(list.len(), 2 + CHIMES.len());
            assert_eq!(choice_at(i), Some(choice));
        }
        // El archivo propio se queda como está al volver a elegirlo.
        let (list, i) = options(Some(&Choice::File(1, "x".into())));
        assert_eq!(i as usize, list.len() - 1);
        assert_eq!(choice_at(i), None);
        assert_eq!(choice_at(-1), None);
    }

    #[test]
    fn keys_round_trip() {
        for kind in [Kind::Server, Kind::Friend, Kind::Join] {
            assert_eq!(parse_key(&key(kind, 77)), Some((kind, 77)));
        }
        for bad in ["", "x1", "s", "sñ", "ñ"] {
            assert_eq!(parse_key(bad), None);
        }
    }
}
