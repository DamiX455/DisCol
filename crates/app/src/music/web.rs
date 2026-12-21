//! Controlador STA bajo demanda. El vídeo y el audio los sirve el IFrame oficial.
use super::{Command, Sender};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::{cell::Cell, path::Path, sync::mpsc};
use webview2_com::{
    CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler,
    Microsoft::Web::WebView2::Win32::*, NavigationStartingEventHandler,
    NewWindowRequestedEventHandler, WebMessageReceivedEventHandler, take_pwstr,
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::{GetStockObject, HBRUSH, UpdateWindow, WHITE_BRUSH},
        System::{Com::*, LibraryLoader::GetModuleHandleW},
        UI::{Shell::ShellExecuteW, WindowsAndMessaging::*},
    },
    core::{HSTRING, Interface, PWSTR, w},
};

thread_local! {
    static VIEW: Cell<Option<ICoreWebView2Controller>> = const { Cell::new(None) };
}
fn allowed_window(raw: &str) -> bool {
    raw.starts_with("https://")
        && !raw.contains('\\')
        && !raw.chars().any(char::is_control)
        && reqwest::Url::parse(raw).is_ok_and(|u| {
            u.username().is_empty()
                && u.password().is_none()
                && u.port().is_none()
                && u.host_str().is_some_and(|h| {
                    ["youtube.com", "google.com"].iter().any(|&base| {
                        h == base || h.strip_suffix(base).is_some_and(|s| s.ends_with('.'))
                    })
                })
        })
}

#[test]
fn only_google_and_youtube_windows() {
    for h in [
        "youtube.com",
        "music.youtube.com",
        "accounts.google.com",
        "a.support.google.com",
        "google.com",
    ] {
        assert!(allowed_window(&format!("https://{h}/")));
    }
    for url in [
        "http://google.com",
        "https://evilgoogle.com",
        "https://google.com.evil.com",
        "https://youtube.com@evil.com",
    ] {
        assert!(!allowed_window(url));
    }
}

fn text(get: impl FnOnce(*mut PWSTR) -> windows::core::Result<()>) -> String {
    let mut value = PWSTR::null();
    match get(&mut value) {
        Ok(()) => take_pwstr(value),
        Err(_) => String::new(),
    }
}
const PAGE: &str = "https://yutify.example/player.html#";
pub struct Player {
    thread: u32,
    stopped: Arc<AtomicBool>,
    pub serial: usize,
}
impl Player {
    pub fn start(video: String, send: Sender, serial: usize) -> Option<Self> {
        if !dl_music::valid(&video) || video.len() != 11 {
            return None;
        }
        let (tx, rx) = mpsc::channel();
        let stopped = Arc::new(AtomicBool::new(false));
        let closed = stopped.clone();
        std::thread::Builder::new()
            .name("YuTify WebView2".into())
            .spawn(move || {
                // SAFETY: toda la vida del controlador transcurre en este hilo STA.
                unsafe {
                    if CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_err() {
                        return;
                    }
                    let mut msg = MSG::default();
                    let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
                    if tx
                        .send(windows_sys::Win32::System::Threading::GetCurrentThreadId())
                        .is_ok()
                    {
                        let name = if run(&video, send.clone(), serial, &closed).is_err() {
                            "web-error"
                        } else {
                            "web-close"
                        };
                        closed.store(true, Ordering::Release);
                        let _ = send.try_send(Command(
                            name.into(),
                            serial,
                            String::new(),
                            Default::default(),
                        ));
                    }
                    CoUninitialize();
                }
            })
            .ok()?;
        Some(Self {
            thread: rx.recv().ok()?,
            stopped,
            serial,
        })
    }
    pub fn play(&self, on: bool) {
        if self.stopped.load(Ordering::Acquire) {
            return;
        }
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::PostThreadMessageW(
                self.thread,
                WM_APP + 17,
                on as usize,
                0,
            );
        }
    }
}
impl Drop for Player {
    fn drop(&mut self) {
        if self.stopped.swap(true, Ordering::AcqRel) {
            return;
        }
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::PostThreadMessageW(
                self.thread,
                WM_QUIT,
                0,
                0,
            );
        }
    }
}
fn run(video: &str, send: Sender, serial: usize, closed: &AtomicBool) -> Result<()> {
    let data = super::dir()?.join("WebView2");
    let site = data.join("site");
    std::fs::create_dir_all(&site)?;
    std::fs::write(site.join("player.html"), include_str!("player.html"))?;
    unsafe {
        let window = window()?;
        let Ok(view) = open(window, &data, video, send, serial) else {
            let _ = DestroyWindow(window);
            return Err("WebView2".into());
        };
        VIEW.set(Some(view));
        fit(window);
        let mut msg = MSG::default();
        while !closed.load(Ordering::Acquire) && GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            if msg.message == WM_APP + 17 {
                with_view(|v| {
                    if let Ok(web) = v.CoreWebView2() {
                        let _ = web.PostWebMessageAsString(if msg.wParam.0 == 1 {
                            w!("play")
                        } else {
                            w!("pause")
                        });
                    }
                });
            } else {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if let Some(view) = VIEW.take() {
            let _ = view.Close();
        }
        let _ = DestroyWindow(window);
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
            lpszClassName: w!("DisColYuTify"),
            ..Default::default()
        };
        let _ = RegisterClassW(&class);
        let dpi = 96;
        let screen = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
        let w = (560 * dpi / 96).min(screen.0 * 9 / 10);
        let h = (365 * dpi / 96).min(screen.1 * 9 / 10);
        let window = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class.lpszClassName,
            w!("YouTube · YuTify"),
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

unsafe fn open(
    window: HWND,
    data: &Path,
    video: &str,
    send: Sender,
    serial: usize,
) -> Result<ICoreWebView2Controller> {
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
        .map_err(|_| t!("no está WebView2"))?;
        let env = rx.recv()?.ok_or(t!("sin entorno de WebView2"))?;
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
        .map_err(|_| t!("no se pudo abrir WebView2"))?;
        let view = rx.recv()?.ok_or(t!("sin controlador de WebView2"))?;
        let web = view.CoreWebView2()?;
        let mapped: ICoreWebView2_3 = web.cast()?;
        mapped.SetVirtualHostNameToFolderMapping(
            w!("yutify.example"),
            &HSTRING::from(data.join("site").as_path()),
            COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_DENY,
        )?;
        web.Settings()?.SetAreHostObjectsAllowed(false)?;
        let mut id = 0;
        web.add_WebMessageReceived(
            &WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
                if let Some(a) = args
                    && text(|p| a.Source(p)).starts_with(PAGE)
                {
                    let data = text(|p| a.TryGetWebMessageAsString(p));
                    if data.len() < 128 {
                        let _ = send.try_send(Command(
                            "web-state".into(),
                            serial,
                            data,
                            Default::default(),
                        ));
                    }
                }
                Ok(())
            })),
            &mut id,
        )?;
        let mut id = 0;
        web.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(|_, args| {
                if let Some(args) = args
                    && !text(|p| args.Uri(p)).starts_with(PAGE)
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
                    if allowed_window(&url) {
                        let url = HSTRING::from(url);
                        ShellExecuteW(None, w!("open"), &url, None, None, SW_SHOWNORMAL);
                    }
                }
                Ok(())
            })),
            &mut id,
        )?;
        web.Navigate(&HSTRING::from(format!("{PAGE}{video}")))?;
        Ok(view)
    }
}
