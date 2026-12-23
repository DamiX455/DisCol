//! La página oficial de YouTube Music en un hilo STA propio, bajo demanda.
//!
//! No se cambia la página, no se quitan anuncios y no se extrae audio: solo
//! se lee qué suena y se pulsan sus propios controles. La ventana pertenece
//! a la de DisCol y sigue el hueco que le deja el cajón.
use super::{Command, Sender};
use std::{
    cell::Cell,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
};
use webview2_com::{
    CoreWebView2EnvironmentOptions, CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, ExecuteScriptCompletedHandler,
    Microsoft::Web::WebView2::Win32::*, NavigationStartingEventHandler,
    NewWindowRequestedEventHandler, PermissionRequestedEventHandler, ProcessFailedEventHandler,
    TrySuspendCompletedHandler, take_pwstr,
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::ClientToScreen,
        System::Com::*,
        UI::{Accessibility::*, WindowsAndMessaging::*},
    },
    core::{HSTRING, Interface, PWSTR, w},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
pub const HOME: &str = "https://music.youtube.com/";
const WAKE: u32 = WM_APP + 17;

/// Estado del reproductor, en JSON. Solo lectura.
const READ: &str = include_str!("leer.js");

#[derive(Debug, Clone, PartialEq)]
pub enum Do {
    /// Hueco en píxeles físicos dentro de la ventana; `None` la esconde.
    Area(Option<[i32; 4]>),
    Go(String),
    Toggle,
    Play,
    Pause,
    Next,
    Previous,
    Seek(u64),
    Volume(u8),
    /// Cada cuánto se mira el reproductor.
    Every(u32),
    Suspend,
    /// La ventana de DisCol a la que sigue; 0 mientras no hay ninguna.
    Owner(isize),
}
impl Do {
    /// ¿Hay que reanudar la página suspendida para cumplirla?
    pub fn wakes(&self) -> bool {
        !matches!(
            self,
            Do::Every(_) | Do::Suspend | Do::Area(None) | Do::Owner(_)
        )
    }
    /// Cada orden usa los controles de la propia página. En un anuncio no se
    /// salta ni se adelanta nada.
    fn script(&self) -> Option<String> {
        const V: &str = "const v=document.querySelector('video'),p=document.querySelector('#movie_player'),\
ad=p&&p.classList.contains('ad-showing');";
        let click = |c: &str| {
            format!(
                "if(!ad){{const b=document.querySelector('ytmusic-player-bar {c}');b&&b.click()}}"
            )
        };
        let body = match self {
            Do::Toggle => "if(v)v.paused?v.play():v.pause()".into(),
            Do::Play => "if(v)v.play()".into(),
            Do::Pause => "if(v)v.pause()".into(),
            Do::Next => click(".next-button"),
            Do::Previous => click(".previous-button"),
            Do::Seek(ms) => format!("if(!ad&&p)p.seekTo({},true)", *ms as f64 / 1000.),
            Do::Volume(n) => format!("if(p)p.setVolume({})", n.min(&100)),
            _ => return None,
        };
        Some(format!("(()=>{{{V}{body}}})()"))
    }
}

/// Dónde puede estar la vista: YouTube y el inicio de sesión de Google, que
/// pasa por el dominio de cada país (`accounts.google.com.co`).
fn allowed(raw: &str) -> bool {
    raw.starts_with("https://")
        && !raw.contains('\\')
        && !raw.chars().any(char::is_control)
        && reqwest::Url::parse(raw).is_ok_and(|u| {
            u.username().is_empty()
                && u.password().is_none()
                && u.port().is_none()
                && u.host_str().is_some_and(|h| {
                    let under = |base: &str| {
                        h == base || h.strip_suffix(base).is_some_and(|s| s.ends_with('.'))
                    };
                    let country = h.strip_prefix("accounts.google.").is_some_and(|s| {
                        let s = s
                            .strip_prefix("com.")
                            .or(s.strip_prefix("co."))
                            .unwrap_or(s);
                        s.len() == 2 && s.bytes().all(|b| b.is_ascii_lowercase())
                    });
                    under("youtube.com") || under("google.com") || country
                })
        })
}

/// Un enlace a otra web sale al navegador, y solo si lo pulsó el usuario: la
/// página no abre nada por su cuenta.
fn outside(url: &str, clicked: bool) -> bool {
    clicked && url.starts_with("https://") && !allowed(url)
}

fn text(get: impl FnOnce(*mut PWSTR) -> windows::core::Result<()>) -> String {
    let mut value = PWSTR::null();
    match get(&mut value) {
        Ok(()) => take_pwstr(value),
        Err(_) => String::new(),
    }
}

/// El motor web de Windows está instalado.
pub fn installed() -> bool {
    // SAFETY: solo pide la versión instalada; la cadena se libera en `text`.
    !text(|p| unsafe { GetAvailableCoreWebView2BrowserVersionString(None, p) }).is_empty()
}

pub struct Player {
    thread: u32,
    stopped: Arc<AtomicBool>,
    orders: mpsc::Sender<Do>,
    pub serial: usize,
}
impl Player {
    pub fn start(send: Sender, serial: usize, owner: isize, url: String) -> Option<Self> {
        let (tx, rx) = mpsc::channel();
        let (orders, inbox) = mpsc::channel();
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
                        let owner = HWND(owner as *mut _);
                        let failed = run(&send, serial, owner, &url, &closed, &inbox).is_err();
                        if !closed.swap(true, Ordering::AcqRel) {
                            let name = if failed { "web-error" } else { "web-close" };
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
            orders,
            serial,
        })
    }

    pub fn send(&self, order: Do) {
        if !self.stopped.load(Ordering::Acquire) && self.orders.send(order).is_ok() {
            // SAFETY: la cola se creó antes de enviar el identificador.
            unsafe {
                let _ = PostThreadMessageW(self.thread, WAKE, WPARAM(0), LPARAM(0));
            }
        }
    }
}
impl Drop for Player {
    fn drop(&mut self) {
        if !self.stopped.swap(true, Ordering::AcqRel) {
            // SAFETY: como en `send`.
            unsafe {
                let _ = PostThreadMessageW(self.thread, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
    }
}

/// Lo que necesita el aviso de Windows de que DisCol se movió.
#[derive(Clone, Copy)]
struct Place {
    owner: HWND,
    window: HWND,
    area: Option<[i32; 4]>,
}
thread_local! {
    static PLACE: Cell<Option<Place>> = const { Cell::new(None) };
}

/// Pone la ventana sobre su hueco, o la esconde con la de DisCol.
fn fit() {
    let Some(p) = PLACE.get() else { return };
    // SAFETY: las dos ventanas viven mientras `PLACE` tiene valor.
    unsafe {
        let shown = p
            .area
            .filter(|_| IsWindowVisible(p.owner).as_bool() && !IsIconic(p.owner).as_bool());
        let Some([x, y, w, h]) = shown else {
            let _ = ShowWindow(p.window, SW_HIDE);
            return;
        };
        let mut at = POINT { x, y };
        let _ = ClientToScreen(p.owner, &mut at);
        let _ = SetWindowPos(
            p.window,
            None,
            at.x,
            at.y,
            w,
            h,
            SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
        );
    }
}

/// Al ir a la bandeja la ventana de DisCol se destruye y al volver es otra.
fn follow(owner: HWND) {
    let Some(mut p) = PLACE.get() else { return };
    p.owner = owner;
    PLACE.set(Some(p));
    // SAFETY: `p.window` es de este hilo; la dueña es de este proceso o nula.
    unsafe {
        SetWindowLongPtrW(p.window, GWLP_HWNDPARENT, owner.0 as isize);
        // Cambiar de dueña no la pone encima de ella.
        let _ = SetWindowPos(
            p.window,
            Some(HWND_TOP),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );
    }
    fit();
}

unsafe extern "system" fn moved(
    _: HWINEVENTHOOK,
    _: u32,
    hwnd: HWND,
    object: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    if object == OBJID_WINDOW.0 && PLACE.get().is_some_and(|p| p.owner == hwnd) {
        fit();
    }
}

unsafe fn run(
    send: &Sender,
    serial: usize,
    owner: HWND,
    url: &str,
    closed: &AtomicBool,
    inbox: &mpsc::Receiver<Do>,
) -> Result<()> {
    let data = super::dir()?.join("WebView2");
    std::fs::create_dir_all(&data)?;
    // SAFETY: la ventana y el controlador se crean y destruyen en este hilo.
    unsafe {
        let window = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("STATIC"),
            w!("YouTube Music · DisCol"),
            WS_POPUP | WS_CLIPCHILDREN,
            0,
            0,
            460,
            640,
            Some(owner),
            None,
            None,
            None,
        )?;
        PLACE.set(Some(Place {
            owner,
            window,
            area: None,
        }));
        // Solo avisos de este mismo proceso y, si se sabe, del hilo de la ventana
        // principal. Con un 0 en los dos llegarían los de todo Windows.
        let hook = SetWinEventHook(
            EVENT_OBJECT_SHOW,
            EVENT_OBJECT_LOCATIONCHANGE,
            None,
            Some(moved),
            std::process::id(),
            GetWindowThreadProcessId(owner, None),
            WINEVENT_OUTOFCONTEXT,
        );
        let result = (|| -> Result<()> {
            let view = open(window, &data, url)?;
            crate::system::round_window(window.0 as isize, slint::Color::from_rgb_u8(3, 3, 3));
            let result = pump(&view, window, send, serial, closed, inbox);
            let _ = view.Close();
            result
        })();
        PLACE.set(None);
        if !hook.is_invalid() {
            let _ = UnhookWinEvent(hook);
        }
        let _ = DestroyWindow(window);
        result
    }
}

unsafe fn pump(
    view: &ICoreWebView2Controller,
    window: HWND,
    send: &Sender,
    serial: usize,
    closed: &AtomicBool,
    inbox: &mpsc::Receiver<Do>,
) -> Result<()> {
    // SAFETY: todas las llamadas COM salen de este hilo STA.
    unsafe {
        let web = view.CoreWebView2()?;
        let mut suspended = false;
        let mut every = 1000;
        SetTimer(Some(window), 1, every, None);
        // Abrir el motor vacía la cola del hilo: los avisos que llegaron mientras tanto
        // se perdieron, pero sus órdenes siguen en el buzón.
        let thread = windows_sys::Win32::System::Threading::GetCurrentThreadId();
        let _ = PostThreadMessageW(thread, WAKE, WPARAM(0), LPARAM(0));
        let mut msg = MSG::default();
        while !closed.load(Ordering::Acquire) {
            match GetMessageW(&mut msg, None, 0, 0).0 {
                -1 => return Err("WebView2".into()),
                0 if msg.wParam.0 != 0 => return Err("WebView2".into()),
                0 => break,
                _ => {}
            }
            if msg.hwnd == window && msg.message == WM_TIMER && msg.wParam.0 == 1 {
                if !suspended {
                    read(&web, send.clone(), serial)?;
                }
                continue;
            }
            if !(msg.hwnd.0.is_null() && msg.message == WAKE) {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
                continue;
            }
            while let Ok(order) = inbox.try_recv() {
                if suspended && order.wakes() {
                    let _ = web.cast::<ICoreWebView2_3>()?.Resume();
                    suspended = false;
                    SetTimer(Some(window), 1, every, None);
                }
                match order {
                    Do::Area(area) => place(view, &web, area)?,
                    Do::Go(url) if allowed(&url) => web.Navigate(&HSTRING::from(url))?,
                    Do::Go(_) => {}
                    Do::Every(ms) => {
                        every = ms.clamp(250, 10_000);
                        if !suspended {
                            SetTimer(Some(window), 1, every, None);
                        }
                    }
                    Do::Suspend if !suspended => {
                        // Solo se puede suspender lo que no se ve.
                        view.SetIsVisible(false)?;
                        suspended = web
                            .cast::<ICoreWebView2_3>()?
                            .TrySuspend(&TrySuspendCompletedHandler::create(Box::new(
                                |_, _| Ok(()),
                            )))
                            .is_ok();
                        if suspended {
                            let _ = KillTimer(Some(window), 1);
                        }
                    }
                    Do::Suspend => {}
                    Do::Owner(owner) => follow(HWND(owner as *mut _)),
                    other => {
                        if let Some(js) = other.script() {
                            web.ExecuteScript(&HSTRING::from(js), None)?;
                        }
                        // Que el botón responda sin esperar a la vuelta siguiente.
                        read(&web, send.clone(), serial)?;
                    }
                }
            }
        }
        Ok(())
    }
}

unsafe fn place(
    view: &ICoreWebView2Controller,
    web: &ICoreWebView2,
    area: Option<[i32; 4]>,
) -> Result<()> {
    let Some(mut p) = PLACE.get() else {
        return Ok(());
    };
    p.area = area.filter(|a| a[2] > 40 && a[3] > 40);
    PLACE.set(Some(p));
    // SAFETY: ver `pump`.
    unsafe {
        if let Some([_, _, w, h]) = p.area {
            view.SetBounds(RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            })?;
        }
        fit();
        view.SetIsVisible(p.area.is_some())?;
        let _ = view.NotifyParentWindowPositionChanged();
        if let Ok(web) = web.cast::<ICoreWebView2_19>() {
            let _ = web.SetMemoryUsageTargetLevel(if p.area.is_some() {
                COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
            } else {
                COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW
            });
        }
    }
    Ok(())
}

unsafe fn read(web: &ICoreWebView2, send: Sender, serial: usize) -> Result<()> {
    // SAFETY: ver `pump`. La dirección se mira antes de ejecutar nada.
    unsafe {
        if !text(|p| web.Source(p)).starts_with(HOME) {
            return Ok(());
        }
        web.ExecuteScript(
            &HSTRING::from(READ),
            &ExecuteScriptCompletedHandler::create(Box::new(move |_, json| {
                if json.len() < 4096 {
                    let _ = send.try_send(Command("state".into(), serial, json));
                }
                Ok(())
            })),
        )?;
    }
    Ok(())
}

unsafe fn open(window: HWND, data: &Path, url: &str) -> Result<ICoreWebView2Controller> {
    // SAFETY: ver `run`. Los manejadores son objetos COM con sus propios datos.
    unsafe {
        let (tx, rx) = mpsc::channel();
        let folder = HSTRING::from(data);
        let options: ICoreWebView2EnvironmentOptions =
            CoreWebView2EnvironmentOptions::default().into();
        // Un solo proceso de página. El aislamiento de sitios se conserva:
        // aquí se inicia sesión con una cuenta real.
        options.SetAdditionalBrowserArguments(w!(
            "--autoplay-policy=no-user-gesture-required --renderer-process-limit=1 --disable-background-networking"
        ))?;
        CreateCoreWebView2EnvironmentCompletedHandler::wait_for_async_operation(
            Box::new(move |handler| {
                CreateCoreWebView2EnvironmentWithOptions(None, &folder, &options, &handler)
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
        let (tx, rx) = mpsc::channel();
        CreateCoreWebView2ControllerCompletedHandler::wait_for_async_operation(
            Box::new(move |handler| {
                env.CreateCoreWebView2Controller(window, &handler)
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
        settings.SetIsWebMessageEnabled(false)?;
        settings.SetAreDevToolsEnabled(false)?;
        settings.SetIsStatusBarEnabled(false)?;
        let mut id = 0;
        web.add_PermissionRequested(
            &PermissionRequestedEventHandler::create(Box::new(|_, args| {
                if let Some(args) = args {
                    args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)?;
                }
                Ok(())
            })),
            &mut id,
        )?;
        web.add_ProcessFailed(
            &ProcessFailedEventHandler::create(Box::new(|_, args| {
                let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
                if let Some(args) = args {
                    args.ProcessFailedKind(&mut kind)?;
                }
                // Los procesos auxiliares los repone WebView2 solo.
                if matches!(
                    kind,
                    COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED
                        | COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED
                ) {
                    PostQuitMessage(1);
                }
                Ok(())
            })),
            &mut id,
        )?;
        web.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(|_, args| {
                if let Some(args) = args {
                    let url = text(|p| args.Uri(p));
                    if !allowed(&url) {
                        args.SetCancel(true)?;
                        let mut clicked = Default::default();
                        args.IsUserInitiated(&mut clicked)?;
                        if outside(&url, clicked.as_bool()) {
                            crate::system::open_url(&url);
                        }
                    }
                }
                Ok(())
            })),
            &mut id,
        )?;
        // La página llega con el aviso: guardar aquí otra copia la dejaría sujeta
        // a sí misma, sin liberarse al cerrar.
        web.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(|page, args| {
                if let (Some(page), Some(args)) = (page, args) {
                    args.SetHandled(true)?;
                    let url = text(|p| args.Uri(p));
                    let mut clicked = Default::default();
                    args.IsUserInitiated(&mut clicked)?;
                    if allowed(&url) {
                        page.Navigate(&HSTRING::from(url))?;
                    } else if outside(&url, clicked.as_bool()) {
                        crate::system::open_url(&url);
                    }
                }
                Ok(())
            })),
            &mut id,
        )?;
        let url = if allowed(url) { url } else { HOME };
        web.Navigate(&HSTRING::from(url))?;
        Ok(view)
    }
}

#[cfg(test)]
impl Player {
    /// Un reproductor sin motor: las órdenes se quedan en el buzón.
    pub fn fake() -> (Self, mpsc::Receiver<Do>) {
        let (orders, inbox) = mpsc::channel();
        let player = Self {
            // Ningún hilo tiene este número: los avisos no llegan a nadie.
            thread: u32::MAX,
            stopped: Default::default(),
            orders,
            serial: 1,
        };
        (player, inbox)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_opens_the_browser_only_after_a_click() {
        assert!(outside("https://example.com/disco", true));
        assert!(!outside("https://example.com/disco", false));
        assert!(!outside("http://example.com/", true));
        assert!(!outside("https://music.youtube.com/watch?v=x", true));
    }
    #[test]
    fn only_youtube_and_the_google_login() {
        for h in [
            "music.youtube.com",
            "accounts.youtube.com",
            "accounts.google.com",
            "accounts.google.com.co",
            "accounts.google.es",
            "accounts.google.co.uk",
        ] {
            assert!(allowed(&format!("https://{h}/a?b=c")), "{h}");
        }
        for url in [
            "http://music.youtube.com",
            "https://evilyoutube.com",
            "https://youtube.com.evil.com",
            "https://youtube.com@evil.com",
            "https://accounts.google.evil.com",
            "https://accounts.google.com.evil",
            "https://youtube.com:8443/",
            "file:///C:/x",
            "javascript:alert(1)",
        ] {
            assert!(!allowed(url), "{url}");
        }
    }
    #[test]
    fn ads_are_never_skipped() {
        for order in [Do::Next, Do::Previous, Do::Seek(1500)] {
            assert!(order.script().unwrap().contains("if(!ad"), "{order:?}");
        }
        assert!(
            Do::Seek(1500)
                .script()
                .unwrap()
                .contains("seekTo(1.5,true)")
        );
        assert!(Do::Volume(250).script().unwrap().contains("setVolume(100)"));
        assert!(Do::Suspend.script().is_none());
        assert!(!READ.contains("click") && !READ.contains("remove"));
    }
}
