//! Inicio de sesión en la página oficial de Discord, en su propia ventana.
//! Solo vive mientras dura: al entrar, la app cierra el Job y con él este
//! proceso y los de WebView2. La contraseña la recibe Discord; de aquí solo
//! sale la cabecera de sesión que la página usa contra su API.
use crate::{Result, pipe::Pipe};
use std::{cell::Cell, path::Path, sync::mpsc};
use webview2_com::{
    CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler,
    Microsoft::Web::WebView2::Win32::*, NavigationStartingEventHandler,
    NewWindowRequestedEventHandler, WebResourceRequestedEventHandler, take_pwstr,
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::{GetStockObject, HBRUSH, UpdateWindow, WHITE_BRUSH},
        System::{Com::*, LibraryLoader::GetModuleHandleW},
        UI::{HiDpi::*, Shell::ShellExecuteW, WindowsAndMessaging::*},
    },
    core::{HSTRING, Interface, PWSTR, w},
};

const PAGE: &str = "https://discord.com/login";
/// Primer byte de la respuesta: sesión (u16 de longitud y texto) o sin WebView2.
const TOKEN: u8 = 1;
const NO_BROWSER: u8 = 2;

thread_local! {
    static VIEW: Cell<Option<ICoreWebView2Controller>> = const { Cell::new(None) };
}

/// Solo la página y la API de Discord, con https y sin otro puerto o usuario.
fn is_discord(url: &str) -> bool {
    url.starts_with("https://discord.com/")
}

/// La cabecera de una petición a la API con la sesión ya iniciada.
fn session(url: &str, header: &str) -> bool {
    url.starts_with("https://discord.com/api/")
        && (50..=512).contains(&header.len())
        && header.bytes().all(|b| b.is_ascii_graphic())
        && header.contains('.')
}

fn text(get: impl FnOnce(*mut PWSTR) -> windows::core::Result<()>) -> String {
    let mut value = PWSTR::null();
    match get(&mut value) {
        Ok(()) => take_pwstr(value),
        Err(_) => String::new(),
    }
}

pub fn run(pipe: Pipe, data: &Path) -> Result<()> {
    // SAFETY: llamadas de Win32 y COM en el único hilo de la ventana; los
    // punteros y las cadenas viven durante cada llamada.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let window = window()?;
        match open(window, data, &pipe) {
            Ok(view) => VIEW.set(Some(view)),
            Err(error) => {
                let _ = pipe.send(&[NO_BROWSER]);
                return Err(error);
            }
        }
        fit(window);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if let Some(view) = VIEW.take() {
            let _ = view.Close();
        }
    }
    Ok(())
}

unsafe fn window() -> Result<HWND> {
    // SAFETY: ver `run`. La clase y su procedimiento duran todo el proceso.
    unsafe {
        let module: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: module,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hbrBackground: HBRUSH(GetStockObject(WHITE_BRUSH).0),
            lpszClassName: w!("DisColLogin"),
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return Err(windows::core::Error::from_thread().into());
        }
        let dpi = GetDpiForSystem() as i32;
        let screen = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
        let w = (900 * dpi / 96).min(screen.0 * 9 / 10);
        let h = (740 * dpi / 96).min(screen.1 * 9 / 10);
        let window = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class.lpszClassName,
            w!("Iniciar sesión en discord.com · DisCol"),
            WS_OVERLAPPEDWINDOW,
            (screen.0 - w) / 2,
            (screen.1 - h) / 2,
            w,
            h,
            None,
            None,
            Some(module),
            None,
        )?;
        let _ = ShowWindow(window, SW_SHOWNORMAL);
        let _ = UpdateWindow(window);
        let _ = SetForegroundWindow(window);
        Ok(window)
    }
}

extern "system" fn procedure(window: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_SIZE | WM_MOVE => fit(window),
        WM_SETFOCUS => with_view(|v| {
            // SAFETY: controlador vivo en su hilo.
            let _ = unsafe { v.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC) };
        }),
        // SAFETY: fin del bucle de mensajes de este mismo hilo.
        WM_DESTROY => unsafe { PostQuitMessage(0) },
        // SAFETY: parámetros recibidos de Windows sin cambios.
        _ => return unsafe { DefWindowProcW(window, msg, wp, lp) },
    }
    LRESULT(0)
}

fn with_view(f: impl FnOnce(&ICoreWebView2Controller)) {
    if let Some(view) = VIEW.take() {
        f(&view);
        VIEW.set(Some(view));
    }
}

fn fit(window: HWND) {
    with_view(|view| {
        let mut r = RECT::default();
        // SAFETY: ventana y controlador vivos en su hilo.
        unsafe {
            let _ = GetClientRect(window, &mut r);
            let _ = view.SetBounds(r);
            let _ = view.NotifyParentWindowPositionChanged();
        }
    });
}

unsafe fn open(window: HWND, data: &Path, pipe: &Pipe) -> Result<ICoreWebView2Controller> {
    // SAFETY: ver `run`. Los manejadores son objetos COM con sus propios datos.
    unsafe {
        let (tx, rx) = mpsc::channel();
        let folder = HSTRING::from(data);
        CreateCoreWebView2EnvironmentCompletedHandler::wait_for_async_operation(
            Box::new(move |handler| {
                CreateCoreWebView2EnvironmentWithOptions(None, &folder, None, &handler)
                    .map_err(webview2_com::Error::WindowsError)
            }),
            Box::new(move |result, env| {
                result?;
                let _ = tx.send(env);
                Ok(())
            }),
        )
        .map_err(|_| "no está WebView2")?;
        let env = rx.recv()?.ok_or("sin entorno de WebView2")?;
        let env: ICoreWebView2Environment10 = env.cast()?;
        let options = env.CreateCoreWebView2ControllerOptions()?;
        // Ni cookies ni contraseñas quedan en el disco.
        options.SetIsInPrivateModeEnabled(true)?;

        let (tx, rx) = mpsc::channel();
        CreateCoreWebView2ControllerCompletedHandler::wait_for_async_operation(
            Box::new(move |handler| {
                env.CreateCoreWebView2ControllerWithOptions(window, &options, &handler)
                    .map_err(webview2_com::Error::WindowsError)
            }),
            Box::new(move |result, view| {
                result?;
                let _ = tx.send(view);
                Ok(())
            }),
        )
        .map_err(|_| "no se pudo abrir WebView2")?;
        let view = rx.recv()?.ok_or("sin controlador de WebView2")?;
        let web = view.CoreWebView2()?;

        let settings = web.Settings()?;
        settings.SetIsWebMessageEnabled(false)?;
        settings.SetAreHostObjectsAllowed(false)?;
        settings.SetAreDevToolsEnabled(false)?;
        settings.SetIsStatusBarEnabled(false)?;

        let mut id = 0;
        web.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(|_, args| {
                if let Some(args) = args
                    && !is_discord(&text(|p| args.Uri(p)))
                {
                    args.SetCancel(true)?;
                }
                Ok(())
            })),
            &mut id,
        )?;
        // Los enlaces (ayuda, condiciones) van al navegador de siempre.
        web.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(|_, args| {
                if let Some(args) = args {
                    args.SetHandled(true)?;
                    let url = text(|p| args.Uri(p));
                    if url.starts_with("https://") {
                        let url = HSTRING::from(url);
                        ShellExecuteW(None, w!("open"), &url, None, None, SW_SHOWNORMAL);
                    }
                }
                Ok(())
            })),
            &mut id,
        )?;
        web.AddWebResourceRequestedFilter(
            w!("https://discord.com/api/*"),
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
        )?;
        let pipe = pipe.clone();
        let sent = Cell::new(false);
        web.add_WebResourceRequested(
            &WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args.filter(|_| !sent.get()) else {
                    return Ok(());
                };
                let request = args.Request()?;
                let headers = request.Headers()?;
                let value = text(|p| headers.GetHeader(w!("Authorization"), p));
                if session(&text(|p| request.Uri(p)), &value) {
                    sent.set(true);
                    let mut wire = vec![TOKEN];
                    wire.extend((value.len() as u16).to_le_bytes());
                    wire.extend(value.as_bytes());
                    let _ = pipe.send(&wire);
                    PostQuitMessage(0);
                }
                Ok(())
            })),
            &mut id,
        )?;
        web.Navigate(&HSTRING::from(PAGE))?;
        Ok(view)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_only_takes_the_session_from_discord() {
        let fake = format!("{}.{}.{}", "a".repeat(26), "b".repeat(6), "c".repeat(38));
        assert!(session("https://discord.com/api/v9/users/@me", &fake));
        for url in [
            "https://discord.com/login",
            "http://discord.com/api/v9/users/@me",
            "https://discord.com.evil.test/api/v9/users/@me",
            "https://evil.test/https://discord.com/api/",
        ] {
            assert!(!session(url, &fake), "{url}");
        }
        for value in ["", "undefined", "null", &format!("Bearer {fake}")] {
            assert!(!session("https://discord.com/api/v9/x", value), "{value}");
        }
    }

    #[test]
    fn login_window_stays_on_discord() {
        assert!(is_discord(PAGE));
        assert!(!is_discord("https://discord.com.evil.test/login"));
        assert!(!is_discord("https://discord.com@evil.test/"));
        assert!(!is_discord("http://discord.com/login"));
    }
}
