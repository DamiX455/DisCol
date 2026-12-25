//! QuickCSS es una lista de colores. No se ejecutan selectores, URL ni @import.
use super::config::{Config, LIMIT, Result};
use crate::{AppWindow, Theme};
use slint::{Color, ComponentHandle};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::time::Duration;

macro_rules! palette {
    ($(($name:literal,$get:ident,$set:ident)),*) => {
        const NAMES:&[&str]=&[$($name),*, ACCENT];
        pub fn inherit(w:&AppWindow,to:&Theme<'_>){
            let from=w.global::<Theme>();
            $(to.$set(from.$get());)*
            to.set_vision(from.get_vision());
            to.set_movement(from.get_movement());
            to.set_motion_level(from.get_motion_level());
            to.set_speed_percent(from.get_speed_percent());
            to.set_open_popups(from.get_open_popups());
            to.set_avatar_shape(from.get_avatar_shape());
            to.set_avatar_round(from.get_avatar_round());
            to.set_body_weight(from.get_body_weight());
            to.set_corners(from.get_corners());
            to.set_reduce_motion(from.get_reduce_motion());
            to.set_font_family(from.get_font_family());
            to.set_on_accent(from.get_on_accent());
            to.set_accent_fill_pressed(from.get_accent_fill_pressed());
            to.set_accent_hover(from.get_accent_hover());
        }
        pub fn original(w:&AppWindow)->Vec<Color>{
            defaults_for(&w.global::<Theme>())
        }
        pub(super) fn defaults_for(theme:&Theme<'_>)->Vec<Color>{
            vec![$(theme.$get()),*]
        }
        pub fn apply(w:&AppWindow,defaults:&[Color],css:&str){
            let theme=w.global::<Theme>();
            paint(&theme, defaults, css);
            theme.invoke_apply_layers(false);
            crate::season::titlebar::palette(w.window(), &theme);
            crate::ui::refresh_call_colors();
        }
        pub(super) fn paint(theme:&Theme<'_>,defaults:&[Color],css:&str){
            let colors=parse(css);
            let mut old=defaults.iter();
            $(theme.$set(colors.get($name).copied().unwrap_or(*old.next().unwrap()));)*
            finish(theme, colors.get(ACCENT).copied());
        }
    }
}
palette!(
    ("--background-primary", get_surface_2, set_surface_2),
    ("--background-secondary", get_surface, set_surface),
    ("--background-tertiary", get_bg, set_bg),
    ("--background-floating", get_surface_3, set_surface_3),
    ("--background-secondary-alt", get_card, set_card),
    ("--background-modifier-hover", get_hover, set_hover),
    ("--background-modifier-selected", get_selected, set_selected),
    ("--background-modifier-accent", get_divider, set_divider),
    ("--text-normal", get_text, set_text),
    ("--text-muted", get_text_muted, set_text_muted),
    ("--discol-text-faint", get_text_faint, set_text_faint),
    ("--text-link", get_accent, set_accent),
    ("--brand-experiment", get_accent_fill, set_accent_fill),
    (
        "--brand-experiment-560",
        get_accent_fill_hover,
        set_accent_fill_hover
    ),
    ("--status-danger", get_base_danger, set_base_danger),
    ("--status-positive", get_base_voice, set_base_voice),
    ("--status-warning", get_base_warning, set_base_warning),
    ("--scrollbar-thin-thumb", get_scroll_thumb, set_scroll_thumb),
    (
        "--background-mentioned",
        get_base_mention_bg,
        set_base_mention_bg
    )
);

// Mismos tokens que los temas importados: se puede editar y compartir.
pub(crate) const LIGHT: &str = include_str!("claro.css");

const ACCENT: &str = "--discol-accent";

// Chat, canales, carril y acento. Las tarjetas usan los mismos valores.
const PRESETS: [[u32; 4]; 6] = [
    [0x050914, 0x0a1020, 0x02050c, 0x759eff],
    [0x0d0407, 0x17080c, 0x080204, 0xf24761],
    [0x040e10, 0x081619, 0x020709, 0x51e3c2],
    [0x110710, 0x1b0b17, 0x090309, 0xff85b9],
    [0x060e08, 0x0b160d, 0x030804, 0x83cd76],
    [0x090514, 0x110b1c, 0x05020a, 0xcb81ff],
];

// El índice 6 sigue reservado al modo claro para conservar la restauración.
const COMMUNITY: [[u32; 5]; 5] = [
    [0x1e1e2e, 0x181825, 0x11111b, 0xcba6f7, 0xcdd6f4], // Catppuccin Mocha
    [0x2e3440, 0x282e39, 0x232831, 0x88c0d0, 0xeceff4], // Nord
    [0x282828, 0x242424, 0x1d2021, 0xfabd2f, 0xebdbb2], // Gruvbox
    [0x1a1b26, 0x16161e, 0x101014, 0x7aa2f7, 0xc0caf5], // Tokyo Night
    [0x191724, 0x1f1d2e, 0x13111d, 0xebbcba, 0xe0def4], // Rosé Pine
];

fn community(i: i32) -> Option<&'static [u32; 5]> {
    COMMUNITY.get(usize::try_from(i).ok()?.checked_sub(7)?)
}

fn preset(i: i32) -> String {
    if let Some([chat, side, rail, accent, text]) = community(i) {
        return format!(
            "--background-primary: #{chat:06x}; --background-secondary: #{side:06x}; \
             --background-tertiary: #{rail:06x}; --background-floating: #{:06x}; \
             --background-secondary-alt: #{:06x}; --text-link: #{accent:06x}; \
             --text-normal: #{text:06x}; --text-muted: #c2c7d5; --discol-text-faint: #b6bccb; \
             --brand-experiment: #{accent:06x}; --background-mentioned: #{accent:06x}16; \
             --status-danger: #ff9a9f; --status-positive: #7adba3; \
             --background-modifier-selected: #{accent:06x}18;",
            side + 0x0c0c0c,
            chat + 0x060606
        );
    }
    if i == 6 {
        return LIGHT.into();
    }
    let Some([chat, side, rail, accent]) = PRESETS.get(i as usize) else {
        return String::new();
    };
    format!(
        "--background-primary: #{chat:06x}; --background-secondary: #{side:06x}; \
        --background-tertiary: #{rail:06x}; --background-floating: #{:06x}; \
        --background-secondary-alt: #{:06x}; --text-link: #{accent:06x}; \
        --brand-experiment: #{accent:06x}; --background-mentioned: #{accent:06x}26; \
        --background-modifier-selected: #{accent:06x}30;",
        side + 0x080808,
        chat + 0x080808
    )
}

fn luminance(c: Color) -> f32 {
    let linear = |v: u8| {
        let x = f32::from(v) / 255.;
        if x <= 0.04045 {
            x / 12.92
        } else {
            ((x + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(c.red()) + 0.7152 * linear(c.green()) + 0.0722 * linear(c.blue())
}

fn finish(t: &Theme<'_>, custom: Option<Color>) {
    let light = t.get_light();
    if let Some(c) = custom {
        let tint = |a| Color::from_argb_u8(a, c.red(), c.green(), c.blue());
        t.set_accent_fill(tint(255));
        // Los enlaces deben seguir visibles incluso con botones negros.
        let mut link = tint(255);
        if light {
            while luminance(link) > 0.07 {
                link = link.mix(&Color::from_rgb_u8(0, 0, 0), 0.85);
            }
        } else {
            while luminance(link) < 0.30 {
                link = link.mix(&Color::from_rgb_u8(255, 255, 255), 0.85);
            }
        }
        t.set_accent(link);
        let overlay = |a| Color::from_argb_u8(a, link.red(), link.green(), link.blue());
        t.set_base_mention_bg(overlay(38));
        t.set_selected(overlay(48));
    }
    let fill = t.get_accent_fill();
    let black = luminance(fill) >= 0.179;
    let ink = if black { 0 } else { 255 };
    t.set_on_accent(Color::from_rgb_u8(ink, ink, ink));
    t.set_accent_hover(if light {
        t.get_accent().darker(0.2)
    } else {
        t.get_accent().brighter(0.2)
    });
    let shade = |n| {
        if black {
            fill.brighter(n)
        } else {
            fill.darker(n)
        }
    };
    if custom.is_some()
        || t.get_accent() == fill
        || (luminance(t.get_accent_fill_hover()) >= 0.179) != black
    {
        t.set_accent_fill_hover(shade(0.14));
    }
    t.set_accent_fill_pressed(shade(0.22));
}

pub fn override_accent(css: &str, hex: &str) -> Result<String> {
    let mut base: String = normalize(css)?
        .lines()
        .filter(|line| !line.starts_with(ACCENT))
        .map(|line| format!("{line}\n"))
        .collect();
    if let Some(rgb) = dl_core::profile::parse_hex(hex) {
        base.push_str(&format!("{ACCENT}: #{rgb:06x};"));
    }
    Ok(base)
}

pub fn connect(s: &crate::Settings<'_>) {
    use dl_core::profile::{parse_hex, to_hex};
    s.on_accent_hex(|c| to_hex(c.as_argb_encoded() & 0xffffff).into());
    s.on_normalize_color(|h| parse_hex(&h).map(to_hex).unwrap_or_default().into());
    s.on_swatch(|h| color(&h).unwrap_or_default());
    s.on_palette(|i| preset(i).into());
    s.on_sample(|i| {
        PRESETS
            .get(i as usize)
            .map(|p| p[3])
            .or_else(|| community(i).map(|p| p[3]))
            .map(|rgb| Color::from_argb_encoded(0xff000000 | rgb))
            .unwrap_or_default()
    });
    s.on_image_save(|dark, light| save_pair(&dark, &light).is_ok());
    s.on_image_undo(|| undo_pair().is_ok());
}

/// Lo que había antes de «Guardar los dos temas».
struct Before {
    css: String,
    appearance: super::appearance::Appearance,
    store_theme: Option<(String, String, String)>,
}

thread_local! {
    static UNDO: RefCell<Option<Before>> = const { RefCell::new(None) };
}

/// El tema oscuro en su ranura y el claro en la suya; el modo (oscuro,
/// claro o como Windows) se queda como estaba.
fn save_pair(dark: &str, light: &str) -> Result<()> {
    let (dark, light) = (normalize(dark)?, normalize(light)?);
    let mut cfg = Config::load()?;
    let before = Before {
        css: cfg.css.clone(),
        appearance: cfg.appearance.clone(),
        store_theme: cfg.store_theme.clone(),
    };
    let mode = cfg.appearance.mode;
    for (slot, css) in [(0, dark), (1, light)] {
        cfg.appearance.mode = slot;
        cfg.resolve_mode();
        cfg.css = css;
        cfg.store_theme = None;
    }
    cfg.appearance.mode = mode;
    cfg.resolve_mode();
    cfg.save()?;
    super::activate(cfg.runtime());
    UNDO.set(Some(before));
    Ok(())
}

/// Las dos ranuras como estaban; el modo y la temporada, los de ahora.
fn undo_pair() -> Result<()> {
    let before = UNDO.take().ok_or(t!("No hay nada que deshacer."))?;
    let mut cfg = Config::load()?;
    let (mode, season) = (cfg.appearance.mode, cfg.appearance.season);
    cfg.css = before.css;
    cfg.appearance = before.appearance;
    cfg.store_theme = before.store_theme;
    cfg.appearance.mode = mode;
    cfg.appearance.season = season;
    cfg.resolve_mode();
    cfg.save()?;
    super::activate(cfg.runtime());
    Ok(())
}

#[test]
fn regression_call_colors() {
    i_slint_backend_testing::init_no_event_loop();
    let w = AppWindow::new().unwrap();
    let overlay = crate::CallOverlay::new().unwrap();
    let ring = crate::RingWindow::new().unwrap();
    apply(
        &w,
        &original(&w),
        "--background-primary: #223344; --text-normal: #aabbcc;",
    );
    for theme in [overlay.global::<Theme>(), ring.global::<Theme>()] {
        inherit(&w, &theme);
        assert_eq!(theme.get_surface_2(), Color::from_rgb_u8(34, 51, 68));
        assert_eq!(theme.get_text(), Color::from_rgb_u8(170, 187, 204));
    }
}

fn color(value: &str) -> Option<Color> {
    let s = value.trim_end_matches("!important").trim();
    if let Some(hex) = s.strip_prefix('#') {
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let number = u32::from_str_radix(hex, 16).ok()?;
        let rgba = match hex.len() {
            3 | 4 => {
                let mut n = 0;
                for c in hex.chars() {
                    n = n * 256 + c.to_digit(16)? * 17;
                }
                if hex.len() == 3 { n * 256 + 255 } else { n }
            }
            6 => number * 256 + 255,
            8 => number,
            _ => return None,
        };
        return Some(Color::from_argb_encoded(rgba.rotate_right(8)));
    }
    let (func, body) = s.strip_suffix(')')?.split_once('(')?;
    let mut parts = body.split([',', ' ', '/']).filter(|s| !s.is_empty());
    let mut next = || {
        parts
            .next()?
            .trim_end_matches('%')
            .parse::<f32>()
            .ok()
            .filter(|n| n.is_finite())
    };
    let (x, y, z) = (next()?, next()?, next()?);
    let a = match parts.next() {
        None => 1.,
        Some(v) => v.parse::<f32>().ok()?,
    };
    if !(0.0..=1.).contains(&a) || parts.next().is_some() {
        return None;
    }
    let (r, g, b) = match func {
        "rgb" | "rgba" if !body.contains('%') => (x, y, z),
        "hsl" | "hsla" if (0.0..=100.).contains(&y) && (0.0..=100.).contains(&z) => {
            let l = z / 100.;
            let value = |n: f32| {
                let k = (n + x / 30.).rem_euclid(12.);
                255. * (l - y / 100. * l.min(1. - l) * (k - 3.).min(9. - k).clamp(-1., 1.))
            };
            (value(0.), value(8.), value(4.))
        }
        _ => return None,
    };
    Some(Color::from_argb_u8(
        (a * 255.).round() as u8,
        r.round() as u8,
        g.round() as u8,
        b.round() as u8,
    ))
}

fn parse(css: &str) -> BTreeMap<&'static str, Color> {
    let mut colors = BTreeMap::new();
    let mut clean = String::new();
    let mut rest = css;
    while let Some((prefix, comment)) = rest.split_once("/*") {
        clean.push_str(prefix);
        rest = comment.split_once("*/").map_or("", |(_, r)| r);
    }
    clean.push_str(rest);
    for declaration in clean.split(['{', '}', ';']) {
        if let Some((key, value)) = declaration.trim().split_once(':') {
            let name = match key.trim() {
                "--background-base-lower" => "--background-primary",
                "--background-base-low" => "--background-secondary",
                "--background-base-lowest" => "--background-tertiary",
                "--brand-500" => "--brand-experiment",
                "--text-default" => "--text-normal",
                key => key,
            };
            if let Some(&key) = NAMES.iter().find(|k| **k == name)
                && let Some(c) = color(value.trim())
            {
                colors.insert(key, c);
            }
        }
    }
    colors
}

pub fn normalize(css: &str) -> Result<String> {
    if css.len() > LIMIT {
        return Err(t!("Máximo 512 KiB de CSS."));
    }
    let colors = parse(css);
    if !css.trim().is_empty() && colors.is_empty() {
        return Err(t!(
            "No se encontraron variables compatibles. Usa colores HEX, RGB o HSL."
        ));
    }
    Ok(colors
        .into_iter()
        .map(|(k, c)| format!("{k}: #{:08x};\n", c.as_argb_encoded().rotate_left(8)))
        .collect())
}

// Cliente aislado, solo tras pulsar Importar. No sigue redirecciones ni
// hereda proxy, cookies o cabeceras de la sesión de Discord.
pub async fn fetch(link: &str) -> Result<String> {
    let url = reqwest::Url::parse(link).map_err(|_| t!("Enlace inválido."))?;
    let host = url.host_str().ok_or(t!("Falta el servidor."))?;
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || !(matches!(
            host,
            "raw.githubusercontent.com" | "gist.githubusercontent.com" | "cdn.jsdelivr.net"
        ) || host.ends_with(".github.io"))
    {
        return Err(t!(
            "Usa HTTPS de GitHub Raw, GitHub Pages, Gist o jsDelivr. Para otros sitios, importa el archivo."
        ));
    }
    let client = crate::tls::client()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(12))
        .build()
        .map_err(|_| t!("No se pudo iniciar HTTPS."))?;
    crate::guard::contact(url.as_str(), t!("Temas"));
    let mut response = client
        .get(url)
        .send()
        .await
        .map_err(|_| t!("No se pudo leer el tema."))?;
    if !response.status().is_success() {
        return Err(t!("Se necesita un enlace directo al CSS."));
    }
    let mut data = vec![];
    while let Some(chunk) = response.chunk().await.map_err(|_| t!("Tema incompleto."))? {
        if data.len() + chunk.len() > LIMIT {
            return Err(t!("Máximo 512 KiB de CSS."));
        }
        data.extend_from_slice(&chunk);
    }
    normalize(std::str::from_utf8(&data).map_err(|_| t!("CSS no válido."))?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn light_contrast_and_return_to_oled() {
        i_slint_backend_testing::init_no_event_loop();
        let w = AppWindow::new().unwrap();
        let defaults = original(&w);
        let t = w.global::<Theme>();
        let ratio = |fg, bg| {
            let (a, b) = (luminance(fg), luminance(bg));
            (a.max(b) + 0.05) / (a.min(b) + 0.05)
        };
        apply(&w, &defaults, &normalize(LIGHT).unwrap());
        assert!(t.get_light());
        for vision in 0..=3 {
            t.set_vision(vision);
            for bg in [
                t.get_bg(),
                t.get_surface(),
                t.get_surface_2(),
                t.get_surface_3(),
                t.get_surface_3_hover(),
                t.get_card(),
                t.get_code_bg(),
            ] {
                for fg in [
                    t.get_text(),
                    t.get_text_muted(),
                    t.get_text_faint(),
                    t.get_accent(),
                    t.get_accent_hover(),
                    t.get_mention_text(),
                    t.get_danger(),
                    t.get_voice(),
                    t.get_warning(),
                ] {
                    assert!(ratio(fg, bg) >= 4.5, "{fg:?} sobre {bg:?}");
                }
                assert!(ratio(t.get_scroll_thumb(), bg) >= 3.);
                assert!(ratio(t.get_divider(), bg) >= 3.);
            }
            for bg in [
                t.get_accent_fill(),
                t.get_accent_fill_hover(),
                t.get_accent_fill_pressed(),
                t.get_danger_fill(),
                t.get_voice_fill(),
            ] {
                assert!(ratio(t.get_on_accent(), bg) >= 4.5);
            }
        }
        t.set_vision(0);
        for hex in ["#fff", "#000", "#ffff00"] {
            apply(&w, &defaults, &override_accent(LIGHT, hex).unwrap());
            assert!(ratio(t.get_accent(), t.get_surface_3_hover()) >= 4.5);
        }
        apply(&w, &defaults, "");
        assert!(!t.get_light());
        assert_eq!(original(&w), defaults);
    }

    #[test]
    fn community_palettes_have_readable_text() {
        for i in 7..12 {
            let colors = parse(&normalize(&preset(i)).unwrap());
            for key in [
                "--text-normal",
                "--text-muted",
                "--discol-text-faint",
                "--text-link",
            ] {
                for surface in [
                    "--background-primary",
                    "--background-secondary",
                    "--background-tertiary",
                    "--background-floating",
                    "--background-secondary-alt",
                ] {
                    assert!(
                        (luminance(colors[key]) + 0.05) / (luminance(colors[surface]) + 0.05)
                            >= 4.5,
                        "{i}: {key} en {surface}"
                    );
                }
            }
        }
        assert_eq!(preset(6), LIGHT);
        assert!(preset(12).is_empty());
        assert!(preset(i32::MIN).is_empty());
    }

    #[test]
    fn presets_and_accent_round_trip() {
        i_slint_backend_testing::init_no_event_loop();
        let w = AppWindow::new().unwrap();
        let defaults = original(&w);
        let t = w.global::<Theme>();
        for i in 0..6 {
            let css = normalize(&preset(i)).unwrap();
            apply(&w, &defaults, &css);
            assert!(luminance(t.get_surface_2()) < 0.01);
            for hex in ["#000", "#fff", "#757575", "#767676", "#ff0000", "#0000ff"] {
                let edited = override_accent(&css, hex).unwrap();
                apply(&w, &defaults, &edited);
                assert_eq!(t.get_accent_fill(), color(hex).unwrap());
                assert_eq!(t.get_selected().red(), t.get_accent().red());
                assert_eq!(t.get_mention_bg().blue(), t.get_accent().blue());
                let fg = luminance(t.get_on_accent());
                for c in [
                    t.get_accent_fill(),
                    t.get_accent_fill_hover(),
                    t.get_accent_fill_pressed(),
                ] {
                    let bg = luminance(c);
                    assert!((fg.max(bg) + 0.05) / (fg.min(bg) + 0.05) >= 4.5);
                }
                assert_eq!(override_accent(&edited, "").unwrap(), css);
            }
        }
    }

    #[test]
    fn colors_only() {
        let input = "/* --text-muted:#ddd; */:root {--text-normal: rgb(255, 10, 2);--brand-500:#abc; background:url(x);--bad:#aaa;--text-link:hsl(120 100% 50%);}";
        let s = normalize(input).unwrap();
        assert_eq!(
            s,
            "--brand-experiment: #aabbccff;\n--text-link: #00ff00ff;\n--text-normal: #ff0a02ff;\n"
        );
        assert_eq!(normalize(&s).unwrap(), s);
        assert!(normalize("--text-normal: url(x);").is_err());
        assert!(normalize("--text-normal: #áá;").is_err());
        assert_eq!(color("#0008").unwrap().alpha(), 136);
    }
    #[tokio::test]
    async fn refuses_non_theme_hosts() {
        for url in [
            "http://raw.githubusercontent.com/foo",
            "https://127.0.0.1/foo",
            "https://github.io.evil.test/x",
        ] {
            assert!(fetch(url).await.is_err());
        }
    }
}
