//! Efectos locales de la ventana principal. Sin sondeo de batería ni de calendario.
use crate::{AppWindow, Theme};
use slint::ComponentHandle;
use slint::winit_030::winit::event::{ElementState, Touch, TouchPhase, WindowEvent};
use std::time::Duration;

fn by_month(month: u16) -> i32 {
    match month {
        6..=8 => 3,
        10 => 1,
        12 => 2,
        _ => 0,
    }
}

pub(crate) fn active(choice: i32) -> i32 {
    if choice != 4 {
        return choice;
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::{Foundation::SYSTEMTIME, System::SystemInformation::GetLocalTime};
        let mut local = SYSTEMTIME::default();
        // SAFETY: estructura de salida válida.
        unsafe { GetLocalTime(&mut local) };
        by_month(local.wMonth)
    }
    #[cfg(not(windows))]
    {
        0
    }
}

#[cfg(any(windows, test))]
fn remaining(ac: u8, flags: u8, percent: u8) -> i32 {
    // Se desconoce el estado o no hay batería. Tampoco limitamos al cargar.
    if ac == 0 && flags & 128 == 0 && percent <= 100 {
        i32::from(percent)
    } else {
        -1
    }
}

#[path = "ui/titlebar.rs"]
pub(crate) mod titlebar;

fn first_name(display: &str, user: &str) -> String {
    let name = display.split_whitespace().next().unwrap_or(user.trim());
    let mut chars = name.chars().filter(|c| !c.is_control()).take(40);
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => t!("Usuario").into(),
    }
}

pub(crate) fn first_open(w: &AppWindow, hidden: bool) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static FIRST: AtomicBool = AtomicBool::new(true);
    let theme = w.global::<Theme>();
    if !FIRST.swap(false, Ordering::Relaxed) || hidden || !theme.get_welcome_enabled() {
        return;
    }
    titlebar::greet(w);
    w.set_greeting_open(true);
    let reduced = w.get_reduce_motion() || theme.get_low_power();
    let weak = w.as_weak();
    // Plazo absoluto desde que se muestra la ventana, incluso si la cuenta
    // de dominio tarda en contestar. La salida forma parte de este plazo.
    slint::Timer::single_shot(
        Duration::from_millis(if reduced { 1000 } else { 2700 }),
        move || {
            if let Some(w) = weak.upgrade() {
                dismiss(&w);
            }
        },
    );
    if !theme.get_phrase().trim().is_empty() {
        w.set_greeting(theme.get_phrase());
        return;
    }
    let chosen = theme.get_welcome_name();
    if !chosen.trim().is_empty() {
        w.set_greeting(chosen);
        return;
    }
    let weak = w.as_weak();
    // GetUserNameExW puede bloquearse. No se consulta desde el hilo de UI.
    let result = std::thread::Builder::new()
        .name("bienvenida".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            #[cfg(all(windows, not(feature = "mock")))]
            let name = win::account();
            #[cfg(any(not(windows), feature = "mock"))]
            let name = first_name("", t!("Usuario"));
            let _ = weak.upgrade_in_event_loop(move |w| {
                if w.get_greeting_open() {
                    w.set_greeting(name.into());
                }
            });
        });
    if result.is_err() {
        w.set_greeting(t!("Usuario").into());
    }
}

fn dismiss(w: &AppWindow) {
    if !w.get_greeting_open() {
        return;
    }
    w.set_greeting_open(false);
    w.set_greeting(Default::default());
}

pub(crate) fn input(w: &AppWindow, event: &WindowEvent) -> bool {
    if titlebar::input(w, event) {
        return true;
    }
    match event {
        WindowEvent::Focused(active) => {
            w.set_season_awake(*active && w.window().is_visible() && !w.window().is_minimized());
        }
        WindowEvent::MouseInput {
            state: ElementState::Pressed,
            ..
        }
        | WindowEvent::Touch(Touch {
            phase: TouchPhase::Started,
            ..
        }) if w.get_greeting_open() => {
            // El clic que cierra el saludo no activa el control de debajo.
            // Si Windows aún busca el nombre, el saludo todavía no es visible.
            let visible = w.get_greeting_visible();
            dismiss(w);
            return visible;
        }
        WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
            dismiss(w)
        }
        _ => {}
    }
    false
}

pub(crate) fn hidden(w: &AppWindow) {
    dismiss(w);
    titlebar::hide(w);
    w.set_season_awake(false);
    #[cfg(windows)]
    win::BOUNDARY.with(slint::Timer::stop);
}

pub(crate) fn shown(w: &AppWindow) {
    titlebar::attach(w);
    titlebar::configure(w);
    let handle = crate::system::native_hwnd(w.window());
    #[cfg(windows)]
    {
        if let Some(hwnd) = handle {
            win::listen(hwnd);
        }
        refresh(w);
    }
    w.set_season_awake(crate::system::is_foreground(handle) && !w.window().is_minimized());
}

#[cfg(windows)]
pub(crate) fn refresh(w: &AppWindow) {
    if !w.window().is_visible() {
        return;
    }
    w.global::<Theme>().set_battery_percent(win::battery());
    let system = crate::system::reduce_motion();
    let prefs = w.global::<crate::AppPrefs>();
    prefs.set_system_reduce_motion(system);
    w.set_reduce_motion(system || prefs.get_reduce_motion());
    win::calendar(w);
    w.global::<Theme>().invoke_refresh_appearance();
    titlebar::tick(w);
}

#[cfg(windows)]
mod win {
    use super::*;
    use windows_sys::Win32::{
        Foundation::{FILETIME, HWND, LPARAM, LRESULT, SYSTEMTIME, WPARAM},
        System::{
            Power::{
                GetSystemPowerStatus, RegisterPowerSettingNotification, SYSTEM_POWER_STATUS,
                UnregisterPowerSettingNotification,
            },
            SystemInformation::GetLocalTime,
            SystemServices::GUID_BATTERY_PERCENTAGE_REMAINING,
            Time::{SystemTimeToFileTime, TzSpecificLocalTimeToSystemTime},
        },
        UI::{
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::{
                DEVICE_NOTIFY_WINDOW_HANDLE, WM_MOUSEHWHEEL, WM_MOUSEWHEEL, WM_NCDESTROY,
                WM_POWERBROADCAST, WM_SETTINGCHANGE, WM_TIMECHANGE,
            },
        },
    };

    #[cfg(not(feature = "mock"))]
    pub(super) fn account() -> String {
        use windows_sys::Win32::{
            Security::Authentication::Identity::{GetUserNameExW, NameDisplay},
            System::WindowsProgramming::GetUserNameW,
        };
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        // SAFETY: ambos tamaños son capacidades en unidades UTF-16. El primero
        // devuelve longitud sin terminador, el segundo lo incluye.
        if unsafe { GetUserNameExW(NameDisplay, buf.as_mut_ptr(), &mut len) } {
            let display = String::from_utf16_lossy(&buf[..len as usize]);
            if !display.trim().is_empty() {
                return first_name(&display, "");
            }
        }
        len = buf.len() as u32;
        // SAFETY: el mismo búfer, de nuevo con su capacidad completa.
        if unsafe { GetUserNameW(buf.as_mut_ptr(), &mut len) } != 0 {
            first_name(
                "",
                &String::from_utf16_lossy(&buf[..len.saturating_sub(1) as usize]),
            )
        } else {
            first_name("", "")
        }
    }

    pub(super) fn battery() -> i32 {
        let mut status = SYSTEM_POWER_STATUS::default();
        // SAFETY: estructura de salida válida durante la consulta.
        if unsafe { GetSystemPowerStatus(&mut status) } == 0 {
            return -1;
        }
        remaining(
            status.ACLineStatus,
            status.BatteryFlag,
            status.BatteryLifePercent,
        )
    }

    thread_local! {
        pub(super) static BOUNDARY: slint::Timer = slint::Timer::default();
        // HWND ya suscrito. `GetWindowSubclass` no sirve: la comctl32 de
        // System32 no la exporta por nombre y el exe sin manifiesto no carga.
        static LISTENING: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
    }

    // Un solo aviso al cruzar el próximo límite de temporada.
    pub(super) fn calendar(w: &AppWindow) {
        let mut local = SYSTEMTIME::default();
        // SAFETY: SYSTEMTIME de salida válido.
        unsafe { GetLocalTime(&mut local) };
        let december = local.wMonth == 12;
        w.set_december(december);
        let next = SYSTEMTIME {
            wYear: local.wYear + u16::from(december),
            wMonth: [6, 9, 10, 11, 12]
                .into_iter()
                .find(|&m| m > local.wMonth)
                .unwrap_or(1),
            wDay: 1,
            ..Default::default()
        };
        BOUNDARY.with(|timer| {
            timer.stop();
            if let (Some(now), Some(end)) = (ticks(&local), ticks(&next))
                && end > now
            {
                timer.start(
                    slint::TimerMode::SingleShot,
                    Duration::from_secs((end - now) / 10_000_000 + 1),
                    crate::ui::season_changed,
                );
            }
        });
    }

    fn ticks(local: &SYSTEMTIME) -> Option<u64> {
        let mut utc = SYSTEMTIME::default();
        let mut file = FILETIME::default();
        // SAFETY: zona nula = zona local. Los tres búferes son independientes.
        unsafe {
            if TzSpecificLocalTimeToSystemTime(std::ptr::null(), local, &mut utc) == 0
                || SystemTimeToFileTime(&utc, &mut file) == 0
            {
                return None;
            }
        }
        Some(u64::from(file.dwHighDateTime) << 32 | u64::from(file.dwLowDateTime))
    }

    pub(super) fn listen(handle: isize) {
        if LISTENING.get() == handle {
            return;
        }
        let hwnd = handle as HWND;
        // SAFETY: se instala en nuestro HWND desde su hilo. El único dato
        // asociado es el identificador de notificación, nunca un puntero Rust.
        unsafe {
            let id = RegisterPowerSettingNotification(
                hwnd,
                &GUID_BATTERY_PERCENTAGE_REMAINING,
                DEVICE_NOTIFY_WINDOW_HANDLE,
            );
            if SetWindowSubclass(hwnd, Some(proc), 1, id as usize) != 0 {
                LISTENING.set(handle);
            } else if id != 0 {
                UnregisterPowerSettingNotification(id);
            }
        }
    }

    unsafe extern "system" fn proc(
        hwnd: HWND,
        msg: u32,
        wp: WPARAM,
        lp: LPARAM,
        id: usize,
        data: usize,
    ) -> LRESULT {
        match msg {
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                // El desplazamiento suave puede consumir la rueda antes de season::input.
                titlebar::wheel();
            }
            WM_POWERBROADCAST | WM_TIMECHANGE | WM_SETTINGCHANGE => {
                // No entrar en Slint desde una llamada reentrante de Windows.
                let _ = slint::invoke_from_event_loop(crate::ui::season_changed);
            }
            WM_NCDESTROY => unsafe {
                // SAFETY: última notificación para esta ventana y este registro.
                RemoveWindowSubclass(hwnd, Some(proc), id);
                if LISTENING.get() == hwnd as isize {
                    LISTENING.set(0);
                }
                if data != 0 {
                    UnregisterPowerSettingNotification(data as isize);
                }
            },
            _ => {}
        }
        // SAFETY: se reenvían los cuatro parámetros originales sin modificar.
        unsafe { DefSubclassProc(hwnd, msg, wp, lp) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seasonal_boundaries_and_manual_settings() {
        assert_eq!(
            (1..=12).map(by_month).collect::<Vec<_>>(),
            [0, 0, 0, 0, 0, 3, 3, 3, 0, 1, 0, 2]
        );
        for choice in 0..=3 {
            assert_eq!(active(choice), choice);
        }
    }

    #[test]
    fn uses_first_word_or_local_account() {
        assert_eq!(first_name("  ámbar   azul ", "otra"), "Ámbar");
        assert_eq!(first_name(" ", "cuenta local"), "Cuenta local");
        assert_eq!(first_name("", ""), "Usuario");
        assert_eq!(first_name(&"a".repeat(80), "").len(), 40);
    }

    #[test]
    fn excludes_desktop_mains_and_unknown_charge() {
        for (ac, flags, percent) in [
            (1, 1, 4),
            (0, 128, 0),
            (0, 255, 11),
            (0, 1, 255),
            (255, 1, 1),
        ] {
            assert_eq!(remaining(ac, flags, percent), -1);
        }
        assert_eq!(remaining(0, 2, 15), 15);
    }

    #[test]
    fn threshold_is_live_and_can_be_disabled() {
        i_slint_backend_testing::init_no_event_loop();
        let w = AppWindow::new().unwrap();
        let t = w.global::<Theme>();
        t.set_battery_limit(20);
        for (percent, quiet) in [(-1, false), (0, true), (20, true), (21, false)] {
            t.set_battery_percent(percent);
            assert_eq!(t.get_low_power(), quiet);
        }
        t.set_battery_limit(21);
        assert!(t.get_low_power());
        t.set_battery_limit(0);
        assert!(!t.get_low_power());
    }

    #[test]
    fn snow_only_when_visible_and_allowed() {
        i_slint_backend_testing::init_no_event_loop();
        let w = AppWindow::new().unwrap();
        let t = w.global::<Theme>();
        w.set_season_awake(true);
        assert!(!w.get_snowing());
        w.set_december(true);
        assert!(w.get_snowing());
        t.set_snow_mode(2);
        assert!(!w.get_snowing());
        w.set_december(false);
        t.set_snow_mode(1);
        assert!(w.get_snowing());
        w.set_video_full(true);
        assert!(!w.get_snowing());
        w.set_video_full(false);
        t.set_reduce_motion(true);
        assert!(!w.get_snowing());
        t.set_reduce_motion(false);
        w.set_greeting_open(true);
        w.set_greeting("Prueba".into());
        hidden(&w);
        assert!(!w.get_snowing());
        assert!(!w.get_greeting_open() && w.get_greeting().is_empty());
    }
}
