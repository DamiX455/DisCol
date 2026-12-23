//! Reloj local y reposo de la ventana principal.
use super::{AppWindow, ComponentHandle, Duration, Theme, WindowEvent};
use slint::{Timer, TimerMode};

thread_local! {
    static MINUTE: Timer = Timer::default();
    static IDLE: Timer = Timer::default();
    static SCROLL: Timer = Timer::default();
    static WINDOW: std::cell::RefCell<Option<slint::Weak<AppWindow>>> = const { std::cell::RefCell::new(None) };
    static CURSOR: std::cell::Cell<(f32, f32)> = const { std::cell::Cell::new((-1., -1.)) };
}

// Windows 11 admite los colores de la barra nativa por ventana. Versiones
// anteriores pueden ignorar estos atributos y conservar la barra del sistema.
#[cfg(windows)]
pub(crate) fn palette(window: &slint::Window, theme: &Theme<'_>) {
    use windows_sys::Win32::Graphics::Dwm::{
        DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DwmSetWindowAttribute,
    };
    let Some(hwnd) = crate::system::native_hwnd(window) else {
        return;
    };
    for (attribute, color) in [
        (DWMWA_CAPTION_COLOR, theme.get_bg()),
        (DWMWA_TEXT_COLOR, theme.get_text()),
    ] {
        let value = u32::from_le_bytes([color.red(), color.green(), color.blue(), 0]);
        // SAFETY: HWND propio y COLORREF válido durante la llamada síncrona.
        unsafe {
            DwmSetWindowAttribute(hwnd as _, attribute as u32, (&raw const value).cast(), 4);
        }
    }
}

#[cfg(not(windows))]
pub(crate) fn palette(_: &slint::Window, _: &Theme<'_>) {}

pub(super) fn attach(w: &AppWindow) {
    palette(w.window(), &w.global::<Theme>());
    WINDOW.with_borrow_mut(|slot| *slot = Some(w.as_weak()));
    let weak = w.as_weak();
    w.global::<Theme>().on_sync_clock(move || {
        if let Some(w) = weak.upgrade() {
            tick(&w)
        }
    });
}

#[cfg(windows)]
pub(super) fn wheel() {
    let _ = slint::invoke_from_event_loop(|| {
        let Some(w) = WINDOW.with_borrow(|slot| slot.as_ref().and_then(|weak| weak.upgrade()))
        else {
            return;
        };
        let t = w.global::<Theme>();
        if t.get_idle_minutes() > 0 {
            if t.get_idle_clock() {
                configure(&w);
            } else {
                IDLE.with(Timer::restart);
            }
        }
        let side = w.global::<crate::Sidebar>();
        let (x, y) = CURSOR.get();
        let over = t.get_fade_banner()
            && side.get_has_banner()
            && x >= 72.
            && x < 72. + side.get_channels_width()
            && y > 120.
            && !w.global::<crate::Settings>().get_shown();
        if !over && !t.get_thin_scroll() {
            return;
        }
        if over {
            t.set_banner_opacity(0.32);
        }
        if !t.get_scrolling() {
            t.set_scrolling(true);
            t.invoke_apply_layers(false);
        }
        SCROLL.with(|timer| {
            if timer.running() {
                timer.restart();
                return;
            }
            let weak = w.as_weak();
            timer.start(
                TimerMode::SingleShot,
                Duration::from_millis(650),
                move || {
                    if let Some(w) = weak.upgrade() {
                        let t = w.global::<Theme>();
                        t.set_scrolling(false);
                        t.set_banner_opacity(1.);
                        t.invoke_apply_layers(false);
                    }
                },
            );
        });
    });
}

pub(crate) fn clock(hour: u16, minute: u16, mode: i32) -> String {
    if mode == 0 {
        return format!("{hour:02}:{minute:02}");
    }
    let suffix = if mode != 1 {
        ""
    } else if hour < 12 {
        " AM"
    } else {
        " PM"
    };
    format!("{}:{minute:02}{suffix}", (hour + 11) % 12 + 1)
}

fn date(day: u16, weekday: u16, month: u16) -> String {
    let d = [
        t!("Dom"),
        t!("Lun"),
        t!("Mar"),
        t!("Mié"),
        t!("Jue"),
        t!("Vie"),
        t!("Sáb"),
    ][weekday as usize];
    let m = [
        "",
        t!("ene"),
        t!("feb"),
        t!("mar"),
        t!("abr"),
        t!("may"),
        t!("jun"),
        t!("jul"),
        t!("ago"),
        t!("sep"),
        t!("oct"),
        t!("nov"),
        t!("dic"),
    ][month as usize];
    format!("{d} {day} {m}")
}

pub(crate) fn greeting(hour: u16) -> &'static str {
    match hour {
        5..=11 => t!("Buenos días"),
        12..=18 => t!("Buenas tardes"),
        _ => t!("Buenas noches"),
    }
}

#[cfg(windows)]
fn now() -> windows_sys::Win32::Foundation::SYSTEMTIME {
    let mut local = Default::default();
    // SAFETY: la API rellena una estructura local válida.
    unsafe { windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut local) };
    local
}

pub(super) fn greet(w: &AppWindow) {
    #[cfg(windows)]
    w.global::<Theme>()
        .set_greeting_text(greeting(now().wHour).into());
}

pub(super) fn tick(w: &AppWindow) {
    MINUTE.with(Timer::stop);
    #[cfg(windows)]
    {
        let t = w.global::<Theme>();
        if !w.window().is_visible()
            || (!t.get_idle_clock()
                && (!w.global::<crate::Settings>().get_frameless()
                    || (!t.get_show_clock() && !t.get_show_date())))
        {
            return;
        }
        let n = now();
        t.set_clock_text(clock(n.wHour, n.wMinute, t.get_clock_format()).into());
        t.set_date_text(date(n.wDay, n.wDayOfWeek, n.wMonth).into());
        let delay = 60000 - u64::from(n.wSecond) * 1000 - u64::from(n.wMilliseconds);
        let weak = w.as_weak();
        MINUTE.with(|timer| {
            timer.start(
                TimerMode::SingleShot,
                Duration::from_millis(delay),
                move || {
                    if let Some(w) = weak.upgrade() {
                        tick(&w)
                    }
                },
            )
        });
    }
}

fn arm(w: &AppWindow) {
    let t = w.global::<Theme>();
    let minutes = t.get_idle_minutes();
    if minutes == 0 || !w.window().is_visible() {
        return;
    }
    let weak = w.as_weak();
    IDLE.with(|timer| {
        timer.start(
            TimerMode::SingleShot,
            Duration::from_secs(minutes as u64 * 60),
            move || {
                if let Some(w) = weak.upgrade()
                    && w.window().is_visible()
                    && !w.window().is_minimized()
                {
                    w.global::<Theme>().set_idle_clock(true);
                    tick(&w);
                }
            },
        )
    });
}

pub(crate) fn configure(w: &AppWindow) {
    IDLE.with(Timer::stop);
    w.global::<Theme>().set_idle_clock(false);
    tick(w);
    arm(w);
}

pub(super) fn hide(w: &AppWindow) {
    WINDOW.with_borrow_mut(|slot| *slot = None);
    IDLE.with(Timer::stop);
    MINUTE.with(Timer::stop);
    w.global::<crate::SystemUi>().set_controls(false);
    let t = w.global::<Theme>();
    t.set_idle_clock(false);
    t.set_title_near(false);
}

pub(super) fn input(w: &AppWindow, event: &WindowEvent) -> bool {
    let t = w.global::<Theme>();
    // Congelar el origen al pulsar. Mover el ratón no desvía una entrada en curso.
    let scale = w.window().scale_factor();
    let origin = match event {
        WindowEvent::MouseInput {
            state: super::ElementState::Pressed,
            ..
        } => Some(CURSOR.get()),
        WindowEvent::Touch(touch) if touch.phase == super::TouchPhase::Started => Some((
            touch.location.x as f32 / scale,
            touch.location.y as f32 / scale,
        )),
        WindowEvent::KeyboardInput { event, .. } if event.state == super::ElementState::Pressed => {
            let size = w.window().size();
            Some((
                size.width as f32 / (2. * scale),
                size.height as f32 / (2. * scale),
            ))
        }
        _ => None,
    };
    if let Some((x, y)) = origin {
        t.set_origin_x(x);
        t.set_origin_y(y);
    }
    match event {
        WindowEvent::CursorMoved { position, .. } => {
            CURSOR.set((position.x as f32 / scale, position.y as f32 / scale));
            if t.get_hide_title() {
                let near =
                    position.y / f64::from(scale) <= if t.get_title_near() { 38. } else { 7. };
                if near != t.get_title_near() {
                    t.set_title_near(near)
                }
            }
        }
        WindowEvent::CursorLeft { .. } => {
            CURSOR.set((-1., -1.));
            t.set_title_near(false);
            return false;
        }
        WindowEvent::MouseWheel { .. }
        | WindowEvent::MouseInput { .. }
        | WindowEvent::KeyboardInput { .. }
        | WindowEvent::Touch(_) => {}
        _ => return false,
    }
    if t.get_idle_minutes() == 0 {
        return false;
    }
    if t.get_idle_clock() {
        let visible = w.get_idle_visible();
        configure(w);
        return visible && !matches!(event, WindowEvent::CursorMoved { .. });
    }
    IDLE.with(|timer| {
        if timer.running() {
            timer.restart()
        } else {
            arm(w)
        }
    });
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn civil_time() {
        assert_eq!(clock(0, 3, 0), "00:03");
        assert_eq!(clock(0, 3, 1), "12:03 AM");
        assert_eq!(clock(12, 0, 1), "12:00 PM");
        assert_eq!(clock(23, 59, 2), "11:59");
        assert_eq!(date(21, 0, 12), "Dom 21 dic");
        assert_eq!(date(1, 3, 1), "Mié 1 ene");
    }
    #[test]
    fn day_parts() {
        for (h, s) in [
            (4, t!("Buenas noches")),
            (5, t!("Buenos días")),
            (11, t!("Buenos días")),
            (12, t!("Buenas tardes")),
            (18, t!("Buenas tardes")),
            (19, t!("Buenas noches")),
        ] {
            assert_eq!(greeting(h), s)
        }
    }
}
