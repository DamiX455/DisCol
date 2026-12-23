//! Formato portátil: solo colores normalizados y el nombre de un fondo de los
//! que trae la app.
use crate::{AppWindow, Backdrop, Settings, Theme, animated_bg};
use serde::{Deserialize, Serialize};
use slint::ComponentHandle;
use std::io::Read;
#[cfg(windows)]
use std::path::PathBuf;

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Portable {
    version: u8,
    colors: String,
    /// Vacío: sin fondo. Uno que esta versión no trae también queda sin él.
    wallpaper: String,
    strength: i32,
    shade: i32,
    glass: bool,
    panels: [i32; 7],
}

/// Hasta la 0.5: fondos y efectos por su número.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct First {
    version: u8,
    colors: String,
    photo: usize,
    dim: i32,
    effect: usize,
    intensity: i32,
    speed: i32,
    scope: i32,
    glass: bool,
    panels: [i32; 7],
}

impl From<First> for Portable {
    fn from(old: First) -> Portable {
        let photo = ["", "agujero", "agua", "humo", "brasas", "niebla", "aurora"].get(old.photo);
        let effect = ["", "agujero", "nebulosa", "lluvia", "aurora"].get(old.effect);
        let name = photo.filter(|n| !n.is_empty()).or(effect).unwrap_or(&"");
        Portable {
            version: 2,
            colors: old.colors,
            wallpaper: (*name).into(),
            strength: 2,
            shade: 1,
            glass: old.glass,
            panels: old.panels,
        }
    }
}

const LIMIT: u64 = 8192;
fn parse(bytes: &[u8]) -> Option<Portable> {
    if bytes.len() > LIMIT as usize {
        return None;
    }
    let first = serde_json::from_slice::<First>(bytes)
        .ok()
        .filter(|p| p.version == 1);
    let p = match first {
        Some(old) => old.into(),
        None => serde_json::from_slice::<Portable>(bytes).ok()?,
    };
    (p.version == 2
        && p.wallpaper.len() <= 40
        && (0..=2).contains(&p.strength)
        && (0..=2).contains(&p.shade)
        && p.panels.iter().all(|n| (-1..=100).contains(n))
        && crate::plugins::normal_css(&p.colors) == p.colors)
        .then_some(p)
}

fn snapshot(w: &AppWindow) -> Portable {
    let b = w.global::<Backdrop>();
    let t = w.global::<Theme>();
    let s = w.global::<Settings>();
    let mut colors = crate::plugins::normal_css(s.get_css().as_str());
    if t.get_auto_accent() && !t.get_contrast() && !t.get_ultra() {
        use std::fmt::Write;
        let _ = writeln!(
            colors,
            "--discol-accent: #{:06x};",
            t.get_accent_fill().as_argb_encoded() & 0xffffff
        );
    }
    Portable {
        version: 2,
        colors: crate::plugins::normal_css(&colors),
        wallpaper: animated_bg::shared(),
        strength: b.get_strength(),
        shade: b.get_shade(),
        glass: t.get_glass(),
        panels: [
            t.get_custom_servers_alpha(),
            t.get_custom_channels_alpha(),
            t.get_custom_chat_alpha(),
            t.get_custom_members_alpha(),
            t.get_custom_header_alpha(),
            t.get_custom_editor_alpha(),
            t.get_custom_call_alpha(),
        ],
    }
}

fn apply(w: &AppWindow, p: Portable) {
    let s = w.global::<Settings>();
    s.invoke_action("css".into(), p.colors.into(), "".into());
    if s.get_error() {
        return;
    }
    let t = w.global::<Theme>();
    let [servers, channels, chat, members, header, editor, call] = p.panels;
    t.set_custom_servers_alpha(servers);
    t.set_custom_channels_alpha(channels);
    t.set_custom_chat_alpha(chat);
    t.set_custom_members_alpha(members);
    t.set_custom_header_alpha(header);
    t.set_custom_editor_alpha(editor);
    t.set_custom_call_alpha(call);
    t.set_glass(p.glass);
    t.set_auto_accent(false);
    let b = w.global::<Backdrop>();
    match animated_bg::find(&p.wallpaper) {
        Some(i) => b.invoke_wallpaper_action("built".into(), i as i32),
        None => b.invoke_wallpaper_action("none".into(), 0),
    }
    b.invoke_wallpaper_action("strength".into(), p.strength);
    b.invoke_wallpaper_action("shade".into(), p.shade);
    t.invoke_save_visual();
}

#[cfg(windows)]
pub(super) fn choose(dialog: rfd::FileDialog, import: bool) -> Option<PathBuf> {
    let dialog = dialog.add_filter(t!("Tema de DisCol"), &["discoltema"]);
    if import {
        dialog.pick_file()
    } else {
        dialog.set_file_name("DisCol.discoltema").save_file()
    }
}

#[cfg(windows)]
pub(super) fn exchange(w: &AppWindow, file: PathBuf, import: bool) -> std::io::Result<()> {
    use std::{fs, io};
    if import {
        let mut bytes = Vec::new();
        fs::File::open(file)?
            .take(LIMIT + 1)
            .read_to_end(&mut bytes)?;
        apply(w, parse(&bytes).ok_or(io::ErrorKind::InvalidData)?);
    } else {
        if !file
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("discoltema"))
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let data = serde_json::to_vec_pretty(&snapshot(w))?;
        fs::write(file, data)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_portable_values() {
        let mut p = Portable {
            version: 2,
            colors: crate::plugins::normal_css("--text-normal: #abcdef;"),
            wallpaper: "dragon".into(),
            strength: 2,
            shade: 0,
            glass: true,
            panels: [-1; 7],
        };
        assert!(!p.colors.is_empty());
        let bytes = serde_json::to_vec_pretty(&p).unwrap();
        assert_eq!(parse(&bytes).unwrap(), p);
        let mut extra = serde_json::to_value(&p).unwrap();
        extra["path"] = serde_json::json!("C:/fondo");
        assert!(parse(&serde_json::to_vec(&extra).unwrap()).is_none());
        p.shade = 3;
        assert!(parse(&serde_json::to_vec(&p).unwrap()).is_none());
        p.shade = 0;
        p.colors.push_str("/* dato privado */");
        assert!(parse(&serde_json::to_vec(&p).unwrap()).is_none());
        assert!(parse(&vec![0; 8193]).is_none());
    }

    #[test]
    fn themes_of_older_versions_open() {
        let old = |photo: i32, effect: i32| {
            let old = serde_json::json!({
                "version": 1, "colors": "", "photo": photo, "dim": 70, "effect": effect,
                "intensity": 2, "speed": 3, "scope": 0, "glass": false, "panels": vec![-1; 7],
            });
            parse(&serde_json::to_vec(&old).unwrap()).map(|p| p.wallpaper)
        };
        for (photo, effect, name) in [
            (0, 0, ""),
            (1, 3, "agujero"),
            (6, 0, "aurora"),
            (0, 3, "lluvia"),
            (9, 9, ""),
        ] {
            let found = old(photo, effect).unwrap();
            assert_eq!(found, name);
            // El fondo ya no está, pero hay uno en su lugar.
            assert_eq!(
                animated_bg::find(&found).is_some(),
                !name.is_empty(),
                "{name}"
            );
        }
        assert!(old(-1, 0).is_none());
    }
}
