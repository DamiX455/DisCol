use super::config::{self, Config, Result};
use super::registry::{self, Kind, REGISTRY};
use super::{CONFIG, activate, themes};
use crate::{AppWindow, PluginOption, PluginRow, Settings};
use slint::winit_030::WinitWindowAccessor;
use slint::{Color, ComponentHandle, ModelRc, SharedString, VecModel};
use std::process::Command;

fn model<T: Clone + 'static>(rows: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(rows))
}

fn details(panel: &Settings<'_>, cfg: &Config, name: &str) {
    panel.set_details(name.into());
    let options = registry::find(name).map_or(&[][..], |p| p.options);
    let items = options
        .iter()
        .map(|o| {
            let value = cfg.option(registry::find(name).unwrap(), o.0);
            let mut row = PluginOption {
                key: o.0.into(),
                label: t!(o.1).into(),
                value: value
                    .as_str()
                    .map(SharedString::from)
                    .unwrap_or_else(|| value.to_string().into()),
                ..Default::default()
            };
            row.kind = match o.2 {
                Kind::Bool(_) => "bool",
                Kind::Text(_) => "text",
                Kind::Number(..) => "number",
                Kind::Choice(items) => {
                    row.choices = model(
                        items
                            .iter()
                            .map(|(_, label)| SharedString::from(t!(label)))
                            .collect(),
                    );
                    row.index = items
                        .iter()
                        .position(|(key, _)| value == *key)
                        .unwrap_or_default() as i32;
                    "list"
                }
            }
            .into();
            row
        })
        .collect();
    panel.set_options(model(items));
}

pub(super) fn page(w: &AppWindow, cfg: &Config, defaults: &[Color]) {
    let s = w.global::<Settings>();
    let page = if s.get_shown() { s.get_page() } else { -1 };
    super::appearance::show(w, cfg, defaults);
    s.set_no_trim(cfg.no_trim);
    s.set_no_min(cfg.no_min);
    s.set_frameless(!cfg.system_bar);
    w.global::<crate::Updates>().set_automatic(!cfg.no_updates);
    crate::updater::automatic(w, !cfg.no_updates);
    super::ports::sync(w, cfg);
    if page != 10 {
        super::store::close(w);
    }
    if page == 10 {
        let mut rows: Vec<_> = REGISTRY
            .iter()
            .map(|p| PluginRow {
                name: p.name.into(),
                description: t!(p.description).into(),
                enabled: cfg.enabled(p.name),
                external: false,
            })
            .collect();
        for m in &cfg.installed {
            rows.push(PluginRow {
                name: m.name.as_str().into(),
                description: m.description().into(),
                external: true,
                enabled: cfg.enabled(&m.name),
            });
        }
        s.set_plugins(model(rows));
        details(&s, cfg, &s.get_details());
    } else {
        s.set_plugins(ModelRc::default());
        s.set_options(ModelRc::default());
        s.set_details(SharedString::new());
    }
    if page == 11 {
        s.set_css(cfg.css.as_str().into());
        s.set_links(model(cfg.links.iter().map(|k| k.as_str().into()).collect()));
    } else {
        s.set_css(SharedString::new());
        s.set_links(ModelRc::default());
    }
    if page < 0 {
        s.set_status(SharedString::new());
    }
}

pub(super) fn feedback(s: &Settings<'_>, msg: &str, error: bool) {
    s.set_error(error);
    s.set_status(msg.into());
}

fn draft(w: &AppWindow, defaults: &[Color], css: &str) -> Result<()> {
    let colors = themes::normalize(css)?;
    let s = w.global::<Settings>();
    s.set_css(colors.as_str().into());
    themes::apply(w, defaults, &colors);
    feedback(
        &s,
        &tf!(
            "Vista previa de {} colores. El resto del CSS se ignora.",
            colors.lines().count()
        ),
        false,
    );
    Ok(())
}

fn download(w: &AppWindow, url: &str) -> Result<()> {
    let s = w.global::<Settings>();
    if s.get_loading() {
        return Ok(());
    }
    if url.len() > 1024 {
        return Err(t!("El enlace es demasiado largo."));
    }
    let weak = w.as_weak();
    let url = url.trim().to_owned();
    std::thread::Builder::new()
        .name("tema".into())
        .spawn(move || {
            let result = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|_| t!("No se pudo iniciar la descarga."))
                .and_then(|rt| rt.block_on(themes::fetch(&url)));
            let _ = weak.upgrade_in_event_loop(move |w| {
                let s = w.global::<Settings>();
                s.set_loading(false);
                if s.get_shown() && s.get_page() == 11 {
                    match result {
                        Ok(colors) => {
                            s.set_css(colors.into());
                            feedback(
                                &s,
                                t!("Colores importados. Pulsa Vista previa para probarlos."),
                                false,
                            );
                        }
                        Err(e) => feedback(&s, e, true),
                    }
                }
            });
        })
        .map_err(|_| t!("No se pudo iniciar el hilo."))?;
    s.set_loading(true);
    feedback(&s, t!("Leyendo el tema…"), false);
    Ok(())
}

/// Pide el archivo de una acción y la repite con su ruta.
#[cfg(windows)]
fn pick(w: &AppWindow, action: &str) -> Result<()> {
    let (kind, again) = (action.to_owned(), action.to_owned());
    let opened = crate::files::ask(
        w,
        move |dialog| match kind.as_str() {
            "folder" => dialog.pick_folder().map(|p| p.join("manifest.json")),
            "export" => dialog
                .add_filter("DisCol", &["json"])
                .set_file_name("discol.json")
                .save_file(),
            "file" => dialog.add_filter(t!("Tema"), &["css"]).pick_file(),
            _ => dialog.add_filter("JSON", &["json"]).pick_file(),
        },
        move |w, path| {
            let path = SharedString::from(&*path.to_string_lossy());
            w.global::<Settings>()
                .invoke_action(again.into(), "".into(), path);
        },
    );
    if opened {
        Ok(())
    } else {
        Err(t!("No se pudo abrir el selector de archivos."))
    }
}
#[cfg(not(windows))]
fn pick(_: &AppWindow, _: &str) -> Result<()> {
    Ok(())
}

#[cfg(windows)]
fn restart() -> Result<()> {
    use std::os::windows::process::CommandExt;
    // La instancia nueva espera a que la anterior libere el bloqueo.
    // La ruta nunca se interpola en el código de PowerShell.
    let error = t!("No se pudo reiniciar DisCol.");
    let shell = std::env::var_os("SystemRoot").ok_or(error)?;
    Command::new(std::path::PathBuf::from(shell).join("System32/WindowsPowerShell/v1.0/powershell.exe"))
        .creation_flags(0x08000000)
        .env("DISCOL_RESTART_EXE",std::env::current_exe().map_err(|_|error)?)
        .args(["-NoProfile","-NonInteractive","-Command",&format!("Wait-Process -Id {} -ErrorAction SilentlyContinue; Start-Process -FilePath $env:DISCOL_RESTART_EXE",std::process::id())])
        .spawn().map_err(|_|error)?;
    crate::ui::quit_app();
    Ok(())
}
#[cfg(not(windows))]
fn restart() -> Result<()> {
    Err(t!("Reinicio disponible en Windows."))
}

fn set_option(c: &mut Config, name: &str, key: &str, value: &str) -> Result<()> {
    let spec = registry::find(name)
        .and_then(|p| p.options.iter().find(|o| o.0 == key))
        .ok_or(t!("Opción desconocida."))?;
    let value = match spec.2 {
        Kind::Bool(_) => (value == "true").into(),
        Kind::Number(..) => value
            .parse::<i64>()
            .map_err(|_| t!("Escribe un número entero."))?
            .into(),
        Kind::Text(_) => value.into(),
        Kind::Choice(items) => items
            .get(value.parse::<usize>().unwrap_or(usize::MAX))
            .ok_or(t!("Selección inválida."))?
            .0
            .into(),
    };
    if !spec.validate(&value) {
        return Err(t!("El valor supera los límites de esta opción."));
    }
    c.plugins
        .entry(name.into())
        .or_default()
        .options
        .insert(key.into(), value);
    Ok(())
}

fn action(
    w: &AppWindow,
    defaults: &[Color],
    kind: &str,
    key: &str,
    value: &str,
    refresh: &dyn Fn(),
) -> Result<()> {
    let s = w.global::<Settings>();
    match kind {
        "page" | "dismiss" => {
            if kind == "page" && matches!(s.get_page(), 10 | 11) {
                page(w, &Config::load()?, defaults);
            } else {
                CONFIG.with_borrow(|cfg| page(w, cfg, defaults));
            }
            return Ok(());
        }
        "drag" | "minimize" | "maximize" | "close" => {
            match kind {
                "drag" => {
                    w.window().with_winit_window(|win| {
                        let _ = win.drag_window();
                    });
                }
                "minimize" => w.window().set_minimized(true),
                "maximize" => w.window().set_maximized(!w.window().is_maximized()),
                _ => w
                    .window()
                    .dispatch_event(slint::platform::WindowEvent::CloseRequested),
            }
            return Ok(());
        }
        "details" => {
            let name = if key == s.get_details().as_str() {
                ""
            } else {
                key
            };
            details(&s, &Config::load()?, name);
            return Ok(());
        }
        "store-refresh" => {
            refresh();
            return Ok(());
        }
        "store" => return super::store::action(w, defaults, key, value, refresh),
        "restart" => return restart(),
        "open" => {
            let file = config::path()?;
            let dir = file.parent().unwrap();
            std::fs::create_dir_all(dir)
                .and_then(|_| Command::new("explorer.exe").arg(dir).spawn())
                .map_err(|_| t!("No se pudo abrir la carpeta."))?;
            return Ok(());
        }
        "accent" => return draft(w, defaults, &themes::override_accent(&s.get_css(), key)?),
        "preview" => return draft(w, defaults, key),
        "url" => return download(w, key),
        _ => {}
    }
    let mut cfg = if kind == "import" {
        Config::load().unwrap_or_default()
    } else {
        Config::load()?
    };
    let mut msg = String::new();
    match kind {
        "appearance" => cfg.appearance.mode = key.parse().map_err(|_| t!("Modo inválido."))?,
        "season" => cfg.appearance.season = key.parse().map_err(|_| t!("Temporada inválida."))?,
        "trim" => cfg.no_trim = !cfg.no_trim,
        "updates" => cfg.no_updates = !cfg.no_updates,
        "min" => cfg.no_min = !cfg.no_min,
        "frame" => cfg.system_bar = !cfg.system_bar,
        "toggle" => {
            let e = cfg.plugins.entry(key.into()).or_default();
            e.enabled = !e.enabled;
        }
        "option" => set_option(&mut cfg, &s.get_details(), key, value)?,
        "remove" => {
            cfg.installed.retain(|m| m.name != key);
            cfg.plugins.remove(key);
            s.set_details(SharedString::new());
        }
        "css" => {
            cfg.css = themes::normalize(key)?;
            cfg.store_theme = None;
            msg = t!("Colores guardados.").into();
        }
        "install" | "folder" | "export" | "import" | "file" => {
            if value.is_empty() {
                return pick(w, kind);
            }
            let path = std::path::PathBuf::from(value);
            match kind {
                "export" => {
                    cfg.export(&path)?;
                    feedback(&s, t!("Copia guardada."), false);
                    return Ok(());
                }
                "file" => return draft(w, defaults, &config::read(&path, config::LIMIT)?),
                "import" => msg = cfg.import(&config::read(&path, config::LIMIT)?)?,
                _ => {
                    let m = serde_json::from_str(&config::read(&path, 8192)?).map_err(|_| {
                        t!("Manifiesto inválido. Usa un JSON declarativo de DisCol.")
                    })?;
                    cfg.install(m)?;
                    msg = t!("Plugin instalado. Revisa su permiso y actívalo en Todos.").into();
                }
            }
        }
        _ => return Err(t!("Acción desconocida.")),
    }
    cfg.save()?;
    page(w, &cfg, defaults);
    activate(cfg.runtime());
    if matches!(kind, "option" | "toggle" | "remove" | "import") {
        refresh();
    }
    feedback(&s, &msg, false);
    Ok(())
}

pub fn connect(w: &AppWindow, refresh: impl Fn() + 'static) {
    let cfg = Config::load().unwrap_or_default().runtime();
    let defaults = themes::original(w);
    super::appearance::connect(w, defaults.clone());
    activate(cfg);
    CONFIG.with_borrow(|cfg| page(w, cfg, &defaults));
    let s = w.global::<Settings>();
    themes::connect(&s);
    super::store::gallery::connect(w);
    s.set_version(env!("CARGO_PKG_VERSION").into());
    s.on_matches(|label, query| {
        query.is_empty() || label.to_lowercase().contains(&query.to_lowercase())
    });
    let weak = w.as_weak();
    s.on_action(move |kind, key, value| {
        let Some(w) = weak.upgrade() else { return };
        if let Err(msg) = action(&w, &defaults, &kind, &key, &value, &refresh) {
            feedback(&w.global::<Settings>(), msg, true);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::{
        Model,
        platform::{Key, WindowEvent},
    };

    #[test]
    fn settings_shortcut_models_and_preview() {
        i_slint_backend_testing::init_no_event_loop();
        let w = AppWindow::new().unwrap();
        w.window().set_size(slint::LogicalSize::new(1100., 700.));
        let defaults = themes::original(&w);
        let cfg = Config::default();
        let s = w.global::<Settings>();
        w.show().unwrap();
        let key = |text: SharedString, down: bool| {
            w.window().dispatch_event(if down {
                WindowEvent::KeyPressed { text }
            } else {
                WindowEvent::KeyReleased { text }
            })
        };
        key(Key::Control.into(), true);
        key(",".into(), true);
        key(",".into(), false);
        key(Key::Control.into(), false);
        assert!(s.get_shown());
        s.set_page(10);
        page(&w, &cfg, &defaults);
        assert_eq!(s.get_plugins().row_count(), REGISTRY.len());
        details(&s, &cfg, "FakeNitro");
        assert_eq!(s.get_options().row_count(), 2);
        let shop = w.global::<crate::PluginShop>();
        shop.set_items(model(vec![crate::ShopItem::default()]));
        let epoch = shop.get_epoch();
        s.set_page(11);
        page(&w, &cfg, &defaults);
        assert_eq!(s.get_plugins().row_count(), 0);
        assert_eq!(shop.get_items().row_count(), 0);
        assert_ne!(shop.get_epoch(), epoch);
        let initial = w.global::<crate::Theme>().get_surface_2();
        draft(&w, &defaults, "--background-primary:#432;").unwrap();
        assert_ne!(initial, w.global::<crate::Theme>().get_surface_2());
        i_slint_backend_testing::testing_backend::mock_elapsed_time(50);
        key(Key::Escape.into(), true);
        assert!(!s.get_shown());
        page(&w, &cfg, &defaults);
        assert_eq!(initial, w.global::<crate::Theme>().get_surface_2());
        assert!(s.get_css().is_empty());
    }

    #[test]
    fn option_types() {
        let mut cfg = Config::default();
        set_option(&mut cfg, "ShowMeYourName", "mode", "2").unwrap();
        assert_eq!(
            cfg.text(registry::find("ShowMeYourName").unwrap(), "mode"),
            "user"
        );
        assert!(set_option(&mut cfg, "FakeNitro", "emojiSize", "0").is_err());
        assert!(set_option(&mut cfg, "FakeNitro", "emojiSize", "64").is_ok());
        assert!(cfg.runtime().plugins.is_empty());
    }
}
