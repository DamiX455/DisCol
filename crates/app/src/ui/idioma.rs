//! El idioma de la interfaz (Ajustes › Idioma): automático (el de Windows),
//! español, inglés o portugués de Brasil. Los `.slint` cambian solos con la
//! traducción embebida de Slint; lo que Rust ya dejó escrito en la ventana
//! se vuelve a escribir en [`rewrite`]. La tabla está en `dl_core::idioma`.

use std::rc::Rc;

use dl_core::idioma::{self, Idioma};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use super::{
    Controller, extras, hotkeys, members, modes_ui, names, panes, profile, social, sounds_ui,
    spell_ui,
};
use crate::AppPrefs as PrefsUi;
use crate::prefs;

/// Opciones del selector: la primera es «Automático».
const OPTIONS: [Option<Idioma>; 4] = [None, Some(Idioma::Es), Some(Idioma::En), Some(Idioma::Pt)];

/// El idioma principal de un LANGID de Windows; inglés si no lo tenemos.
fn from_windows(langid: u16) -> Idioma {
    match langid & 0x3ff {
        0x0a => Idioma::Es,
        0x16 => Idioma::Pt,
        _ => Idioma::En,
    }
}

fn automatic() -> Idioma {
    // Las pruebas comparan textos en español, diga lo que diga Windows.
    if cfg!(test) {
        return Idioma::Es;
    }
    #[cfg(windows)]
    {
        // SAFETY: no recibe ni devuelve punteros.
        from_windows(unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() })
    }
    #[cfg(not(windows))]
    Idioma::En
}

/// Aplica el idioma guardado a los textos de Rust: antes de la primera
/// ventana y del icono de la bandeja.
pub fn start() {
    idioma::pon(prefs::get().language.unwrap_or_else(automatic));
}

/// Aplica el idioma a los `.slint`. Slint exige que ya exista una ventana;
/// vale para todas las del hilo, también las que se abran después.
pub(super) fn bundle() {
    if let Err(e) = slint::select_bundled_translation(idioma::actual().carpeta()) {
        eprintln!("idioma: {e}");
    }
}

pub(super) fn connect(ctrl: &Rc<Controller>) {
    let g = ctrl.window.global::<PrefsUi>();
    let now = prefs::get().language;
    g.set_language(OPTIONS.iter().position(|o| *o == now).unwrap_or(0) as i32);
    let weak = Rc::downgrade(ctrl);
    g.on_pick_language(move |i| {
        if let Some(c) = weak.upgrade() {
            pick(&c, i);
        }
    });
}

fn pick(c: &Controller, i: i32) {
    let Some(choice) = usize::try_from(i).ok().and_then(|i| OPTIONS.get(i)) else {
        return;
    };
    let mut p = prefs::get();
    p.language = *choice;
    prefs::set(p);
    c.window.global::<PrefsUi>().set_language(i);
    let before = idioma::actual();
    start();
    if idioma::actual() != before {
        bundle();
        rewrite(c);
    }
}

/// Los textos fijos de una lista, en el idioma de ahora.
fn again(list: ModelRc<SharedString>) -> ModelRc<SharedString> {
    let rows = list.iter().map(one).collect::<Vec<_>>();
    ModelRc::new(VecModel::from(rows))
}

fn one(s: SharedString) -> SharedString {
    idioma::otra_vez(&s).map_or(s, Into::into)
}

/// Vuelve a escribir lo que Rust ya puso en la ventana. Los paneles que se
/// rellenan al abrirse (buscador, bandeja, ajustes del servidor) no hacen
/// falta: con Ajustes delante están cerrados.
fn rewrite(c: &Controller) {
    let w = &c.window;
    c.refresh_servers();
    // También canales, llamada, barra de compartir y lista de amigos.
    c.refresh_voice();
    c.refresh_messages();
    panes::in_idle(c, || {
        c.refresh_messages();
        w.set_empty_text(one(w.get_empty_text()));
    });
    members::refresh(c);
    social::refresh_friends(c);
    profile::refresh_me(c);
    extras::language_changed(c);
    hotkeys::language_changed(c);
    modes_ui::language_changed(c);
    sounds_ui::language_changed(c);
    if crate::spell::get().on {
        spell_ui::look(c);
    }
    names::fill_fonts(w);
    crate::animated_bg::names(w);
    w.set_empty_text(one(w.get_empty_text()));
    w.global::<PrefsUi>().set_notice("".into());
    let settings = w.global::<crate::Settings>();
    settings.set_email(one(settings.get_email()));
    let updates = w.global::<crate::Updates>();
    updates.set_status(one(updates.get_status()));
    let audio = w.global::<crate::AudioSettings>();
    audio.set_inputs(again(audio.get_inputs()));
    audio.set_outputs(again(audio.get_outputs()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_language_or_english() {
        assert_eq!(from_windows(0x240a), Idioma::Es); // es-CO
        assert_eq!(from_windows(0x0416), Idioma::Pt); // pt-BR
        assert_eq!(from_windows(0x0816), Idioma::Pt); // pt-PT
        assert_eq!(from_windows(0x0409), Idioma::En);
        assert_eq!(from_windows(0x040c), Idioma::En); // francés
    }

    /// El idioma es global: el cambio en vivo se prueba en un proceso aparte
    /// para no cambiárselo a las demás pruebas, que esperan el español.
    #[test]
    fn switching_rewrites_everything_at_once() {
        const CHILD: &str = "DL_PRUEBA_IDIOMA";
        if std::env::var_os(CHILD).is_some() {
            return live_switch();
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "ui::idioma::tests::switching_rewrites_everything_at_once",
            ])
            .args(["--nocapture", "--test-threads=1"])
            .env(CHILD, "1")
            .env(
                "LOCALAPPDATA",
                std::env::temp_dir().join("discol-prueba-idioma"),
            )
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(out.status.success(), "{text}");
        assert!(String::from_utf8_lossy(&out.stdout).contains("1 passed"));
    }

    fn live_switch() {
        i_slint_backend_testing::init_no_event_loop();
        super::super::BACKEND_SELECTED.set(true);
        let spawner: super::super::Spawner = Rc::new(|token, on_update, commands| {
            let config = crate::net::NetConfig {
                gateway_url: "ws://127.0.0.1:9".into(),
                api_base: "http://127.0.0.1:9".into(),
                delete_token_on_logout: false,
                save_token_on_ready: false,
                cdn_base: Some("http://127.0.0.1:9".into()),
                web_identity: false,
            };
            crate::net::spawn_with(config, token, on_update, commands)
        });
        start();
        super::super::open_app(spawner, crate::token::Token::new("prueba")).unwrap();
        let c = super::super::current().unwrap();
        let ready = serde_json::json!({
            "user": {"id": "1", "username": "yo"}, "session_id": "s",
            "resume_gateway_url": "wss://x.invalid", "guilds": [],
            "private_channels": [{"id": "20", "type": 1,
                "recipients": [{"id": "2", "username": "ana", "global_name": "Ana"}]}]
        });
        let raw = serde_json::value::to_raw_value(&ready).unwrap();
        super::super::lock(&c.store).apply_ready(&raw).unwrap();
        c.panel.borrow_mut().channel = Some(20);
        c.refresh_voice();
        let w = &c.window;
        let seen = || {
            (
                w.get_voice_title().to_string(),
                w.get_voice_status().to_string(),
                // Este lo escribe Slint, no Rust.
                w.global::<crate::AudioSettings>()
                    .get_noise_levels()
                    .row_data(0)
                    .unwrap()
                    .to_string(),
            )
        };
        let texts = |a: &str, b: &str, c: &str| (a.to_owned(), b.to_owned(), c.to_owned());
        let spanish = texts("Llamada con Ana", "Conectando…", "Desactivada");
        assert_eq!(seen(), spanish);
        let g = w.global::<PrefsUi>();
        g.invoke_pick_language(2);
        assert_eq!(seen(), texts("Call with Ana", "Connecting…", "Off"));
        assert_eq!(prefs::get().language, Some(Idioma::En));
        g.invoke_pick_language(3);
        assert_eq!(crate::compose::emoji_matches("coracao", 1), ["❤️"]);
        assert_eq!(
            seen(),
            texts("Chamada com Ana", "Conectando…", "Desativada")
        );
        let modes = w.global::<crate::Modes>().get_names();
        assert_eq!(modes.row_data(0).unwrap(), "Jogo");
        // Con la coma decimal, la flecha de las categorías no se pinta.
        assert_eq!(i_slint_core::string::current_decimal_separator(), '.');
        g.invoke_pick_language(0);
        assert!(crate::compose::emoji_matches("coracao", 1).is_empty());
        assert_eq!(seen(), spanish);
        assert_eq!(prefs::get().language, None);
    }
}
