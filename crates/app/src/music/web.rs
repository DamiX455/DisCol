//! Web Playback SDK bajo demanda, aislado en un hilo STA y una vista privada.
use super::{Command, Sender};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
};
use webview2_com::{
    CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler,
    Microsoft::Web::WebView2::Win32::*, NavigationStartingEventHandler,
    NewWindowRequestedEventHandler, ProcessFailedEventHandler, WebMessageReceivedEventHandler,
    WebResourceRequestedEventHandler, take_pwstr,
};
use windows::{
    Win32::{
        Foundation::*,
        System::Com::*,
        UI::{Shell::SHCreateMemStream, WindowsAndMessaging::*},
    },
    core::{HSTRING, Interface, PCWSTR, PWSTR, w},
};
use zeroize::Zeroizing;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const PAGE: &str = "https://discolfy.invalid/sdk.html";
const TOKEN: u32 = WM_APP + 17;
type Access = Zeroizing<Vec<u16>>;

fn event(data: &str, serial: usize) -> Option<Command> {
    let (name, value) = match data {
        "token" => ("web-token", ""),
        "eme"
        | "initialization_error"
        | "account_error"
        | "authentication_error"
        | "playback_error"
        | "autoplay_failed"
        | "not_ready" => ("web-error", data),
        _ => {
            let id = data.strip_prefix("ready:")?;
            if id.is_empty()
                || id.len() > 128
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            {
                return None;
            }
            ("web-ready", id)
        }
    };
    Some(Command(name.into(), serial, value.into()))
}

#[test]
fn only_known_sdk_messages() {
    for bad in [
        "ready:",
        "ready:a/b",
        "open",
        "authentication_error:details",
    ] {
        assert!(event(bad, 1).is_none());
    }
    let Command(name, serial, id) = event("ready:abc-123", 4).unwrap();
    assert_eq!(
        (name.as_str(), serial, id.as_str()),
        ("web-ready", 4, "abc-123")
    );
    assert_eq!(event("eme", 7).unwrap().0, "web-error");
    assert_eq!(event("token", 7).unwrap().0, "web-token");
}

fn text(get: impl FnOnce(*mut PWSTR) -> windows::core::Result<()>) -> String {
    let mut value = PWSTR::null();
    match get(&mut value) {
        Ok(()) => take_pwstr(value),
        Err(_) => String::new(),
    }
}

pub struct Player {
    thread: u32,
    stopped: Arc<AtomicBool>,
    access: mpsc::SyncSender<Access>,
    pub serial: usize,
}
impl Player {
    pub fn start(send: Sender, serial: usize) -> Option<Self> {
        let (tx, rx) = mpsc::channel();
        let (access, tokens) = mpsc::sync_channel(1);
        let stopped = Arc::new(AtomicBool::new(false));
        let closed = stopped.clone();
        std::thread::Builder::new()
            .name("DiscolFy WebView2".into())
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
                        let name = if run(send.clone(), serial, &closed, tokens).is_err() {
                            "web-error"
                        } else {
                            "web-close"
                        };
                        if !closed.swap(true, Ordering::AcqRel) {
                            let _ = send.blocking_send(Command(name.into(), serial, String::new()));
                        }
                    }
                    CoUninitialize();
                }
            })
            .ok()?;
        Some(Self {
            thread: rx.recv().ok()?,
            stopped,
            access,
            serial,
        })
    }

    pub fn token(&self, token: &str) -> bool {
        if self.stopped.load(Ordering::Acquire) || token.is_empty() || token.contains('\0') {
            return false;
        }
        let value = Zeroizing::new(token.encode_utf16().chain([0]).collect());
        // El mensaje solo despierta el hilo. El token viaja por el canal privado.
        self.access.try_send(value).is_ok()
            && unsafe { PostThreadMessageW(self.thread, TOKEN, WPARAM(0), LPARAM(0)).is_ok() }
    }
}
impl Drop for Player {
    fn drop(&mut self) {
        if !self.stopped.swap(true, Ordering::AcqRel) {
            // SAFETY: la cola se creó antes de enviar el identificador.
            unsafe {
                let _ = PostThreadMessageW(self.thread, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
    }
}

fn run(
    send: Sender,
    serial: usize,
    closed: &AtomicBool,
    tokens: mpsc::Receiver<Access>,
) -> Result<()> {
    let data = super::dir()?.join("WebView2-SDK");
    std::fs::create_dir_all(&data)?;
    // SAFETY: ventana oculta sin WS_VISIBLE, creada y destruida en este mismo hilo.
    unsafe {
        let window = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("STATIC"),
            w!("DiscolFy"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            None,
            None,
        )?;
        let result = (|| -> Result<()> {
            let view = open(window, &data, send, serial)?;
            let result = pump(&view, window, closed, tokens);
            let _ = view.Close();
            result
        })();
        let _ = DestroyWindow(window);
        result
    }
}

unsafe fn pump(
    view: &ICoreWebView2Controller,
    window: HWND,
    closed: &AtomicBool,
    tokens: mpsc::Receiver<Access>,
) -> Result<()> {
    // SAFETY: cada búfer UTF-16 permanece vivo hasta que WebView2 copia su contenido.
    unsafe {
        let web = view.CoreWebView2()?;
        let mut msg = MSG::default();
        while !closed.load(Ordering::Acquire) {
            match GetMessageW(&mut msg, None, 0, 0).0 {
                -1 => return Err("WebView2".into()),
                0 if msg.wParam.0 != 0 => return Err("SDK".into()),
                0 => break,
                _ => {}
            }
            if msg.hwnd == window && msg.message == WM_TIMER && msg.wParam.0 == 1 {
                return Err("SDK".into());
            }
            if msg.hwnd.0.is_null() && msg.message == TOKEN {
                if let Ok(token) = tokens.try_recv() {
                    if text(|p| web.Source(p)) != PAGE {
                        return Err(t!("Origen incorrecto").into());
                    }
                    web.PostWebMessageAsString(PCWSTR(token.as_ptr()))?;
                }
            } else {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        Ok(())
    }
}

unsafe fn open(
    window: HWND,
    data: &Path,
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

        let resources = env.clone();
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

        view.SetIsVisible(false)?;
        let settings = web.Settings()?;
        settings.SetAreHostObjectsAllowed(false)?;
        settings.SetAreDevToolsEnabled(false)?;
        settings.SetAreDefaultScriptDialogsEnabled(false)?;
        settings.SetIsBuiltInErrorPageEnabled(false)?;
        let mut id = 0;
        // Un documento integrado e inmutable, sin archivos locales ni servidor HTTP.
        let page = HSTRING::from(PAGE);
        web.AddWebResourceRequestedFilter(&page, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT)?;
        web.add_WebResourceRequested(
            &WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
                if let Some(args) = args {
                    let request = args.Request()?;
                    if text(|p| request.Uri(p)) == PAGE {
                        let stream = SHCreateMemStream(Some(include_bytes!("sdk.html")))
                            .ok_or_else(|| windows::core::Error::from(E_OUTOFMEMORY))?;
                        let response = resources.CreateWebResourceResponse(
                            &stream,
                            200,
                            w!("OK"),
                            w!("Content-Type: text/html; charset=utf-8\r\nCache-Control: no-store"),
                        )?;
                        args.SetResponse(&response)?;
                    }
                }
                Ok(())
            })),
            &mut id,
        )?;
        web.add_WebMessageReceived(
            &WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
                if let Some(a) = args
                    && text(|p| a.Source(p)) == PAGE
                    && let Some(command) = event(&text(|p| a.TryGetWebMessageAsString(p)), serial)
                {
                    let failed = command.0 == "web-error";
                    if command.0 == "web-ready" {
                        let _ = KillTimer(Some(window), 1);
                    }
                    if send.try_send(command).is_err() || failed {
                        PostQuitMessage(1);
                    }
                }
                Ok(())
            })),
            &mut id,
        )?;
        web.add_ProcessFailed(
            &ProcessFailedEventHandler::create(Box::new(|_, _| {
                PostQuitMessage(1);
                Ok(())
            })),
            &mut id,
        )?;
        web.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(|_, args| {
                if let Some(args) = args
                    && text(|p| args.Uri(p)) != PAGE
                {
                    args.SetCancel(true)?;
                }
                Ok(())
            })),
            &mut id,
        )?;
        web.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(|_, args| {
                if let Some(args) = args {
                    args.SetHandled(true)?;
                }
                Ok(())
            })),
            &mut id,
        )?;
        // Si la página o el SDK no responden, liberar la vista y volver a Connect.
        if SetTimer(Some(window), 1, 30_000, None) == 0 {
            return Err("WebView2".into());
        }
        web.Navigate(&page)?;
        Ok(view)
    }
}
