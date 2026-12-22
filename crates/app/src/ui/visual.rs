//! Ajustes locales. Solo se guardan el alias y la frase escritos, nunca el nombre de Windows.
use super::{Controller, Duration, ImageKey, Rc, Timer, TimerMode, scaled};
use crate::{Backdrop, Theme};
use slint::{Color, ComponentHandle, Image};
use std::{cell::Cell, fmt::Write, path::PathBuf};

#[path = "accent.rs"]
mod accent;
#[path = "theme_share.rs"]
mod theme_share;

const FONTS: &[&str] = &[
    "Inter",
    "Segoe UI",
    "Bahnschrift",
    "Cascadia Code",
    "Cascadia Mono",
    "JetBrains Mono",
];

fn fonts(c: &Rc<Controller>) {
    let t = c.window.global::<Theme>();
    let mut fonts = slint::fontique_012::shared_collection();
    let list: Vec<slint::SharedString> = FONTS
        .iter()
        .copied()
        .filter(|name| fonts.family_id(name).is_some())
        .map(Into::into)
        .collect();
    drop(fonts);
    if list.contains(&t.get_local_font()) {
        t.set_font_family(t.get_local_font());
    } else {
        t.set_local_font(Default::default());
    }
    t.set_local_fonts(slint::ModelRc::new(slint::VecModel::from(list.clone())));
    let weak = Rc::downgrade(c);
    t.on_pick_local_font(move |index| {
        let Some(c) = weak.upgrade() else { return };
        let Some(name) = list.get(index as usize) else {
            return;
        };
        let t = c.window.global::<Theme>();
        if *name == t.get_local_font() {
            t.set_local_font(Default::default());
            super::names::apply_font(&t);
        } else {
            t.set_local_font(name.clone());
            t.set_font_family(name.clone());
        }
        t.invoke_save_visual();
    });
}

// Conservar los colores de QuickCSS y restaurarlos al apagar cada capa.
// Si cambia el tema mientras tanto, la nueva paleta pasa a ser la base.
#[derive(Default)]
struct Layers {
    colors: Vec<(Color, Color)>,
    accent: Option<Color>,
    ultra: bool,
}
impl Layers {
    fn update(&mut self, c: &Controller) {
        let t = c.window.global::<Theme>();
        let b = c.window.global::<Backdrop>();
        if t.get_ultra() {
            if !self.ultra {
                c.images.borrow_mut().remove_sizes(|_| true);
                super::chat_gif::stop(c);
            }
            if b.get_photo() != 0 || b.get_active() {
                crate::animated_bg::hidden();
            }
        } else if self.ultra {
            b.invoke_wake();
            c.refresh_servers();
            c.refresh_channels();
            c.refresh_messages();
        }
        self.ultra = t.get_ultra();
        let contrast = t.get_contrast();
        let black = Color::from_rgb_u8(0, 0, 0);
        let white = Color::from_rgb_u8(255, 255, 255);
        let fill = if contrast {
            Some(Color::from_rgb_u8(100, 225, 255))
        } else {
            self.accent.filter(|_| t.get_auto_accent())
        };
        let ink = fill.map(|c| if luminance(c) >= 0.179 { black } else { white });
        let mut i = 0;
        macro_rules! layer {
            ($get:ident,$set:ident,$value:expr) => {{
                let now = t.$get();
                if self.colors.len() == i {
                    self.colors.push((now, now));
                }
                let (base, last) = &mut self.colors[i];
                if now != *last {
                    *base = now;
                }
                *last = $value.unwrap_or(*base);
                if *last != now {
                    t.$set(*last);
                }
                i += 1;
            }};
        }
        layer!(get_bg, set_bg, contrast.then_some(black));
        layer!(get_surface, set_surface, contrast.then_some(black));
        layer!(get_surface_2, set_surface_2, contrast.then_some(black));
        layer!(get_surface_3, set_surface_3, contrast.then_some(black));
        layer!(get_card, set_card, contrast.then_some(black));
        layer!(get_text, set_text, contrast.then_some(white));
        layer!(get_text_muted, set_text_muted, contrast.then_some(white));
        layer!(get_text_faint, set_text_faint, contrast.then_some(white));
        layer!(get_divider, set_divider, contrast.then_some(white));
        layer!(get_accent_fill, set_accent_fill, fill);
        let link = fill.map(|mut color| {
            while luminance(color) < 0.30 {
                color = color.mix(&white, 0.85);
            }
            color
        });
        layer!(get_accent, set_accent, link);
        layer!(
            get_accent_hover,
            set_accent_hover,
            link.map(|c| c.brighter(0.15))
        );
        layer!(
            get_accent_fill_hover,
            set_accent_fill_hover,
            fill.map(|c| if ink == Some(black) {
                c.brighter(0.12)
            } else {
                c.darker(0.12)
            })
        );
        layer!(get_accent_fill_pressed, set_accent_fill_pressed, fill);
        layer!(get_on_accent, set_on_accent, ink);
        layer!(
            get_scroll_thumb,
            set_scroll_thumb,
            (t.get_thin_scroll() && !t.get_scrolling() && !contrast).then_some(Color::default())
        );
        debug_assert_eq!(i, self.colors.len());
    }
}

fn layers(c: &Rc<Controller>) {
    let t = c.window.global::<Theme>();
    let weak = Rc::downgrade(c);
    let state = std::cell::RefCell::new(Layers::default());
    t.on_apply_layers(move |sample| {
        let Some(c) = weak.upgrade() else { return };
        let t = c.window.global::<Theme>();
        let mut layers = state.borrow_mut();
        if sample {
            layers.accent = if t.get_auto_accent() && !t.get_ultra() {
                accent::background(c.window.global::<Backdrop>().get_photo())
            } else {
                None
            };
        }
        layers.update(&c);
    });
    let w = c.window.as_weak();
    Timer::single_shot(Duration::ZERO, move || {
        if let Some(w) = w.upgrade() {
            w.global::<Theme>().invoke_apply_layers(false);
        }
    });
    #[cfg(windows)]
    {
        let weak = Rc::downgrade(c);
        t.on_share_theme(move |import| {
            if let Some(c) = weak.upgrade()
                && theme_share::dialog(&c.window, import).is_err()
            {
                c.show_error(t!("No se pudo abrir o guardar el tema de DisCol. Comprueba el archivo y sus permisos."));
            }
        });
    }
}

fn path() -> Option<PathBuf> {
    if crate::prefs::is_volatile() {
        return None;
    }
    Some(
        PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
            .join("DiscordLigero")
            .join("visual.ini"),
    )
}

macro_rules! settings {
    ($($key:ident, $get:ident, $set:ident, $ty:ty, $range:expr;)*) => {
        fn load(t: &Theme<'_>, input: &str) {
            for line in input.lines() {
                let Some((k,v))=line.split_once('=') else {continue};
                let v=v.trim();
                let k=match k.trim() {
                    "yutify_alpha"=>"discolfy_alpha",
                    "yutify_player_alpha"=>"discolfy_player_alpha",
                    key=>key,
                };
                match k {
                    $(stringify!($key) => if let Ok(n) = v.parse::<$ty>() {
                        if ($range).contains(&n) {t.$set(n);}
                    },)*
                    "phrase" => t.set_phrase(alias(v).into()),
                    "font" if FONTS.contains(&v) => t.set_local_font(v.into()),
                    "alias" => t.set_welcome_name(alias(v).into()),
                    _ => {}
                }
            }
        }
        fn encode(t: &Theme<'_>) -> String {
            let mut out=String::with_capacity(512);
            $(let _=writeln!(out,"{}={}",stringify!($key),t.$get());)*
            let _=writeln!(out,"alias={}",alias(t.get_welcome_name().as_str()));
            let _=writeln!(out,"phrase={}",alias(t.get_phrase().as_str()));
            let _=writeln!(out,"font={}",t.get_local_font());
            out
        }
    }
}
settings! {
    glass, get_glass, set_glass, bool, false..=true;
    contrast, get_contrast, set_contrast, bool, false..=true;
    auto_accent, get_auto_accent, set_auto_accent, bool, false..=true;
    ultra, get_ultra, set_ultra, bool, false..=true;
    rings, get_rings, set_rings, bool, false..=true;
    thin_scroll, get_thin_scroll, set_thin_scroll, bool, false..=true;
    slide_server, get_slide_server, set_slide_server, bool, false..=true;
    fade_banner, get_fade_banner, set_fade_banner, bool, false..=true;
    show_clock, get_show_clock, set_show_clock, bool, false..=true;
    show_date, get_show_date, set_show_date, bool, false..=true;
    monitor_top, get_monitor_top, set_monitor_top, bool, false..=true;
    hide_title, get_hide_title, set_hide_title, bool, false..=true;
    static_welcome, get_static_welcome, set_static_welcome, bool, false..=true;
    clock_format, get_clock_format, set_clock_format, i32, 0..=2;
    idle_minutes, get_idle_minutes, set_idle_minutes, i32, 0..=60;
    servers_alpha, get_custom_servers_alpha, set_custom_servers_alpha, i32, -1..=100;
    channels_alpha, get_custom_channels_alpha, set_custom_channels_alpha, i32, -1..=100;
    chat_alpha, get_custom_chat_alpha, set_custom_chat_alpha, i32, -1..=100;
    members_alpha, get_custom_members_alpha, set_custom_members_alpha, i32, -1..=100;
    header_alpha, get_custom_header_alpha, set_custom_header_alpha, i32, -1..=100;
    editor_alpha, get_custom_editor_alpha, set_custom_editor_alpha, i32, -1..=100;
    call_alpha, get_custom_call_alpha, set_custom_call_alpha, i32, -1..=100;
    discolfy_alpha, get_discolfy_alpha, set_discolfy_alpha, i32, 0..=100;
    discolfy_player_alpha, get_discolfy_player_alpha, set_discolfy_player_alpha, i32, 0..=100;
    avatar_shape, get_avatar_shape, set_avatar_shape, i32, 0..=2;
    avatar_round, get_avatar_round, set_avatar_round, i32, 0..=50;
    chat_size, get_chat_size, set_chat_size, i32, 24..=64;
    list_size, get_list_size, set_list_size, i32, 20..=36;
    call_size, get_call_size, set_call_size, i32, 32..=96;
    corners, get_corners, set_corners, i32, -1..=20;
    body_weight, get_body_weight, set_body_weight, i32, 300..=800;
    role_mode, get_role_mode, set_role_mode, i32, 0..=3;
    gray_servers, get_gray_servers, set_gray_servers, bool, false..=true;
    vision, get_vision, set_vision, i32, 0..=3;
    movement, get_movement, set_movement, i32, 0..=2;
    enter_messages, get_enter_messages, set_enter_messages, bool, false..=true;
    switch_channels, get_switch_channels, set_switch_channels, bool, false..=true;
    open_popups, get_open_popups, set_open_popups, bool, false..=true;
    bounce_reactions, get_bounce_reactions, set_bounce_reactions, bool, false..=true;
    smooth_scroll, get_smooth_scroll, set_smooth_scroll, bool, false..=true;
    snow_mode, get_snow_mode, set_snow_mode, i32, 0..=2;
    snow_intensity, get_snow_intensity, set_snow_intensity, i32, 1..=100;
    battery_limit, get_battery_limit, set_battery_limit, i32, 0..=100;
    welcome_enabled, get_welcome_enabled, set_welcome_enabled, bool, false..=true;
}

fn alias(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(48).collect()
}

// Los píxeles grises solo pertenecen al delegado visible. La imagen original
// permanece en la LRU, compartida con el resto de la aplicación.
fn gray(image: Image) -> Image {
    let Some(mut pixels) = image.to_rgba8() else {
        return image;
    };
    for p in pixels.make_mut_slice() {
        let y = ((54 * u32::from(p.r) + 183 * u32::from(p.g) + 19 * u32::from(p.b)) >> 8) as u8;
        p.r = y;
        p.g = y;
        p.b = y;
    }
    Image::from_rgba8(pixels)
}

fn luminance(c: Color) -> f32 {
    let linear = |n: u8| {
        let v = f32::from(n) / 255.;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(c.red()) + 0.7152 * linear(c.green()) + 0.0722 * linear(c.blue())
}

// Peor contraste posible con una foto desconocida, sin leer el fotograma.
fn outline(fg: Color, bg: Color, transparency: i32) -> Color {
    if transparency < 0 {
        return Color::default();
    }
    let l = luminance(fg);
    let a = transparency.clamp(0, 100) as f32 / 100.;
    let min = luminance(bg) * (1. - a);
    let closest = l.clamp(min, min + a);
    if (l.max(closest) + 0.05) / (l.min(closest) + 0.05) >= 4.5 {
        return Color::default();
    }
    let n = if l > 0.179 { 0 } else { 255 };
    Color::from_argb_u8(205, n, n, n)
}

fn role(c: Color, mode: i32) -> Color {
    if !(1..=3).contains(&mode) || c.alpha() == 0 {
        return c;
    }
    let palette = match mode {
        1 => [0x78cfff, 0xffcb58, 0xe1baff, 0xfff3d6],
        2 => [0x6cc4ff, 0xffb448, 0xcbaaff, 0xffedaa],
        _ => [0x56e3c4, 0xff879c, 0x93cfff, 0xffeac5],
    };
    let i = (u32::from(c.red()) * 7 + u32::from(c.green()) * 13 + u32::from(c.blue()) * 23) % 31;
    Color::from_argb_encoded(0xff000000 | palette[(i % 4) as usize])
}

#[derive(Clone, Copy, PartialEq)]
struct Sizes {
    chat: u32,
    list: u32,
    call: u32,
}
impl Sizes {
    fn read(t: &Theme<'_>) -> Self {
        Self {
            chat: t.get_chat_size() as u32,
            list: t.get_list_size() as u32,
            call: t.get_call_size() as u32,
        }
    }
}
thread_local! {
    static SIZES:Cell<Sizes>=const {Cell::new(Sizes{chat:40,list:32,call:64})};
}
pub(super) fn chat() -> u32 {
    SIZES.get().chat
}
pub(super) fn list(base: u32) -> u32 {
    (SIZES.get().list * base + 16) / 32
}
pub(super) fn call(base: u32) -> u32 {
    (SIZES.get().call * base + 32) / 64
}

fn resize(c: &Controller, next: Sizes) {
    let old = SIZES.replace(next);
    if old == next || !c.visible.get() {
        return;
    }
    let scale = c.scale();
    let obsolete = |key: &ImageKey| match key {
        ImageKey::Avatar(.., s) => {
            old.chat != next.chat && u32::from(*s) == scaled(old.chat, scale)
        }
        ImageKey::ListAvatar(.., s) => {
            old.list != next.list && u32::from(*s) == scaled((old.list * 28 + 16) / 32, scale)
        }
        ImageKey::VoiceAvatar(.., s) => {
            (old.list != next.list
                && [
                    old.list,
                    (old.list * 20 + 16) / 32,
                    (old.list * 24 + 16) / 32,
                ]
                .iter()
                .any(|&side| scaled(side, scale) == u32::from(*s)))
                || (old.call != next.call
                    && [old.call, (old.call * 80 + 32) / 64]
                        .iter()
                        .any(|&side| scaled(side, scale) == u32::from(*s)))
        }
        _ => false,
    };
    c.images.borrow_mut().remove_sizes(obsolete);
    if old.chat != next.chat {
        c.refresh_messages();
        let ids: Vec<_> = c.state.borrow().shown.iter().cloned().collect();
        c.request_rows(&ids);
    }
    if old.list != next.list {
        c.refresh_channels();
        super::members::refresh(c);
        c.refresh_people_images();
        c.refresh_pick_images();
        super::social::refresh_images(c);
    }
    if old.call != next.call {
        c.refresh_stage();
        super::call_view::refresh(c);
    }
}

pub(super) fn power_changed(c: &Controller) {
    c.window.global::<Backdrop>().invoke_wake();
    if c.window.global::<Theme>().get_reduce_motion() {
        super::chat_gif::stop(c);
    }
    super::card::animate(c);
    super::refresh_call_colors();
}

pub(super) fn login(t: &Theme<'_>) {
    read(t);
    t.set_reduce_motion(t.get_ultra() || super::settings::reduce_motion());
}

fn read(t: &Theme<'_>) {
    use std::io::Read;
    let mut data = Vec::new();
    if let Some(p) = path()
        && let Ok(f) = std::fs::File::open(p)
        && f.take(8192).read_to_end(&mut data).is_ok()
    {
        load(t, &String::from_utf8_lossy(&data));
    }
}

pub(super) fn connect(c: &Rc<Controller>) {
    let t = c.window.global::<Theme>();
    let weak = Rc::downgrade(c);
    t.on_member_color(move |id, _| {
        let lookup = || {
            let c = weak.upgrade()?;
            let state = c.state.try_borrow().ok()?;
            let row = state.data.iter().find(|row| row.id == id.as_str())?;
            super::members::role_color(&c, row.author_id).map(super::slint_color)
        };
        lookup().unwrap_or_default()
    });
    t.on_grayscale(gray);
    t.on_outline(outline);
    t.on_accessible_role_color(role);
    read(&t);
    fonts(c);
    layers(c);
    SIZES.set(Sizes::read(&t));
    let save = Timer::default();
    let weak = Rc::downgrade(c);
    t.on_save_visual(move || {
        let weak = weak.clone();
        // Slint ya actualizó la vista. Agrupar escritura y descargas durante el arrastre.
        save.start(
            TimerMode::SingleShot,
            Duration::from_millis(160),
            move || {
                let Some(c) = weak.upgrade() else { return };
                let t = c.window.global::<Theme>();
                crate::season::titlebar::configure(&c.window);
                t.invoke_apply_layers(false);
                resize(&c, Sizes::read(&t));
                super::refresh_call_colors();
                if let Some(p) = path()
                    && let Some(dir) = p.parent()
                    && std::fs::create_dir_all(dir)
                        .and_then(|_| std::fs::write(&p, encode(&t)))
                        .is_err()
                {
                    c.show_error(t!("No se pudieron guardar los ajustes visuales."));
                }
            },
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AppWindow;

    #[test]
    fn contrast_accounts_for_both_ends_of_a_photo() {
        let black = Color::from_rgb_u8(0, 0, 0);
        let white = Color::from_rgb_u8(255, 255, 255);
        assert_eq!(outline(white, black, 0).alpha(), 0);
        assert_eq!(outline(black, white, 0).alpha(), 0);
        assert_eq!(outline(white, black, 85).red(), 0);
        assert!(outline(white, black, 85).alpha() > 0);
        assert_eq!(outline(black, white, 100).red(), 255);
        assert_eq!(outline(black, black, 0).alpha(), 205);
    }

    #[test]
    fn discolfy_transparency_defaults_and_round_trip() {
        i_slint_backend_testing::init_no_event_loop();
        let w = AppWindow::new().unwrap();
        let t = w.global::<Theme>();
        let y = w.global::<crate::DiscolFy>();
        let opacity = || (y.get_drawer_bg().alpha(), y.get_player_bg().alpha());
        assert_eq!(opacity(), (0, 204));
        load(&t, "yutify_alpha=0\nyutify_player_alpha=100");
        assert_eq!(opacity(), (255, 0));
        let saved = encode(&t);
        t.set_discolfy_alpha(35);
        t.set_discolfy_player_alpha(42);
        load(&t, &saved);
        load(&t, "discolfy_alpha=-1\ndiscolfy_player_alpha=101");
        assert_eq!(opacity(), (255, 0));
    }

    #[test]
    fn ini_ignores_bad_lines_and_preserves_only_the_alias() {
        i_slint_backend_testing::init_no_event_loop();
        let w = AppWindow::new().unwrap();
        let t = w.global::<Theme>();
        load(
            &t,
            "chat_size=52\nunknown\nchat_size=900\nlist_size=x\nvision=-1\nsmooth_scroll=false\nalias=Cielo=azul\n",
        );
        assert_eq!(t.get_chat_size(), 52);
        assert_eq!(t.get_list_size(), 32);
        assert_eq!(t.get_vision(), 0);
        assert!(!t.get_smooth_scroll());
        let text = encode(&t);
        t.set_chat_size(40);
        load(&t, &text);
        assert_eq!(text, encode(&t));
        assert_eq!(t.get_welcome_name().as_str(), "Cielo=azul");
        assert_eq!(alias("a\n\rb"), "ab");
        assert_eq!(alias(&"é".repeat(60)).chars().count(), 48);
        assert!(!text.contains("battery_percent"));
        load(
            &t,
            "idle_minutes=12\nidle_minutes=61\nclock_format=1\nclock_format=3\nphrase=Hola=sol\nfont=Inter\nfont=C:/ajena.ttf\n",
        );
        assert_eq!(t.get_idle_minutes(), 12);
        assert_eq!(t.get_clock_format(), 1);
        assert_eq!(t.get_phrase().as_str(), "Hola=sol");
        assert_eq!(t.get_local_font().as_str(), "Inter");
        assert!(!encode(&t).contains("ajena"));
    }

    #[test]
    fn movement_curves_have_exact_endpoints_and_bounded_overshoot() {
        i_slint_backend_testing::init_no_event_loop();
        let w = AppWindow::new().unwrap();
        let t = w.global::<Theme>();
        for mode in 0..3 {
            t.set_movement(mode);
            assert_eq!(t.invoke_curve(0.), 0.);
            assert_eq!(t.invoke_curve(1.), 1.);
            let peak = (0..=100)
                .map(|i| t.invoke_curve(i as f32 / 100.))
                .fold(0., f32::max);
            assert!(peak <= 1.081);
            assert_eq!(peak > 1., mode == 2);
        }
    }

    #[test]
    fn palettes_are_distinct_and_reversible() {
        i_slint_backend_testing::init_no_event_loop();
        let w = AppWindow::new().unwrap();
        let t = w.global::<Theme>();
        let original = t.get_voice();
        for mode in 1..=3 {
            t.set_vision(mode);
            let colors = [
                t.get_voice(),
                t.get_warning(),
                t.get_danger(),
                t.get_mention_text(),
            ];
            for (i, c) in colors.iter().enumerate() {
                assert!(!colors[..i].contains(c));
                assert!(luminance(*c) > 0.175);
            }
            assert_ne!(role(original, mode), original);
            assert_eq!(role(Color::default(), mode), Color::default());
        }
        t.set_vision(0);
        assert_eq!(t.get_voice(), original);
        assert_eq!(role(original, 0), original);
    }

    #[test]
    fn grayscale_preserves_alpha_and_leaves_source_untouched() {
        let mut pixels = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(1, 1);
        pixels.make_mut_bytes().copy_from_slice(&[255, 0, 0, 123]);
        let source = Image::from_rgba8(pixels);
        let result = gray(source.clone()).to_rgba8().unwrap();
        assert_eq!(result.as_bytes(), &[53, 53, 53, 123]);
        assert_eq!(source.to_rgba8().unwrap().as_bytes(), &[255, 0, 0, 123]);
    }

    #[test]
    fn avatar_requests_scale_before_rounding_to_cdn_size() {
        let previous = SIZES.replace(Sizes {
            chat: 52,
            list: 24,
            call: 80,
        });
        let req = super::super::avatar_req(1, Some("ab12"), 1.25).unwrap();
        assert_eq!((req.w, req.h), (65, 65));
        assert!(req.url.ends_with("size=128"));
        assert_eq!(list(28), 21);
        assert_eq!(call(36), 45);
        SIZES.set(previous);
    }
}
