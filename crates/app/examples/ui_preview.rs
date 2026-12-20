//! Vista previa de la ventana principal con datos inventados.
//! `cargo run -p app --example ui_preview --release`
//! A los 2 s selecciona otro canal, añade un mensaje (con su animación de
//! entrada), muestra «está escribiendo» y un aviso de error.

use std::rc::Rc;
use std::time::Duration;

use slint::{Model, ModelRc, SharedString, Timer, TimerMode, VecModel};

slint::include_modules!();

fn server(id: &str, initials: &str, name: &str, unread: bool, mentions: i32) -> ServerItem {
    ServerItem {
        id: id.into(),
        initials: initials.into(),
        name: name.into(),
        unread,
        mentions,
        selected: id == "1",
        ..Default::default()
    }
}

fn channel(id: &str, name: &str, kind: &str, parent: &str) -> ChannelItem {
    ChannelItem {
        id: id.into(),
        name: name.into(),
        kind: kind.into(),
        unread: false,
        mentions: 0,
        selected: false,
        depth: 0,
        parent: parent.into(),
        ..Default::default()
    }
}

fn spans(list: &[(&str, &str)]) -> ModelRc<SpanItem> {
    let v: Vec<SpanItem> = list
        .iter()
        .map(|(kind, text)| SpanItem {
            kind: (*kind).into(),
            text: (*text).into(),
            ..Default::default()
        })
        .collect();
    ModelRc::new(VecModel::from(v))
}

fn reactions(list: &[(&str, i32, bool)]) -> ModelRc<ReactionItem> {
    let v: Vec<ReactionItem> = list
        .iter()
        .map(|(emoji, count, me)| ReactionItem {
            key: (*emoji).into(),
            emoji: (*emoji).into(),
            count: *count,
            me: *me,
            ..Default::default()
        })
        .collect();
    ModelRc::new(VecModel::from(v))
}

fn message(
    id: u32,
    author: &str,
    time: &str,
    group_start: bool,
    s: &[(&str, &str)],
) -> MessageItem {
    MessageItem {
        id: id.to_string().into(),
        author: author.into(),
        time: time.into(),
        spans: spans(s),
        edited: false,
        reply_to: SharedString::new(),
        reactions: reactions(&[]),
        group_start,
        mentions_me: false,
        pending: false,
        mine: author == "nico",
        ..Default::default()
    }
}

fn channels(selected: &str) -> Vec<ChannelItem> {
    let mut v = vec![
        channel("10", "Información", "category", ""),
        channel("11", "anuncios", "announcement", "10"),
        channel("12", "reglas", "text", "10"),
        channel("20", "Charla", "category", ""),
        channel("21", "general", "text", "20"),
        channel("22", "rust", "text", "20"),
        channel("23", "memes", "text", "20"),
        channel("24", "hilo-del-lanzamiento", "thread", "20"),
        channel("25", "preguntas", "forum", "20"),
        channel("30", "Voz", "category", ""),
        channel("31", "Sala común", "voice", "30"),
        channel("32", "Juegos", "voice", "30"),
    ];
    for c in v.iter_mut() {
        c.selected = c.id == selected;
        if c.kind == "thread" {
            c.depth = 1;
        }
    }
    v[5].unread = true; // rust
    v[6].unread = true; // memes
    v[6].mentions = 3;
    v[1].unread = true; // anuncios
    v
}

fn messages() -> Vec<MessageItem> {
    let mut v = vec![
        message(
            1,
            "Lucía",
            "Hoy a las 10:02",
            true,
            &[
                ("text", "Buenos días. ¿Alguien probó el cliente nuevo? "),
                ("bold", "Gasta muy poca memoria"),
                ("text", " y arranca al instante."),
            ],
        ),
        message(
            2,
            "Lucía",
            "10:02",
            false,
            &[
                ("text", "Os paso el comando: "),
                ("code", "cargo run --release"),
            ],
        ),
        message(
            3,
            "Marcos",
            "Hoy a las 10:05",
            true,
            &[
                ("text", "Funciona "),
                ("italic", "de lujo"),
                ("text", ". Lo viejo ya está "),
                ("strike", "en la papelera"),
                ("text", " archivado "),
                ("emoji", ":tada:"),
            ],
        ),
        message(
            4,
            "Marcos",
            "10:05",
            false,
            &[(
                "codeblock",
                "fn main() {\n    println!(\"hola, mundo\");\n}",
            )],
        ),
        message(
            5,
            "Ana",
            "Hoy a las 10:11",
            true,
            &[
                ("mention", "@nico"),
                ("text", " mira esto, el final de la serie: "),
                ("spoiler", "el mayordomo era el culpable"),
            ],
        ),
        message(
            6,
            "Ana",
            "10:12",
            false,
            &[
                ("text", "Documentación: "),
                ("link", "https://docs.slint.dev"),
            ],
        ),
        message(
            7,
            "Diego",
            "Hoy a las 10:20",
            true,
            &[(
                "text",
                "Un mensaje largo para comprobar el ajuste de línea: el texto tiene que partirse en varias líneas sin cortarse por la derecha y sin solaparse con el mensaje siguiente, igual que en el cliente oficial.",
            )],
        ),
    ];
    v[2].reactions = reactions(&[(":tada:", 3, true), (":eyes:", 1, false)]);
    v[3].edited = true;
    v[4].mentions_me = true;
    v[5].reply_to = "Lucía: Buenos días. ¿Alguien probó el cliente nuevo?".into();
    v
}

fn main() {
    let w = AppWindow::new().unwrap();

    w.set_servers(ModelRc::new(VecModel::from(vec![
        server("@me", "MD", "Mensajes directos", false, 2),
        server("1", "RL", "Rust Latam", true, 0),
        server("2", "SL", "Slint", false, 0),
        server("3", "DL", "DisCol", true, 5),
        server("4", "JG", "Juegos", false, 0),
    ])));
    w.set_server_title("Rust Latam".into());
    w.set_channel_title("general".into());
    w.set_channels(ModelRc::new(VecModel::from(channels("21"))));
    let msgs = Rc::new(VecModel::from(messages()));
    w.set_messages(ModelRc::from(msgs.clone()));

    w.on_select_channel(|id| println!("select-channel {id}"));
    w.on_select_server(|id| println!("select-server {id}"));
    w.on_send(|text, reply, channel| {
        println!("send {text:?} reply-to {reply:?} in {channel:?}");
        true
    });
    w.on_react(|id, emoji| println!("react {id} {emoji}"));

    // Paso a los 2 s: otro canal seleccionado, mensaje nuevo, alguien escribe y un error.
    let weak = w.as_weak();
    let msgs_step = msgs.clone();
    let step = Timer::default();
    step.start(TimerMode::SingleShot, Duration::from_secs(2), move || {
        let Some(w) = weak.upgrade() else { return };
        w.set_channels(ModelRc::new(VecModel::from(channels("22"))));
        w.set_channel_title("rust".into());
        let mut m = message(
            8,
            "nico",
            "10:21",
            false,
            &[
                ("text", "Y este mensaje acaba de llegar con su "),
                ("bold", "animación de entrada"),
                ("text", "."),
            ],
        );
        m.pending = true;
        m.group_start = true;
        msgs_step.push(m);
        w.set_typing_text("Ana está escribiendo…".into());
        w.set_error_text("No se pudo enviar: sin conexión".into());
    });

    // A los 6 s nadie escribe ya: la ventana queda en reposo total.
    let weak = w.as_weak();
    let idle = Timer::default();
    idle.start(TimerMode::SingleShot, Duration::from_secs(6), move || {
        if let Some(w) = weak.upgrade() {
            w.set_typing_text(SharedString::new());
        }
    });

    // A los 8 s se borra el último mensaje: el anterior pasa a ser el último y
    // debe seguir visible (no puede repetir la entrada ni quedarse a opacidad 0).
    let delete = Timer::default();
    delete.start(TimerMode::SingleShot, Duration::from_secs(8), move || {
        let n = msgs.row_count();
        if n > 0 {
            msgs.remove(n - 1);
        }
    });

    // A los 10 s se sustituye el modelo entero (cambio de canal): las filas
    // reutilizadas deben verse todas.
    let weak = w.as_weak();
    let swap = Timer::default();
    swap.start(TimerMode::SingleShot, Duration::from_secs(10), move || {
        let Some(w) = weak.upgrade() else { return };
        w.set_channels(ModelRc::new(VecModel::from(channels("23"))));
        w.set_channel_title("memes".into());
        let mut v = vec![
            message(
                101,
                "Marcos",
                "Hoy a las 11:00",
                true,
                &[("text", "Canal de memes cargado de cero.")],
            ),
            message(
                102,
                "Marcos",
                "11:00",
                false,
                &[("emoji", ":joy:"), ("text", " este es bueno")],
            ),
            message(
                103,
                "nico",
                "Hoy a las 11:02",
                true,
                &[("text", "Y este mensaje es mío: tiene Editar y Borrar.")],
            ),
            message(
                104,
                "Ana",
                "Hoy a las 11:03",
                false,
                &[("text", "Respondo al tuyo.")],
            ),
        ];
        v[3].reply_to = "nico: Y este mensaje es mío".into();
        w.set_messages(ModelRc::new(VecModel::from(v)));
    });

    w.run().unwrap();
}
