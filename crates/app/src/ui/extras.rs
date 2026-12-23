//! Traductor, actividad propia, monitor de recursos y modo streamer en la
//! ventana: une el global `Extras` con `crate::{extras, translate, activity,
//! perfmon}` y retoca las filas de mensajes antes de pintarlas.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use dl_core::privacy;
use slint::{ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel};

use super::{Controller, RowData, current, lock, members, menu, messages, rich};
use crate::extras::{self, LANGS};
use crate::{Extras as Ui, activity, perfmon, translate};

/// Cada cuánto se mide, solo con la barra a la vista y el foco puesto.
const METER_EVERY: Duration = Duration::from_secs(2);
/// Traducciones recordadas de la conversación abierta.
const MAX_TRANSLATIONS: usize = 20;
/// Enlace propio del botón «Ocultar»; nunca llega al navegador.
const HIDE: &str = "discol:ocultar/";

struct Translation {
    message: u64,
    /// El texto original: si el mensaje se edita, la traducción ya no vale.
    source: String,
    /// `None`: en camino.
    text: Option<String>,
}

#[derive(Default)]
struct State {
    list: Vec<Translation>,
    /// Mensaje que espera a que se acepte el aviso.
    asking: Option<u64>,
    meter: perfmon::Meter,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
    static METER: Timer = Timer::default();
    static FOCUS: Cell<bool> = const { Cell::new(false) };
}

fn fill_langs(g: &Ui<'_>) {
    g.set_langs(ModelRc::new(VecModel::from(
        LANGS
            .iter()
            .map(|l| SharedString::from(t!(l.1)))
            .collect::<Vec<_>>(),
    )));
}

pub(super) fn language_changed(c: &Controller) {
    fill_langs(&c.window.global::<Ui>());
    fill(c);
}

pub(super) fn connect(ctrl: &Rc<Controller>) {
    let g = ctrl.window.global::<Ui>();
    g.set_service(t!(translate::SERVICE).into());
    fill_langs(&g);
    let weak = Rc::downgrade(ctrl);
    let with = move |f: &dyn Fn(&Controller)| {
        if let Some(c) = weak.upgrade() {
            f(&c);
        }
    };
    let on = with.clone();
    g.on_toggle(move |k| on(&|c| toggle(c, &k)));
    g.on_set_lang(|i| {
        let lang = usize::try_from(i).unwrap_or(0).min(LANGS.len() - 1);
        extras::update(|e| e.lang = lang);
    });
    let on = with.clone();
    g.on_add_game(move |line| {
        let r = extras::update(|e| e.add_game(&line));
        on(&|c| {
            let error = r.err().unwrap_or_default();
            c.window.global::<Ui>().set_game_error(error.into());
            fill(c);
        });
        activity::changed();
        r.is_ok()
    });
    let on = with.clone();
    g.on_remove_game(move |i| {
        extras::update(|e| {
            if let Some(i) = usize::try_from(i).ok().filter(|&i| i < e.games.len()) {
                e.games.remove(i);
            }
        });
        on(&fill);
        activity::changed();
    });
    let on = with.clone();
    g.on_translate(move |id| on(&|c| press(c, &id)));
    let on = with;
    g.on_answer(move |yes| on(&|c| answer(c, yes)));
    g.on_translated(|id| {
        id.parse()
            .is_ok_and(|id: u64| STATE.with(|s| s.borrow().list.iter().any(|t| t.message == id)))
    });
    g.on_secret(|text| !privacy::secrets(&text).is_empty());
    fill(ctrl);
}

/// Copia los ajustes al global.
fn fill(c: &Controller) {
    let g = c.window.global::<Ui>();
    extras::with(|e| {
        g.set_streamer(e.streamer);
        g.set_streamer_auto(e.streamer_auto);
        g.set_monitor(e.monitor);
        g.set_gifs(e.gifs);
        g.set_avatars(e.avatars);
        g.set_hover(e.hover);
        c.window.global::<crate::Theme>().set_animate_hover(e.hover);
        g.set_game(e.game);
        g.set_music(e.music);
        c.window.global::<crate::Lily>().set_sharing(e.music);
        g.set_consent(e.translate_ok);
        g.set_lang_index(i32::try_from(e.lang).unwrap_or(0));
        // La lista solo existe en pantalla con la página abierta.
        let names: Vec<SharedString> = e
            .games
            .iter()
            .map(|x| format!("{}   ·   {}", x.name, x.exe).into())
            .collect();
        g.set_games(ModelRc::new(VecModel::from(names)));
    });
    g.set_activity_text(activity::summary().into());
    streamer_changed(c);
    meter(c);
}

fn toggle(c: &Controller, key: &str) {
    extras::update(|e| {
        let flag = match key {
            "streamer" => &mut e.streamer,
            "streamer-auto" => &mut e.streamer_auto,
            "monitor" => &mut e.monitor,
            "gifs" => &mut e.gifs,
            "avatars" => &mut e.avatars,
            "hover" => &mut e.hover,
            "game" => &mut e.game,
            "music" => &mut e.music,
            "consent" => &mut e.translate_ok,
            _ => return,
        };
        *flag = !*flag;
    });
    fill(c);
    if key == "gifs" {
        super::chat_gif::stop(c);
    }
    if key == "avatars" {
        super::card::animate(c);
    }
    if matches!(key, "game" | "music") {
        activity::changed();
    }
}

/// `activity` publicó otra cosa.
pub(super) fn activity_changed(c: &Controller) {
    let g = c.window.global::<Ui>();
    g.set_activity_text(activity::summary().into());
    rich::own_changed();
    members::refresh(c);
}

// ------------------------------------------------------------ modo streamer

/// ¿Hay que tapar ahora?
pub(super) fn streamer_on(c: &Controller) -> bool {
    let (on, auto) = extras::with(|e| (e.streamer, e.streamer_auto));
    on || auto && c.video.borrow().screen
}

/// El interruptor o «compartir pantalla» cambió: se vuelve a pintar lo que
/// haga falta. Aplazado: puede llegar con el estado prestado.
pub(super) fn streamer_changed(c: &Controller) {
    rich::own_changed();
    let on = streamer_on(c);
    let g = c.window.global::<Ui>();
    if g.get_streamer_on() != on {
        g.set_streamer_on(on);
        Timer::single_shot(Duration::ZERO, || {
            if let Some(c) = current() {
                super::profile::refresh_me(&c);
                super::social::refresh_friends(&c);
                // Los fijados abiertos se escribieron con el modo anterior.
                if c.window.get_pins_open() {
                    menu::close_pins(&c);
                }
                // Quién llama y quién está en la llamada, en sus ventanas.
                c.refresh_ring_window();
                super::call_view::refresh(&c);
                c.refresh_messages();
            }
        });
    }
}

/// Título y texto de una notificación: en modo streamer, sin contenido.
pub(super) fn balloon<'a>(c: &Controller, title: &'a str, body: &'a str) -> (&'a str, &'a str) {
    if !streamer_on(c) {
        return (title, body);
    }
    if title == t!("Llamada entrante") {
        (title, t!("Tienes una llamada"))
    } else {
        ("DisCol", t!("Mensaje nuevo"))
    }
}

/// Texto de una línea sin sitio para revelar (fijados).
pub(super) fn masked(c: &Controller, text: &str) -> String {
    if streamer_on(c) {
        privacy::mask(text).into_owned()
    } else {
        text.to_owned()
    }
}

fn mask_in_place(s: &mut String) {
    if let std::borrow::Cow::Owned(m) = privacy::mask(s) {
        *s = m;
    }
}

type Spans = Vec<(&'static str, String)>;

/// Parte los trozos de texto para que cada dato privado quede en uno de
/// tipo `secret` (se revela al pulsar). Un dato repartido entre trozos
/// («ana@**correo.com**») se busca en el texto seguido.
pub(super) fn hide_spans(spans: &mut Spans) {
    let textual = |k: &str| {
        matches!(
            k,
            "text" | "bold" | "italic" | "strike" | "code" | "codeblock" | "link" | "system"
        )
    };
    let mut out: Spans = Vec::with_capacity(spans.len());
    let mut i = 0;
    while i < spans.len() {
        let end = spans[i..]
            .iter()
            .position(|s| !textual(s.0))
            .map_or(spans.len(), |n| i + n);
        if end == i {
            let (kind, mut text) = std::mem::take(&mut spans[i]);
            // El botón de un bot: su rótulo, no su dirección.
            if matches!(kind, "button" | "button-link") {
                match text.split_once(messages::LINK_SEP) {
                    Some((label, url)) => {
                        text = format!("{}{}{url}", privacy::mask(label), messages::LINK_SEP);
                    }
                    None => mask_in_place(&mut text),
                }
            }
            out.push((kind, text));
            i += 1;
            continue;
        }
        let run = &mut spans[i..end];
        let all: String = run.iter().map(|s| s.1.as_str()).collect();
        let found = privacy::secrets(&all);
        let mut start = 0;
        for (kind, text) in run.iter_mut().map(std::mem::take) {
            let here = start..start + text.len();
            start = here.end;
            let mut inside = found
                .iter()
                .filter(|r| r.start < here.end && r.end > here.start)
                .peekable();
            if inside.peek().is_none() {
                out.push((kind, text));
            } else if kind == "link" {
                // Medio enlace no sirve para nada: entero.
                out.push(("secret", text));
            } else {
                let mut at = 0;
                for r in inside {
                    let a = r.start.max(here.start) - here.start;
                    let b = r.end.min(here.end) - here.start;
                    if a > at {
                        out.push((kind, text[at..a].to_owned()));
                    }
                    out.push(("secret", text[a..b].to_owned()));
                    at = b;
                }
                if at < text.len() {
                    out.push((kind, text[at..].to_owned()));
                }
            }
        }
        i = end;
    }
    *spans = out;
}

fn hide_row(r: &mut RowData) {
    hide_spans(&mut r.spans);
    hide_spans(&mut r.controls);
    mask_in_place(&mut r.reply_to);
    mask_in_place(&mut r.author);
    for a in &mut r.attachments {
        mask_in_place(&mut a.name);
    }
    for e in &mut r.embeds {
        mask_in_place(&mut e.provider);
        mask_in_place(&mut e.title);
        hide_spans(&mut e.spans);
    }
    for note in &mut r.music {
        note.mask_private();
    }
}

/// Retoca las filas antes de pintarlas: traducciones debajo del original y,
/// en modo streamer, los datos privados tapados.
pub(super) fn decorate(c: &Controller, channel: u64, rows: &mut [RowData]) {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        if !s.list.is_empty() {
            let store = lock(&c.store);
            let msgs = store.messages(channel);
            // Editado o borrado: su traducción ya no vale.
            s.list.retain(|t| {
                msgs.iter()
                    .any(|m| m.id == t.message && *m.content == *t.source)
            });
            drop(store);
            for r in rows.iter_mut() {
                let Ok(id) = r.id.parse::<u64>() else {
                    continue;
                };
                if let Some(t) = s.list.iter().find(|t| t.message == id) {
                    add_translation(&mut r.spans, t);
                }
            }
        }
    });
    if streamer_on(c) {
        rows.iter_mut().for_each(hide_row);
    }
}

fn add_translation(spans: &mut Spans, t: &Translation) {
    spans.push(("rule", String::new()));
    let Some(text) = &t.text else {
        spans.push(("system", t!("Traduciendo…").into()));
        return;
    };
    spans.push(("text", text.clone()));
    spans.push(("break", String::new()));
    spans.push(("system", t!("Traducido con MyMemory   ").into()));
    spans.push((
        "button-link",
        tf!("Ocultar{}{}{}", messages::LINK_SEP, HIDE, t.message),
    ));
}

// --------------------------------------------------------------- traductor

/// `true`: era un enlace propio («Ocultar»), no va al navegador.
pub(super) fn own_link(c: &Controller, url: &str) -> bool {
    if !url.starts_with("discol:") {
        return false;
    }
    if super::social::own_link(c, url) {
        return true;
    }
    if let Some(id) = url.strip_prefix(HIDE).and_then(|s| s.parse().ok()) {
        hide(c, id);
    }
    true
}

fn hide(c: &Controller, id: u64) {
    STATE.with(|s| s.borrow_mut().list.retain(|t| t.message != id));
    c.refresh_messages();
}

/// Otra conversación: las traducciones y la pregunta se van con la suya.
pub(super) fn conversation_changed(c: &Controller) {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.list = Vec::new();
        s.asking = None;
    });
    c.window.global::<Ui>().set_consent_open(false);
}

/// «Traducir» u «Ocultar traducción» en el menú de un mensaje.
fn press(c: &Controller, id: &str) {
    let Ok(id) = id.parse::<u64>() else {
        return;
    };
    if STATE.with(|s| s.borrow().list.iter().any(|t| t.message == id)) {
        hide(c, id);
        return;
    }
    if extras::with(|e| e.translate_ok) {
        start(c, id);
    } else {
        STATE.with(|s| s.borrow_mut().asking = Some(id));
        c.window.global::<Ui>().set_consent_open(true);
    }
}

fn answer(c: &Controller, yes: bool) {
    c.window.global::<Ui>().set_consent_open(false);
    let asked = STATE.with(|s| s.borrow_mut().asking.take());
    if !yes {
        return;
    }
    extras::update(|e| e.translate_ok = true);
    c.window.global::<Ui>().set_consent(true);
    if let Some(id) = asked {
        start(c, id);
    }
}

fn start(c: &Controller, id: u64) {
    let Some(open) = c.state.borrow().open else {
        return;
    };
    let source = lock(&c.store)
        .messages(open)
        .iter()
        .find(|m| m.id == id)
        .map(|m| m.content.to_string());
    let Some(source) = source else {
        return;
    };
    let text = translate::clean(&source);
    if text.is_empty() {
        c.show_error(translate::Error::Empty.text());
        return;
    }
    let to = match LANGS[extras::with(|e| e.lang)].0 {
        "app" => match dl_core::idioma::actual() {
            dl_core::idioma::Idioma::Es => "es",
            dl_core::idioma::Idioma::En => "en",
            dl_core::idioma::Idioma::Pt => "pt",
        },
        explicit => explicit,
    };
    let generation = c.generation;
    let sent = translate::spawn(text, to, move |r| {
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(c) = current().filter(|c| c.generation == generation) {
                done(&c, id, r);
            }
        });
    });
    if !sent {
        c.show_error(t!("No se pudo iniciar el traductor."));
        return;
    }
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        if s.list.len() >= MAX_TRANSLATIONS {
            s.list.remove(0);
        }
        s.list.push(Translation {
            message: id,
            source,
            text: None,
        });
    });
    c.refresh_messages();
}

fn done(c: &Controller, id: u64, result: Result<String, translate::Error>) {
    let found = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let i = s
            .list
            .iter()
            .position(|t| t.message == id && t.text.is_none());
        match (i, &result) {
            (Some(i), Ok(text)) => s.list[i].text = Some(text.clone()),
            (Some(i), Err(_)) => drop(s.list.remove(i)),
            (None, _) => {}
        }
        i.is_some()
    });
    // Se ocultó o se cambió de conversación mientras tanto.
    if !found {
        return;
    }
    if let Err(e) = result {
        c.show_error(e.text());
    }
    c.refresh_messages();
}

// ----------------------------------------------------------------- monitor

/// El foco de la ventana cambió.
pub(super) fn focus(c: &Controller, focused: bool) {
    if FOCUS.replace(focused) != focused {
        meter(c);
        rich::clock(c);
        super::card::animate(c);
    }
}

pub(super) fn focused() -> bool {
    FOCUS.get()
}

/// La ventana se esconde en la bandeja.
pub(super) fn hidden(c: &Controller) {
    focus(c, false);
}

/// Pone en marcha o para el medidor según el ajuste, el foco y la bandeja.
fn meter(c: &Controller) {
    let shown = extras::with(|e| e.monitor) && c.visible.get();
    let wanted = shown && FOCUS.get();
    METER.with(|t| {
        if wanted == t.running() {
            // Recién puesta sin el foco: una medida, para no salir vacía.
            if shown && !wanted && c.window.global::<Ui>().get_monitor_text().is_empty() {
                let text = perfmon::Meter::default().read();
                c.window
                    .global::<Ui>()
                    .set_monitor_text(format!("{text}{PAUSED}").into());
            }
            return;
        }
        // Parado, el % de CPU no promedia el tiempo sin medir.
        STATE.with(|s| s.borrow_mut().meter = perfmon::Meter::default());
        if wanted {
            read_meter();
            t.start(TimerMode::Repeated, METER_EVERY, read_meter);
        } else {
            t.stop();
            let g = c.window.global::<Ui>();
            let text = g.get_monitor_text();
            if !text.is_empty() && !text.ends_with(PAUSED) {
                g.set_monitor_text(format!("{text}{PAUSED}").into());
            }
        }
    });
}

const PAUSED: &str = "   ·   en pausa";

fn read_meter() {
    let text = STATE.with(|s| s.borrow_mut().meter.read());
    if let Some(c) = current() {
        c.window.global::<Ui>().set_monitor_text(text.into());
    }
}

// ---------------------------------------------------------------- app mock

/// Acciones de la app falsa, sin clics.
#[cfg(feature = "mock")]
#[derive(Debug, Clone, Copy)]
#[allow(dead_code)] // solo la app falsa
pub enum ExtrasScript {
    /// Traduce (u oculta) el mensaje con texto `n` empezando por el último.
    Translate(usize),
    /// Responde al aviso del traductor.
    Answer(bool),
    /// Como si la ventana tuviera el foco (monitor).
    Focus,
    /// Un interruptor de ajustes.
    Toggle(&'static str),
}

#[cfg(feature = "mock")]
#[allow(dead_code)] // solo la app falsa
pub fn extras_script(action: ExtrasScript) {
    let Some(c) = current() else {
        return;
    };
    match action {
        ExtrasScript::Translate(n) => {
            let id = {
                let st = c.state.borrow();
                st.data.iter().rev().nth(n).map(|r| r.id.clone())
            };
            if let Some(id) = id {
                press(&c, &id);
            }
        }
        ExtrasScript::Answer(yes) => answer(&c, yes),
        ExtrasScript::Focus => focus(&c, true),
        ExtrasScript::Toggle(key) => toggle(&c, key),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hidden_spans(list: &[(&'static str, &str)]) -> Spans {
        let mut s: Spans = list.iter().map(|(k, t)| (*k, (*t).to_owned())).collect();
        hide_spans(&mut s);
        s
    }

    fn pairs(s: &Spans) -> Vec<(&str, &str)> {
        s.iter().map(|(k, t)| (*k, t.as_str())).collect()
    }

    #[test]
    fn secrets_get_their_own_span() {
        let s = hidden_spans(&[("text", "escribe a ana@x.com ya"), ("bold", "nada")]);
        assert_eq!(
            pairs(&s),
            [
                ("text", "escribe a "),
                ("secret", "ana@x.com"),
                ("text", " ya"),
                ("bold", "nada")
            ]
        );
    }

    #[test]
    fn streamer_handles_tags_across_markdown() {
        let s = hidden_spans(&[("text", "Nombre#12"), ("bold", "34")]);
        assert_eq!(
            pairs(&s),
            [("text", "Nombre"), ("secret", "#12"), ("secret", "34")]
        );
    }

    #[test]
    fn a_secret_split_by_markdown_is_still_found() {
        let s = hidden_spans(&[("text", "a ana@"), ("bold", "correo.com"), ("text", " ya")]);
        assert_eq!(
            pairs(&s),
            [
                ("text", "a "),
                ("secret", "ana@"),
                ("secret", "correo.com"),
                ("text", " ya")
            ]
        );
    }

    #[test]
    fn links_and_buttons() {
        let s = hidden_spans(&[
            ("link", "https://discord.gg/abc?x=1"),
            ("mention", "@ana"),
            ("emoji-img", ":a:"),
            ("button-link", "discord.gg/abc\u{1f}https://discord.gg/abc"),
            ("button-link", "Ocultar\u{1f}discol:ocultar/5"),
        ]);
        assert_eq!(
            pairs(&s),
            [
                ("secret", "https://discord.gg/abc?x=1"),
                ("mention", "@ana"),
                ("emoji-img", ":a:"),
                ("button-link", "••••••\u{1f}https://discord.gg/abc"),
                ("button-link", "Ocultar\u{1f}discol:ocultar/5"),
            ]
        );
    }

    #[test]
    fn a_song_card_hides_what_its_message_hides() {
        use serde_json::{json, value::to_raw_value};
        let mut s = dl_core::store::Store::new();
        let ready = json!({
            "user": {"id": 1, "username": "me"}, "session_id": "s",
            "resume_gateway_url": "wss://x.invalid",
            "guilds": [{"id": 9, "name": "G", "channels": [{"id": 5, "type": 0, "name": "g"}]}]
        });
        s.apply_ready(&to_raw_value(&ready).unwrap()).unwrap();
        s.open_channel(5);
        let message = json!({
            "id": 100, "channel_id": 5, "guild_id": 9,
            "author": {"id": 2, "username": "ana"},
            "content": "**persona@ejemplo.com**\n-# LilyMusic canción audius:D7KyD"
        });
        s.apply_dispatch("MESSAGE_CREATE", &to_raw_value(&message).unwrap())
            .unwrap();
        let mut rows = super::super::build_rows(&s, 5, &[], &[], 0, 0, 1.0);
        assert_eq!(rows[0].music[0].item("100").title, "persona@ejemplo.com");
        hide_row(&mut rows[0]);
        assert_eq!(rows[0].music[0].item("100").title, privacy::HIDDEN);
    }

    #[test]
    fn nothing_private_means_nothing_changes() {
        let list = [
            ("text", "hola "),
            ("link", "https://example.com"),
            ("text", ""),
        ];
        assert_eq!(pairs(&hidden_spans(&list)), list);
        assert!(hidden_spans(&[]).is_empty());
    }
}
