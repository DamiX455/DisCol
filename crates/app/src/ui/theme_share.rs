//! Formato portátil. Solo colores normalizados e índices de efectos integrados.
use crate::{AppWindow, Backdrop, Settings, Theme};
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
    photo: i32,
    dim: i32,
    effect: i32,
    intensity: i32,
    speed: i32,
    scope: i32,
    glass: bool,
    panels: [i32; 7],
}

const LIMIT: u64 = 8192;
fn parse(bytes: &[u8]) -> Option<Portable> {
    if bytes.len() > LIMIT as usize {
        return None;
    }
    let p: Portable = serde_json::from_slice(bytes).ok()?;
    (p.version == 1
        && (0..=6).contains(&p.photo)
        && (40..=95).contains(&p.dim)
        && (0..=4).contains(&p.effect)
        && (0..=2).contains(&p.intensity)
        && (0..=3).contains(&p.speed)
        && (0..=2).contains(&p.scope)
        && p.panels.iter().all(|n| (-1..=100).contains(n))
        && crate::plugins::normal_css(&p.colors) == p.colors)
        .then_some(p)
}

fn snapshot(w: &AppWindow) -> Portable {
    let b = w.global::<Backdrop>();
    let t = w.global::<Theme>();
    let s = w.global::<Settings>();
    let photo = b.get_photo();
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
        version: 1,
        colors: crate::plugins::normal_css(&colors),
        photo: if photo <= 6 { photo } else { 0 },
        dim: b.get_dim(),
        effect: b.get_kind(),
        intensity: b.get_intensity(),
        speed: b.get_speed(),
        scope: b.get_scope(),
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
    b.invoke_choose(p.effect, p.intensity, p.speed, p.scope);
    if p.photo == 0 {
        b.invoke_wallpaper_action("none".into(), 0)
    } else {
        b.invoke_wallpaper_action("built".into(), p.photo - 1)
    }
    b.invoke_wallpaper_action("dim".into(), p.dim);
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
            version: 1,
            colors: crate::plugins::normal_css("--text-normal: #abcdef;"),
            photo: 6,
            dim: 70,
            effect: 1,
            intensity: 2,
            speed: 3,
            scope: 0,
            glass: true,
            panels: [-1; 7],
        };
        assert!(!p.colors.is_empty());
        let bytes = serde_json::to_vec_pretty(&p).unwrap();
        assert_eq!(parse(&bytes).unwrap(), p);
        let mut extra = serde_json::to_value(&p).unwrap();
        extra["path"] = serde_json::json!("C:/fondo");
        assert!(parse(&serde_json::to_vec(&extra).unwrap()).is_none());
        p.photo = 7;
        assert!(parse(&serde_json::to_vec(&p).unwrap()).is_none());
        p.photo = 0;
        p.colors.push_str("/* dato privado */");
        assert!(parse(&serde_json::to_vec(&p).unwrap()).is_none());
        assert!(parse(&vec![0; 8193]).is_none());
    }
}
