//! El editor y la tienda trabajan sobre la ranura activa. Una temporada
//! sustituye únicamente la paleta pintada, nunca el CSS de estas ranuras.
use super::{
    CONFIG,
    config::{Config, Result},
    themes,
};
use crate::{AppWindow, Settings, Theme, season};
use serde::{Deserialize, Serialize};
use slint::{Color, ComponentHandle};
use std::borrow::Cow;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Appearance {
    pub mode: i32,
    pub season: i32,
    light: bool,
    other: Option<String>,
    pub other_store: Option<(String, String, String)>,
}

impl Appearance {
    pub(super) fn validate(&mut self) -> Result<()> {
        if !(0..=2).contains(&self.mode) || !(0..=4).contains(&self.season) {
            return Err(t!("Modo o temporada inválidos."));
        }
        if let Some(css) = &mut self.other {
            *css = themes::normalize(css)?;
        }
        Ok(())
    }
}

impl Config {
    pub(super) fn resolve_mode(&mut self) -> bool {
        self.select_slot(self.appearance.mode == 2 && windows_light())
    }

    fn select_slot(&mut self, system: bool) -> bool {
        let a = &mut self.appearance;
        let light = a.mode == 1 || (a.mode == 2 && system);
        if light == a.light {
            return false;
        }
        let other = a.other.get_or_insert_with(|| {
            if light {
                themes::normalize(themes::LIGHT).unwrap_or_default()
            } else {
                String::new()
            }
        });
        std::mem::swap(&mut self.css, other);
        std::mem::swap(&mut self.store_theme, &mut a.other_store);
        a.light = light;
        true
    }

    fn displayed(&self, active: i32) -> Cow<'_, str> {
        let (chat, side, rail, accent, paper, ink) = match active {
            1 => ("160e20", "26132c", "0c0713", "ffa453", "fff8ef", "883800"),
            2 => ("061816", "0b2422", "03100e", "75e7ac", "f0fbf6", "006141"),
            3 => ("031827", "0b2537", "02111b", "53dfec", "effaff", "005879"),
            _ => return Cow::Borrowed(&self.css),
        };
        if self.appearance.light {
            Cow::Owned(format!(
                "{}; --background-primary: #{paper}; --discol-accent: #{ink};",
                themes::LIGHT
            ))
        } else {
            Cow::Owned(format!(
                "--background-primary: #{chat}; --background-secondary: #{side}; \
                --background-tertiary: #{rail}; --background-floating: #{side}; \
                --background-secondary-alt: #{side}; --discol-accent: #{accent};"
            ))
        }
    }
}

#[cfg(windows)]
fn windows_light() -> bool {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    let mut value = 0u32;
    let mut len = 4;
    // SAFETY: cadenas terminadas en NUL, salida DWORD de cuatro bytes.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            windows_sys::w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            windows_sys::w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&mut value as *mut u32).cast(),
            &mut len,
        )
    };
    status == 0 && value != 0
}

#[cfg(not(windows))]
fn windows_light() -> bool {
    false
}

// Dos búferes RGBA durante take_snapshot, uno durante la animación.
fn fits_snapshot(width: u32, height: u32) -> bool {
    width > 0 && height > 0 && u64::from(width) * u64::from(height) <= 1_048_576
}

fn transition(w: &AppWindow, t: &Theme<'_>) {
    if w.get_theme_transition() != 0 {
        w.set_theme_transition(0);
        w.set_theme_snapshot(slint::Image::default());
        return;
    }
    if !w.get_season_awake()
        || !w.window().is_visible()
        || t.get_reduce_motion()
        || !t.get_open_popups()
        || t.get_low_power()
        || t.get_contrast()
    {
        return;
    }
    let size = w.window().size();
    if fits_snapshot(size.width, size.height)
        && let Ok(frame) = w.window().take_snapshot()
    {
        w.set_theme_snapshot(slint::Image::from_rgba8(frame));
        w.set_theme_transition(1);
    } else {
        w.set_old_paper(t.get_surface_2());
        w.set_theme_transition(2);
    }
}

pub(super) fn show(w: &AppWindow, cfg: &Config, defaults: &[Color]) {
    let t = w.global::<Theme>();
    let active = season::active(cfg.appearance.season);
    if t.get_light_slot() != cfg.appearance.light {
        transition(w, &t);
    }
    t.set_appearance_mode(cfg.appearance.mode);
    t.set_light_slot(cfg.appearance.light);
    t.set_season_choice(cfg.appearance.season);
    t.set_active_season(active);
    themes::apply(w, defaults, &cfg.displayed(active));
}

pub(super) fn connect(w: &AppWindow, defaults: Vec<Color>) {
    w.global::<Theme>()
        .set_palette_credits(include_str!("paletas-MIT.txt").into());
    let weak = w.as_weak();
    w.global::<Theme>().on_refresh_appearance(move || {
        let Some(w) = weak.upgrade() else { return };
        let t = w.global::<Theme>();
        let switched = CONFIG.with_borrow_mut(Config::resolve_mode);
        if switched || t.get_active_season() != season::active(t.get_season_choice()) {
            CONFIG.with_borrow(|cfg| {
                show(&w, cfg, &defaults);
                let s = w.global::<Settings>();
                if switched && s.get_shown() && s.get_page() == 11 {
                    s.set_css(cfg.css.as_str().into());
                }
            });
        }
    });
}

pub(crate) fn login_theme(login: &crate::LoginWindow) {
    use slint::winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent};
    let Ok(cfg) = Config::load() else { return };
    let t = login.global::<Theme>();
    let defaults = themes::defaults_for(&t);
    themes::paint(
        &t,
        &defaults,
        &cfg.displayed(season::active(cfg.appearance.season)),
    );
    if cfg.appearance.mode != 2 {
        return;
    }
    let weak = login.as_weak();
    login.window().on_winit_window_event(move |_, event| {
        if let WindowEvent::ThemeChanged(_) = event
            && let Ok(cfg) = Config::load()
            && let Some(login) = weak.upgrade()
        {
            themes::paint(
                &login.global::<Theme>(),
                &defaults,
                &cfg.displayed(season::active(cfg.appearance.season)),
            );
            season::titlebar::palette(login.window(), &login.global::<Theme>());
        }
        EventResult::Propagate
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_memory_is_bounded_before_rendering() {
        assert!(fits_snapshot(1280, 800));
        assert!(fits_snapshot(1024, 1024));
        assert!(!fits_snapshot(0, 400));
        assert!(!fits_snapshot(1920, 1080));
        assert!(!fits_snapshot(u32::MAX, u32::MAX));
    }

    #[test]
    fn legacy_css_stays_put_until_opt_in() {
        let mut cfg = Config::decode(r##"{"discol":1,"css":"--text-normal:#bbaacc;"}"##).unwrap();
        let dark = cfg.css.clone();
        assert!(!cfg.select_slot(true));
        assert_eq!(cfg.appearance.season, 0);
        cfg.appearance.mode = 1;
        assert!(cfg.select_slot(false));
        assert_eq!(cfg.css, themes::normalize(themes::LIGHT).unwrap());
        cfg.css = themes::normalize("--text-normal:#123456;").unwrap();
        let light = cfg.css.clone();
        cfg.appearance.mode = 2;
        assert!(cfg.select_slot(false));
        assert_eq!(cfg.css, dark);
        assert!(cfg.select_slot(true));
        assert_eq!(cfg.css, light);
        cfg.appearance.mode = 0;
        assert!(cfg.select_slot(true));
        assert_eq!(cfg.css, dark);
    }

    #[test]
    fn seasonal_overlay_does_not_write_to_either_slot() {
        i_slint_backend_testing::init_no_event_loop();
        let w = AppWindow::new().unwrap();
        let defaults = themes::original(&w);
        let mut cfg = Config {
            css: themes::normalize("--discol-accent:#bbccdd;").unwrap(),
            ..Default::default()
        };
        for mode in 0..=1 {
            cfg.appearance.mode = mode;
            cfg.select_slot(false);
            let base = cfg.css.clone();
            show(&w, &cfg, &defaults);
            let before = themes::original(&w);
            for active in 1..=3 {
                assert_ne!(themes::normalize(&cfg.displayed(active)).unwrap(), base);
                cfg.appearance.season = active;
                show(&w, &cfg, &defaults);
                assert_ne!(themes::original(&w), before);
                cfg.appearance.season = 0;
                show(&w, &cfg, &defaults);
                assert_eq!(themes::original(&w), before);
                assert_eq!(cfg.displayed(0), base.as_str());
            }
        }
    }
}
