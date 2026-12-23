//! System tray: one notification-area icon with an Abrir / Salir menu,
//! double click to open, and individually addressed notification balloons.
//!
//! Built directly on `Shell_NotifyIconW` (crate `windows-sys`) instead of
//! the `tray-icon` crate: `tray-icon` has no balloon (`NIF_INFO`) API. The hidden
//! window that receives the icon's messages lives on the UI thread, so the
//! Slint/winit event loop already pumps its messages; events reach the app
//! through a zero-delay Slint timer, never inside the window procedure.

use std::time::{Duration, Instant};

use dl_core::model::MessageMentions;

/// What the user did with the tray icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayEvent {
    /// Menu «Abrir», double click or Enter on the icon.
    Open,
    /// Menu «Salir».
    Quit,
    /// Menu «Cerrar sesión»: sign out and delete the saved token.
    Logout,
    /// Menú «Ajustes de DisCol…»: abre la ventana con los ajustes.
    Settings,
}

/// One notification ready for a balloon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    /// Channel the click should open.
    pub channel: u64,
    /// `None` for a DM. With `author` and `mentions`, lets the UI check the
    /// notification settings again right before showing it.
    pub guild: Option<u64>,
    pub author: u64,
    pub mentions: MessageMentions,
    pub title: String,
    pub body: String,
}

/// At most one balloon every [`BALLOON_GAP`].
pub const BALLOON_GAP: Duration = Duration::from_secs(2);

#[derive(Debug, PartialEq, Eq)]
pub enum Offer {
    /// Show this balloon now.
    Show(Note),
    /// Held back; call [`BalloonQueue::flush`] after this delay.
    Wait(Duration),
}

/// Rate limit for balloons: the first one shows at once, the ones that
/// arrive within [`BALLOON_GAP`] are grouped into «N mensajes nuevos».
/// Held notifications kept for one grouped balloon.
const MAX_HELD: usize = 50;

/// At most one balloon per channel every [`CHANNEL_GAP`]: a burst in one
/// channel waits and is shown grouped.
pub const CHANNEL_GAP: Duration = Duration::from_secs(6);

/// Channels remembered for [`CHANNEL_GAP`].
const MAX_SHOWN: usize = 32;

#[derive(Debug, Default)]
pub struct BalloonQueue {
    last: Option<Instant>,
    held: Vec<Note>,
    /// Channel and moment of its last balloon, within [`CHANNEL_GAP`].
    shown: Vec<(u64, Instant)>,
}

/// Bound to the individual shell registration, even for identical captions.
pub struct Destination {
    pub generation: u64,
    pub channel: u64,
}

impl Destination {
    pub fn live_channel(self, current: Option<u64>) -> Option<u64> {
        (current == Some(self.generation)).then_some(self.channel)
    }
}

impl BalloonQueue {
    pub fn offer(&mut self, note: Note, now: Instant) -> Offer {
        self.shown
            .retain(|&(_, t)| now.saturating_duration_since(t) < CHANNEL_GAP);
        let since = self.last.map(|t| now.saturating_duration_since(t));
        let channel_wait = self
            .shown
            .iter()
            .find(|&&(c, _)| c == note.channel)
            .map(|&(_, t)| CHANNEL_GAP.saturating_sub(now.saturating_duration_since(t)));
        if self.held.is_empty() && channel_wait.is_none() && since.is_none_or(|d| d >= BALLOON_GAP)
        {
            self.mark(note.channel, now);
            return Offer::Show(note);
        }
        if self.held.len() == MAX_HELD {
            self.held.remove(0);
        }
        self.held.push(note);
        let gap = BALLOON_GAP.saturating_sub(since.unwrap_or_default());
        Offer::Wait(gap.max(channel_wait.unwrap_or_default()))
    }

    fn mark(&mut self, channel: u64, now: Instant) {
        self.last = Some(now);
        self.shown.retain(|&(c, _)| c != channel);
        if self.shown.len() == MAX_SHOWN {
            self.shown.remove(0);
        }
        self.shown.push((channel, now));
    }

    /// The held notifications that still pass `keep` (not in the focused
    /// channel, still allowed) as one balloon; `None` if none is left.
    pub fn flush(&mut self, now: Instant, keep: impl Fn(&Note) -> bool) -> Option<Note> {
        let mut held: Vec<Note> = std::mem::take(&mut self.held)
            .into_iter()
            .filter(|n| keep(n))
            .collect();
        let latest = held.pop()?;
        for n in &held {
            self.mark(n.channel, now);
        }
        self.mark(latest.channel, now);
        if held.is_empty() {
            return Some(latest);
        }
        Some(Note {
            title: tf!("{} mensajes nuevos", held.len() + 1),
            body: tf!("Último: {}", latest.title),
            ..latest
        })
    }
}

/// Copies `s` into a NUL-terminated UTF-16 buffer, cut to fit.
pub fn fill_wide<const N: usize>(dst: &mut [u16; N], s: &str) {
    let mut i = 0;
    for c in s.chars() {
        let mut buf = [0u16; 2];
        let units = c.encode_utf16(&mut buf);
        if i + units.len() >= N {
            break;
        }
        dst[i..i + units.len()].copy_from_slice(units);
        i += units.len();
    }
    dst[i] = 0;
}

/// While the icon cannot be added (Explorer not ready at session start),
/// try again every [`ADD_RETRY_EVERY`], at most [`ADD_RETRIES`] times.
pub const ADD_RETRY_EVERY: Duration = Duration::from_secs(5);
pub const ADD_RETRIES: u32 = 6;

/// Counts the retries left for adding the icon.
#[derive(Debug)]
pub struct AddRetry {
    left: u32,
}

impl Default for AddRetry {
    fn default() -> Self {
        AddRetry { left: ADD_RETRIES }
    }
}

impl AddRetry {
    /// Call before each retry: `false` once they are used up.
    pub fn take(&mut self) -> bool {
        if self.left == 0 {
            return false;
        }
        self.left -= 1;
        true
    }
}

/// What the panic hook does with a panic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PanicAction {
    /// Inside an image decode: `images::guarded` catches it and the load
    /// fails. Only reported; the icon stays.
    Report,
    /// Anywhere else the app could be left half alive (the release
    /// profile unwinds for the decoder's sake): remove the icon, report
    /// and abort, as with `panic = "abort"`.
    RemoveIconAndAbort,
}

pub(crate) fn panic_action(in_decode: bool) -> PanicAction {
    if in_decode {
        PanicAction::Report
    } else {
        PanicAction::RemoveIconAndAbort
    }
}

/// Base panic hook, installed at start-up before any window or tray icon:
/// outside an image decode a panic aborts (as with `panic = "abort"`), so
/// the app is never left half alive even when there is no tray icon. The
/// tray adds its own hook on top, which also removes the icon first.
pub fn install_base_panic_hook() {
    static BASE_HOOK: std::sync::Once = std::sync::Once::new();
    BASE_HOOK.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if panic_action(crate::images::in_decode()) == PanicAction::RemoveIconAndAbort {
                crate::guard::crash(info);
                std::process::abort();
            }
            previous(info);
        }));
    });
}

#[cfg(windows)]
pub use imp::{active, balloon_for, dismiss_balloons, install, remove, signal_running_instance};

#[cfg(not(windows))]
pub fn install(_on_event: impl Fn(TrayEvent) + 'static) -> bool {
    false
}
#[cfg(not(windows))]
pub fn active() -> bool {
    false
}
#[cfg(not(windows))]
pub fn balloon_for(_title: &str, _body: &str, _sound: bool, _on_click: impl FnOnce() + 'static) {}
#[cfg(not(windows))]
pub fn remove() {}
#[cfg(not(windows))]
pub fn signal_running_instance() -> bool {
    false
}

#[cfg(windows)]
mod imp {
    use std::cell::{Cell, OnceCell, RefCell};
    use std::ffi::c_void;
    use std::io;
    use std::ptr;
    use std::rc::Rc;
    use std::sync::Once;
    use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};
    use std::time::Duration;

    use slint::{Timer, TimerMode};
    use windows_sys::Win32::Foundation::{
        ERROR_CLASS_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
    };
    use windows_sys::Win32::System::Com::CoCreateGuid;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Shell::{
        NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_STATE, NIF_TIP, NIIF_LARGE_ICON,
        NIIF_NOSOUND, NIIF_RESPECT_QUIET_TIME, NIIF_USER, NIM_ADD, NIM_DELETE, NIM_SETVERSION,
        NIN_BALLOONHIDE, NIN_BALLOONTIMEOUT, NIN_BALLOONUSERCLICK, NIS_HIDDEN,
        NOTIFYICON_VERSION_4, NOTIFYICONDATAW, NOTIFYICONIDENTIFIER, Shell_NotifyIconGetRect,
        Shell_NotifyIconW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, AppendMenuW, CreateIcon, CreatePopupMenu, CreateWindowExW,
        DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow, GetClassNameW,
        GetForegroundWindow, GetShellWindow, GetWindowThreadProcessId, HICON, ISMEX_NOTIFY,
        ISMEX_SEND, InSendMessageEx, MB_ICONERROR, MF_CHECKED, MF_GRAYED, MF_SEPARATOR, MF_STRING,
        MessageBoxW, PostMessageW, RegisterClassW, RegisterWindowMessageW, SMTO_ABORTIFHUNG,
        SMTO_ERRORONEXIT, SendMessageTimeoutW, SetForegroundWindow, TPM_NONOTIFY, TPM_RETURNCMD,
        TPM_RIGHTBUTTON, TrackPopupMenu, WM_APP, WM_CLOSE, WM_CONTEXTMENU, WM_ENDSESSION,
        WM_LBUTTONDBLCLK, WM_NULL, WNDCLASSW, WindowFromPoint,
    };

    use super::{ADD_RETRY_EVERY, AddRetry, TrayEvent, fill_wide};
    use crate::system::instance::{self, Endpoint, Instance, Launch, peer_pid};

    const BALLOON_CALLBACK: u32 = WM_APP + 3;
    const ICON_ID: u32 = 1;
    const CMD_OPEN: usize = 1;
    const CMD_QUIT: usize = 2;
    const CMD_LOGOUT: usize = 3;
    const CMD_DESKTOP: usize = 4;
    const CMD_SOUND: usize = 5;
    const CMD_SETTINGS: usize = 6;
    /// Enter/space on the focused icon (`NIN_KEYSELECT`, WM_USER + 1).
    const NIN_KEYSELECT: u32 = 0x0401;
    const TIP: &str = "DisCol";
    /// Additional check on both endpoints after resolving the owner PID.
    const CLASS: &str = "DiscordLigeroTray";
    const SHOW_MSG: &str = "DiscordLigero-Mostrar-v2";
    const CONFIRM: u32 = WM_APP + 2;
    const ACK: LRESULT = 0x444c;

    #[test]
    fn random_balloon_ids_skip_reserved_and_live_values_even_at_full_width() {
        let ids = BalloonIds::new();
        let mut candidates = [0, ICON_ID, u32::MAX, u32::MAX, 0x8000_0001].into_iter();
        assert_eq!(ids.reserve(|| candidates.next()), Some(u32::MAX));
        assert_eq!(ids.reserve(|| candidates.next()), Some(0x8000_0001));
        assert_eq!(ids.reserve(|| Some(u32::MAX)), None);
        assert_eq!(ids.reserve(|| None), None);
    }

    #[test]
    fn panic_cleanup_drains_live_and_in_flight_icons_from_another_thread() {
        let ids = BalloonIds::new();
        for id in 2..=MAX_BALLOONS as u32 + 2 {
            assert_eq!(ids.reserve(|| Some(id)), Some(id));
        }
        ids.forget(7);
        assert_eq!(ids.reserve(|| Some(u32::MAX)), Some(u32::MAX));
        let mut deleted = Vec::new();
        std::thread::scope(|scope| {
            scope.spawn(|| remove_registrations(&ids, |id| deleted.push(id)));
        });
        assert_eq!(deleted.len(), MAX_BALLOONS + 2);
        assert_eq!(deleted.last(), Some(&ICON_ID));
        assert!(!deleted.contains(&7) && deleted.contains(&u32::MAX));
        ids.drain(|_| panic!("duplicate removal"));
    }

    #[test]
    fn delayed_click_keeps_its_own_channel_even_after_a_failed_balloon() {
        let mut live = Balloons::default();
        let channel = Rc::new(Cell::new(0));
        let open = |id| {
            let channel = Rc::clone(&channel);
            Box::new(move || channel.set(id)) as Click
        };
        let ids = BalloonIds::new();
        let a = ids.reserve(random_id).unwrap();
        live.finish(a, true, open(10));
        let b = ids.reserve(random_id).unwrap();
        live.finish(b, true, open(20));
        let failed = ids.reserve(random_id).unwrap();
        live.finish(failed, false, open(30));
        assert!(live.take(failed).is_none());
        let delayed = live.take(a).unwrap();
        assert!(live.take(a).is_none());
        live.take(b).unwrap()();
        assert_eq!(channel.get(), 20);
        delayed();
        assert_eq!(channel.get(), 10);
    }

    type Click = Box<dyn FnOnce()>;
    const MAX_BALLOONS: usize = 32;

    fn random_id() -> Option<u32> {
        let mut guid = windows_sys::core::GUID::default();
        // SAFETY: guid is writable for the call. Data1 contains no version/variant bits.
        (unsafe { CoCreateGuid(&mut guid) } >= 0).then_some(guid.data1)
    }

    /// Only the UI thread allocates IDs. An extra slot covers NIM_ADD before
    /// eviction. The panic hook can drain these even during a RefCell borrow
    /// or on a worker thread, without taking a lock or allocating.
    struct BalloonIds([AtomicU32; MAX_BALLOONS + 1]);

    impl BalloonIds {
        const fn new() -> Self {
            Self([const { AtomicU32::new(0) }; MAX_BALLOONS + 1])
        }

        fn reserve(&self, mut random: impl FnMut() -> Option<u32>) -> Option<u32> {
            let slot = self.0.iter().find(|s| s.load(Ordering::SeqCst) == 0)?;
            for _ in 0..16 {
                let id = random()?;
                if id != 0
                    && id != ICON_ID
                    && !self.0.iter().any(|s| s.load(Ordering::SeqCst) == id)
                {
                    slot.store(id, Ordering::SeqCst);
                    return Some(id);
                }
            }
            None
        }

        fn forget(&self, id: u32) {
            if let Some(slot) = self.0.iter().find(|s| s.load(Ordering::SeqCst) == id) {
                slot.store(0, Ordering::SeqCst);
            }
        }

        fn drain(&self, mut remove: impl FnMut(u32)) {
            for slot in &self.0 {
                let id = slot.swap(0, Ordering::SeqCst);
                if id != 0 {
                    remove(id);
                }
            }
        }
    }

    static BALLOON_IDS: BalloonIds = BalloonIds::new();

    #[derive(Default)]
    struct Balloons {
        live: std::collections::VecDeque<(u32, Click)>,
    }

    impl Balloons {
        fn finish(&mut self, id: u32, added: bool, click: Click) -> Option<u32> {
            if !added {
                return None;
            }
            self.live.push_back((id, click));
            // Explorer can drop notifications without a terminal callback.
            if self.live.len() > MAX_BALLOONS {
                return self.live.pop_front().map(|(old, _)| old);
            }
            None
        }

        fn take(&mut self, id: u32) -> Option<Click> {
            let pos = self.live.iter().position(|&(key, _)| key == id)?;
            self.live.remove(pos).map(|(_, click)| click)
        }
    }

    struct Inner {
        hwnd: HWND,
        callback: u32,
        icon: HICON,
        taskbar_created: u32,
        show_msg: u32,
        /// The icon is currently in the notification area.
        added: Cell<bool>,
        balloons: RefCell<Balloons>,
        retry: Timer,
        on_event: Rc<dyn Fn(TrayEvent)>,
    }

    thread_local! {
        static TRAY: RefCell<Option<Inner>> = const { RefCell::new(None) };
        static PRIMARY: OnceCell<(Instance, u32, HWND)> = const { OnceCell::new() };
        // Only a live, synchronous launch can answer the receiver's challenge.
        static PENDING: Cell<Option<(HWND, Endpoint, LPARAM)>> = const { Cell::new(None) };
    }

    /// The icon's window, for removing the icon from a panic hook or at
    /// session end (any thread). Null when there is no icon.
    static ICON_HWND: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
    static PANIC_HOOK: Once = Once::new();

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    fn base(hwnd: HWND) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: ICON_ID,
            ..Default::default()
        }
    }

    /// Adds the icon (again after Explorer restarts).
    fn add_icon(hwnd: HWND, icon: HICON, callback: u32) -> bool {
        let mut nid = base(hwnd);
        nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP;
        nid.uCallbackMessage = callback;
        nid.hIcon = icon;
        fill_wide(&mut nid.szTip, TIP);
        // SAFETY: `nid` is a fully initialised NOTIFYICONDATAW.
        let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) } != 0;
        nid.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        // SAFETY: as above.
        unsafe { Shell_NotifyIconW(NIM_SETVERSION, &nid) };
        ok
    }

    /// Removes the icon without touching thread-local state, so it can run
    /// from a panic hook (`panic = "abort"` skips destructors).
    fn delete_icon_now() {
        let hwnd = ICON_HWND.swap(std::ptr::null_mut(), Ordering::SeqCst);
        if !hwnd.is_null() {
            remove_registrations(&BALLOON_IDS, |id| delete_icon(hwnd, id));
        }
    }

    fn remove_registrations(ids: &BalloonIds, mut remove: impl FnMut(u32)) {
        ids.drain(&mut remove);
        remove(ICON_ID);
    }

    /// 32×32 DisCol icon (res/tray32.bgra, BGRA rows top-down) plus an AND
    /// mask built from its alpha so the rounded corners stay transparent.
    fn make_icon() -> HICON {
        const S: usize = 32;
        static XOR: &[u8; S * S * 4] = include_bytes!("../res/tray32.bgra");
        let xor = XOR;
        let mut and = [0xFFu8; S * S / 8];
        for (i, px) in xor.as_chunks::<4>().0.iter().enumerate() {
            if px[3] >= 0x80 {
                and[i / 8] &= !(0x80 >> (i % 8));
            }
        }
        // SAFETY: the buffers match a 32×32, 1-plane, 32 bpp icon.
        unsafe {
            CreateIcon(
                GetModuleHandleW(std::ptr::null()),
                S as i32,
                S as i32,
                1,
                32,
                and.as_ptr(),
                xor.as_ptr(),
            )
        }
    }

    /// Runs the handler outside the window procedure.
    fn emit(event: TrayEvent) {
        let handler = TRAY.with(|t| t.borrow().as_ref().map(|i| Rc::clone(&i.on_event)));
        if let Some(h) = handler {
            slint::Timer::single_shot(Duration::ZERO, move || h(event));
        }
    }

    fn save_prefs(p: crate::notify::Prefs) {
        slint::Timer::single_shot(Duration::ZERO, move || crate::notify::set(p));
    }

    fn show_menu(hwnd: HWND, pt: POINT) {
        // SAFETY: plain Win32 menu calls on a window of this thread; the
        // menu is destroyed before returning.
        unsafe {
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return;
            }
            let prefs = crate::notify::prefs();
            let check = |on: bool| if on { MF_CHECKED } else { 0 };
            AppendMenuW(menu, MF_STRING, CMD_OPEN, wide(t!("Abrir")).as_ptr());
            AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
            AppendMenuW(
                menu,
                MF_STRING | check(prefs.desktop),
                CMD_DESKTOP,
                wide(t!("Notificaciones de escritorio")).as_ptr(),
            );
            AppendMenuW(
                menu,
                MF_STRING | check(prefs.sound) | if prefs.desktop { 0 } else { MF_GRAYED },
                CMD_SOUND,
                wide(t!("Sonido de notificaciones")).as_ptr(),
            );
            AppendMenuW(
                menu,
                MF_STRING,
                CMD_SETTINGS,
                wide(t!("Ajustes de DisCol…")).as_ptr(),
            );
            AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
            AppendMenuW(
                menu,
                MF_STRING,
                CMD_LOGOUT,
                wide(t!("Cerrar sesión")).as_ptr(),
            );
            AppendMenuW(menu, MF_STRING, CMD_QUIT, wide(t!("Salir")).as_ptr());
            // Without this the menu does not close when clicking elsewhere.
            SetForegroundWindow(hwnd);
            let cmd = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
                pt.x,
                pt.y,
                0,
                hwnd,
                std::ptr::null(),
            );
            PostMessageW(hwnd, WM_NULL, 0, 0);
            DestroyMenu(menu);
            match cmd as usize {
                CMD_OPEN => emit(TrayEvent::Open),
                CMD_SETTINGS => emit(TrayEvent::Settings),
                CMD_LOGOUT => emit(TrayEvent::Logout),
                CMD_QUIT => emit(TrayEvent::Quit),
                // Saved outside the window procedure, like the events.
                CMD_DESKTOP => save_prefs(crate::notify::Prefs {
                    desktop: !prefs.desktop,
                    ..prefs
                }),
                CMD_SOUND => save_prefs(crate::notify::Prefs {
                    sound: !prefs.sound,
                    ..prefs
                }),
                _ => {}
            }
        }
    }

    fn confirm(hwnd: HWND, source: HWND, nonce: LPARAM, grant: impl FnOnce(u32)) -> LRESULT {
        let Some((sender, target, expected)) = PENDING.get() else {
            return 0;
        };
        if sender != hwnd
            || target.hwnd != source
            || expected != nonce
            || peer_pid(source) != Some(target.pid)
        {
            return 0;
        }
        PENDING.set(None);
        grant(target.pid);
        ACK
    }

    fn window_pid(hwnd: HWND) -> Option<u32> {
        let mut pid = 0;
        // SAFETY: Windows validates hwnd and pid is a writable DWORD.
        let thread = unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        (thread != 0 && pid != 0).then_some(pid)
    }

    fn shell_delivery(sent: u32) -> bool {
        sent == 0 || sent & ISMEX_NOTIFY != 0
    }

    /// Informational only. Explorer can post or use SendNotifyMessage.
    /// Neither the delivery mode nor the v4 coordinates authenticate a sender.
    fn shell_input(hwnd: HWND, event: u32, pt: POINT) -> bool {
        // SAFETY: no pointers other than the required null reserved argument.
        let (shell, sent) = unsafe { (GetShellWindow(), InSendMessageEx(ptr::null())) };
        let Some(pid) = window_pid(shell) else {
            return false;
        };
        if !shell_delivery(sent) {
            return false;
        }
        // SAFETY: no arguments. Returned handles are checked by user32.
        let foreground = unsafe { GetForegroundWindow() };
        if matches!(event, NIN_KEYSELECT | WM_CONTEXTMENU)
            && window_pid(foreground) == Some(pid)
            && [
                "Shell_TrayWnd",
                "Shell_SecondaryTrayWnd",
                "NotifyIconOverflowWindow",
                "TopLevelWindowForOverflowXamlIsland",
            ]
            .iter()
            .any(|name| has_class(foreground, name))
        {
            return true;
        }
        if !matches!(event, WM_LBUTTONDBLCLK | WM_CONTEXTMENU) {
            return false;
        }
        let icon = NOTIFYICONIDENTIFIER {
            cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
            hWnd: hwnd,
            uID: ICON_ID,
            ..Default::default()
        };
        let mut rect = RECT::default();
        // SAFETY: pt is passed by value, icon and rect are valid for the call.
        unsafe {
            window_pid(WindowFromPoint(pt)) == Some(pid)
                && Shell_NotifyIconGetRect(&icon, &mut rect) == 0
                && (rect.left..rect.right).contains(&pt.x)
                && (rect.top..rect.bottom).contains(&pt.y)
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    enum IconAction {
        Open,
        Menu { x: i32, y: i32 },
    }

    fn visible_callback(
        hwnd: HWND,
        msg: u32,
        wp: WPARAM,
        lp: LPARAM,
        shell: impl FnOnce(HWND, u32, POINT) -> bool,
    ) -> Option<IconAction> {
        let event = (lp as u32) & 0xffff;
        if (lp as u32) >> 16 != ICON_ID
            || !matches!(event, WM_LBUTTONDBLCLK | NIN_KEYSELECT | WM_CONTEXTMENU)
        {
            return None;
        }
        let current = TRAY.with(|t| {
            t.borrow()
                .as_ref()
                .is_some_and(|i| i.hwnd == hwnd && i.added.get() && i.callback == msg)
        });
        if !current {
            return None;
        }
        // NOTIFYICON_VERSION_4 packs signed screen coordinates into wParam.
        let x = wp as i16 as i32;
        let y = (wp >> 16) as i16 as i32;
        let _shell_hint = shell(hwnd, event, POINT { x, y });
        Some(if event == WM_CONTEXTMENU {
            IconAction::Menu { x, y }
        } else {
            IconAction::Open
        })
    }

    unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        if msg == CONFIRM {
            // SAFETY: the reserved parameter must be null.
            if unsafe { InSendMessageEx(ptr::null()) } & ISMEX_SEND == 0 {
                return 0;
            }
            return confirm(hwnd, wp as HWND, lp, |pid| {
                // SAFETY: integer argument only, no pointers or borrowed data.
                unsafe { AllowSetForegroundWindow(pid) };
            });
        }
        if msg == BALLOON_CALLBACK {
            // These registrations use the legacy layout: the full icon ID in
            // wParam and the event in lParam. They never handle menu actions.
            let event = lp as u32;
            if matches!(
                event,
                NIN_BALLOONUSERCLICK | NIN_BALLOONHIDE | NIN_BALLOONTIMEOUT
            ) && let Ok(id) = u32::try_from(wp)
            {
                let click = TRAY.with(|t| {
                    let tray = t.borrow();
                    let inner = tray.as_ref().filter(|i| i.hwnd == hwnd)?;
                    inner.balloons.borrow_mut().take(id)
                });
                if let Some(click) = click {
                    delete_icon(hwnd, id);
                    BALLOON_IDS.forget(id);
                    if event == NIN_BALLOONUSERCLICK {
                        Timer::single_shot(Duration::ZERO, move || {
                            if !crate::guard::hidden() {
                                crate::system::open_from_balloon(click);
                            }
                        });
                    }
                }
            }
            return 0;
        }
        if (WM_APP + 4..=0xbfff).contains(&msg)
            && let Some(action) = visible_callback(hwnd, msg, wp, lp, shell_input)
        {
            match action {
                IconAction::Menu { x, y } => show_menu(hwnd, POINT { x, y }),
                IconAction::Open => emit(TrayEvent::Open),
            }
            return 0;
        }
        if msg == WM_CLOSE {
            // Never let DefWindowProc destroy the icon's window.
            return 0;
        }
        if msg == WM_ENDSESSION {
            if wp != 0 && hwnd == ICON_HWND.load(Ordering::SeqCst) {
                // The session ends and the process is killed after this.
                delete_icon_now();
                TRAY.with(|t| {
                    if let Some(i) = t.borrow().as_ref() {
                        i.added.set(false);
                        i.balloons.borrow_mut().live.clear();
                    }
                });
            }
            return 0;
        }
        let (restarted, show) = TRAY.with(|t| {
            let t = t.borrow();
            let Some(i) = t.as_ref() else {
                return (None, false);
            };
            let restarted = (hwnd == i.hwnd && i.taskbar_created != 0 && msg == i.taskbar_created)
                .then_some((i.icon, i.callback));
            (
                restarted,
                hwnd == i.hwnd && i.show_msg != 0 && msg == i.show_msg,
            )
        });
        if let Some((icon, callback)) = restarted {
            BALLOON_IDS.drain(|id| delete_icon(hwnd, id));
            let ok = add_icon(hwnd, icon, callback);
            TRAY.with(|t| {
                if let Some(i) = t.borrow().as_ref() {
                    i.balloons.borrow_mut().live.clear();
                    i.added.set(ok);
                }
            });
            if !ok {
                start_retry();
            }
            return 0;
        }
        if show {
            // wParam alone is forgeable. Require a synchronous call and a
            // one-use confirmation from the verified launching window.
            let sender = wp as HWND;
            // SAFETY: the reserved argument must be null.
            if unsafe { InSendMessageEx(ptr::null()) } & ISMEX_SEND != 0
                && sender != hwnd
                && peer_pid(sender).is_some()
                && has_class(sender, CLASS)
                && send_confirmed(sender, CONFIRM, hwnd, lp)
            {
                emit(TrayEvent::Open);
                return ACK;
            }
            return 0;
        }
        // SAFETY: default handling for every other message.
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
    }

    /// One retry of `add_icon`; stops the timer on success or when the
    /// retries are used up.
    fn retry_add(left: &RefCell<AddRetry>) {
        TRAY.with(|t| {
            let t = t.borrow();
            let Some(i) = t.as_ref() else {
                return;
            };
            if i.added.get() || !left.borrow_mut().take() {
                i.retry.stop();
                return;
            }
            if add_icon(i.hwnd, i.icon, i.callback) {
                i.added.set(true);
                i.retry.stop();
            }
        });
    }

    fn create_window(parent: HWND) -> io::Result<HWND> {
        let class = wide(CLASS);
        // SAFETY: registering a class and creating a never-shown window
        // owned by this thread; every pointer outlives the calls.
        let hwnd = unsafe {
            let hinst = GetModuleHandleW(std::ptr::null());
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: hinst,
                lpszClassName: class.as_ptr(),
                ..Default::default()
            };
            if RegisterClassW(&wc) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err(io::Error::last_os_error());
            }
            CreateWindowExW(
                0,
                class.as_ptr(),
                wide(t!(super::TITLE)).as_ptr(),
                0,
                0,
                0,
                0,
                0,
                parent,
                std::ptr::null_mut(),
                hinst,
                std::ptr::null(),
            )
        };
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(hwnd)
    }

    /// Creates the icon on the UI thread before the event loop starts.
    pub fn install(on_event: impl Fn(TrayEvent) + 'static) -> bool {
        if TRAY.with(|t| t.borrow().is_some()) {
            return active();
        }
        let Some(random) = random_id() else {
            return false;
        };
        // Do not expose a fixed WM_APP+1 activation path. Only the shell is
        // given this per-install message number, which is not a secret.
        let callback = WM_APP + 4 + random % 0x3ffc;
        let primary = PRIMARY.with(|p| p.get().map(|(_, msg, hwnd)| (*msg, *hwnd)));
        let (show_msg, hwnd) = if let Some(primary) = primary {
            primary
        } else if let Ok(hwnd) = create_window(ptr::null_mut()) {
            (0, hwnd)
        } else {
            return false;
        };
        let icon = make_icon();
        // SAFETY: NUL-terminated string.
        let taskbar_created = unsafe { RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()) };
        ICON_HWND.store(hwnd, Ordering::SeqCst);
        PANIC_HOOK.call_once(|| {
            let previous = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                match super::panic_action(crate::images::in_decode()) {
                    super::PanicAction::Report => previous(info),
                    super::PanicAction::RemoveIconAndAbort => {
                        delete_icon_now();
                        previous(info);
                        std::process::abort();
                    }
                }
            }));
        });
        let added = add_icon(hwnd, icon, callback);
        TRAY.with(|t| {
            *t.borrow_mut() = Some(Inner {
                hwnd,
                callback,
                icon,
                taskbar_created,
                show_msg,
                added: Cell::new(added),
                balloons: RefCell::default(),
                retry: Timer::default(),
                on_event: Rc::new(on_event),
            })
        });
        if !added {
            start_retry();
        }
        added
    }

    /// Retries adding the icon every [`ADD_RETRY_EVERY`] with a fresh
    /// count: at install and after each Explorer restart (final review
    /// I19), so a failed re-add never leaves the app without its menu.
    fn start_retry() {
        let left = RefCell::new(AddRetry::default());
        TRAY.with(|t| {
            if let Some(i) = t.borrow().as_ref() {
                i.retry
                    .start(TimerMode::Repeated, ADD_RETRY_EVERY, move || {
                        retry_add(&left)
                    });
            }
        });
    }

    /// `true` while the icon is in the notification area.
    pub fn active() -> bool {
        TRAY.with(|t| t.borrow().as_ref().is_some_and(|i| i.added.get()))
    }

    fn has_class(hwnd: HWND, class: &str) -> bool {
        let mut name = [0u16; 64];
        // SAFETY: the buffer has room for the specified number of UTF-16 units.
        let len = unsafe { GetClassNameW(hwnd, name.as_mut_ptr(), name.len() as i32) };
        len > 0
            && name[..len as usize]
                .iter()
                .copied()
                .eq(class.encode_utf16())
    }

    fn send_confirmed(target: HWND, msg: u32, source: HWND, nonce: LPARAM) -> bool {
        let mut reply = 0;
        // SAFETY: only integer data crosses process boundaries. Do not use
        // SMTO_BLOCK: the sender must service CONFIRM while waiting for SHOW.
        let sent = unsafe {
            SendMessageTimeoutW(
                target,
                msg,
                source as WPARAM,
                nonce,
                SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT,
                500,
                &mut reply,
            )
        };
        sent != 0 && reply == ACK as usize
    }

    #[cfg(test)]
    fn test_tray(hwnd: HWND, show_msg: u32) {
        TRAY.with(|t| {
            t.replace(Some(Inner {
                hwnd,
                callback: WM_APP + 4,
                icon: ptr::null_mut(),
                taskbar_created: 0,
                show_msg,
                added: Cell::new(true),
                balloons: RefCell::default(),
                retry: Timer::default(),
                on_event: Rc::new(|_| {}),
            }));
        });
    }

    #[test]
    fn tray_activation_and_menu_use_v4_position_regardless_of_shell_hint() {
        use windows_sys::Win32::UI::WindowsAndMessaging::HWND_MESSAGE;
        let hwnd = create_window(HWND_MESSAGE).unwrap();
        test_tray(hwnd, 0);
        let msg = WM_APP + 4;
        let wp = ((-313i16 as u16 as WPARAM) << 16) | (-1248i16 as u16 as WPARAM);
        assert!(shell_delivery(0));
        assert!(shell_delivery(ISMEX_NOTIFY));
        assert!(!shell_delivery(ISMEX_SEND));
        for event in [WM_LBUTTONDBLCLK, NIN_KEYSELECT, WM_CONTEXTMENU] {
            let lp = (ICON_ID << 16 | event) as LPARAM;
            for hint in [false, true] {
                let action = visible_callback(hwnd, msg, wp, lp, |window, input, pt| {
                    assert_eq!((window, input, pt.x, pt.y), (hwnd, event, -1248, -313));
                    hint
                });
                if event == WM_CONTEXTMENU {
                    assert_eq!(action, Some(IconAction::Menu { x: -1248, y: -313 }));
                } else {
                    assert_eq!(action, Some(IconAction::Open));
                }
            }
            let unexpected = |_, _, _| panic!("invalid callback");
            assert_eq!(
                visible_callback(ptr::null_mut(), msg, wp, lp, unexpected),
                None
            );
            assert_eq!(visible_callback(hwnd, WM_APP + 1, wp, lp, unexpected), None);
            assert_eq!(
                visible_callback(hwnd, msg, wp, event as LPARAM, unexpected),
                None
            );
        }
        let balloon = (ICON_ID << 16 | NIN_BALLOONUSERCLICK) as LPARAM;
        assert_eq!(
            visible_callback(hwnd, msg, wp, balloon, |_, _, _| true),
            None
        );
        TRAY.with(|t| t.borrow_mut().take());
        // SAFETY: a message-only window created by this thread.
        unsafe { DestroyWindow(hwnd) };
    }

    #[test]
    fn only_a_live_balloon_click_navigates_once_outside_the_window_procedure() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{HWND_MESSAGE, SendMessageW};

        i_slint_backend_testing::init_no_event_loop();
        let hwnd = create_window(HWND_MESSAGE).unwrap();
        test_tray(hwnd, 0);
        let clicks = Rc::new(Cell::new(0));
        let id = 0x8765_4321u32;
        TRAY.with(|t| {
            let tray = t.borrow();
            let mut live = tray.as_ref().unwrap().balloons.borrow_mut();
            for key in [id, id + 1, id + 2] {
                let clicks = Rc::clone(&clicks);
                live.finish(
                    key,
                    true,
                    Box::new(move || {
                        // Even a just-restored foreground window cannot ack here.
                        // SAFETY: no arguments. The handle is only used for comparison.
                        let foreground = unsafe { GetForegroundWindow() };
                        assert!(!crate::system::is_foreground(Some(foreground as isize)));
                        clicks.set(clicks.get() + 1);
                    }),
                );
            }
        });
        let send = |key: u32, event: u32| {
            // SAFETY: our own message-only window and integer payloads.
            unsafe { SendMessageW(hwnd, BALLOON_CALLBACK, key as WPARAM, event as LPARAM) };
        };
        send(id + 3, NIN_BALLOONUSERCLICK);
        send(id + 1, NIN_BALLOONHIDE);
        send(id + 2, NIN_BALLOONTIMEOUT);
        send(id + 1, NIN_BALLOONUSERCLICK);
        send(id + 2, NIN_BALLOONUSERCLICK);
        i_slint_backend_testing::testing_backend::mock_elapsed_time(1);
        assert_eq!(clicks.get(), 0);
        send(id, NIN_BALLOONUSERCLICK);
        send(id, NIN_BALLOONUSERCLICK);
        assert_eq!(clicks.get(), 0);
        i_slint_backend_testing::testing_backend::mock_elapsed_time(1);
        assert_eq!(clicks.get(), 1);
        TRAY.with(|t| t.borrow_mut().take());
        // SAFETY: created above on this test thread.
        unsafe { DestroyWindow(hwnd) };
    }

    #[test]
    fn only_a_matching_confirmation_grants_focus_once() {
        use windows_sys::Win32::UI::WindowsAndMessaging::HWND_MESSAGE;
        let sender = create_window(HWND_MESSAGE).unwrap();
        let target = create_window(HWND_MESSAGE).unwrap();
        let endpoint = Endpoint {
            pid: std::process::id(),
            hwnd: target,
        };
        let grants = Cell::new(0);
        let grant = |pid| {
            assert_eq!(pid, endpoint.pid);
            grants.set(grants.get() + 1);
        };
        PENDING.set(Some((sender, Endpoint { pid: 0, ..endpoint }, 17)));
        assert_eq!(confirm(sender, target, 17, grant), 0);
        PENDING.set(Some((sender, endpoint, 17)));
        assert_eq!(confirm(sender, target, 18, grant), 0);
        assert_eq!(confirm(sender, sender, 17, grant), 0);
        assert_eq!(grants.get(), 0);
        assert_eq!(confirm(sender, target, 17, grant), ACK);
        assert_eq!(confirm(sender, target, 17, grant), 0);
        assert_eq!(grants.get(), 1);
        // SAFETY: both windows belong to this thread.
        unsafe {
            DestroyWindow(target);
            DestroyWindow(sender);
        }
    }

    #[test]
    fn activation_requires_a_live_sender_and_consumes_its_challenge() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, GetMessageW, HWND_MESSAGE, MSG,
        };
        const PARENT: &str = "DL_TEST_TRAY_PARENT_PID";
        let lock_path = |pid| std::env::temp_dir().join(format!("dl-activate-{pid}.lock"));
        // SAFETY: a NUL-terminated test-only name. Neither window is visible.
        let msg = unsafe { RegisterWindowMessageW(wide("DiscordLigero-TestMostrar").as_ptr()) };
        assert_ne!(msg, 0);
        if let Ok(parent) = std::env::var(PARENT) {
            let parent = parent.parse::<u32>().unwrap();
            let sender = create_window(HWND_MESSAGE).unwrap();
            let outcome = instance::acquire_test_lock(&lock_path(parent), sender, |peer| {
                peer.pid == parent && activate(msg, sender, peer)
            });
            // SAFETY: a temporary window owned by this test thread.
            unsafe { DestroyWindow(sender) };
            assert!(matches!(outcome.unwrap(), Launch::Activated));
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            let hwnd = create_window(HWND_MESSAGE).unwrap();
            test_tray(hwnd, msg);
            tx.send(hwnd as usize).unwrap();
            // SAFETY: pump only this test thread's message-only window.
            unsafe {
                let mut event = MSG::default();
                while GetMessageW(&mut event, hwnd, 0, 0) > 0 && event.message != WM_NULL {
                    DispatchMessageW(&event);
                }
                DestroyWindow(hwnd);
            }
        });
        let target = rx.recv().unwrap() as HWND;
        let sender = create_window(HWND_MESSAGE).unwrap();
        let endpoint = Endpoint {
            pid: std::process::id(),
            hwnd: target,
        };
        PENDING.set(Some((sender, endpoint, 42)));
        let missing = send_confirmed(target, msg, ptr::null_mut(), 42);
        let wrong = send_confirmed(target, msg, sender, 43);
        let accepted = send_confirmed(target, msg, sender, 42);
        let replay = send_confirmed(target, msg, sender, 42);
        let bad_pid = activate(msg, sender, Endpoint { pid: 0, ..endpoint });
        // The primary is a message-only window. Enumerating top-level windows
        // by class would never find it, regardless of the number of decoys.
        let path = lock_path(std::process::id());
        let primary = instance::acquire_test_lock(&path, target, |_| false).unwrap();
        // A fresh process must read this file and pass the real image, token,
        // HWND and nonce checks in both directions.
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("activation_requires_a_live_sender_and_consumes_its_challenge")
            .env(PARENT, std::process::id().to_string())
            .output()
            .unwrap();
        drop(primary);
        std::fs::remove_file(path).unwrap();
        // SAFETY: stop our own test pump and destroy the sender on its owner thread.
        unsafe {
            PostMessageW(target, WM_NULL, 0, 0);
            DestroyWindow(sender);
        }
        thread.join().unwrap();
        assert!(!missing && !wrong && accepted && !replay && !bad_pid);
        assert!(child.status.success(), "{child:?}");
        assert!(String::from_utf8_lossy(&child.stdout).contains("1 passed"));
    }

    fn activate(msg: u32, sender: HWND, target: Endpoint) -> bool {
        if !has_class(target.hwnd, CLASS) || peer_pid(target.hwnd) != Some(target.pid) {
            return false;
        }
        let mut id = windows_sys::core::GUID::default();
        // SAFETY: writable GUID, used only for this one exchange.
        if unsafe { CoCreateGuid(&mut id) } < 0 {
            return false;
        }
        let nonce = u64::from_le_bytes(id.data4) as LPARAM;
        PENDING.set(Some((sender, target, nonce)));
        let accepted = send_confirmed(target.hwnd, msg, sender, nonce);
        let confirmed = PENDING.take().is_none();
        accepted && confirmed
    }

    fn start_instance() -> io::Result<bool> {
        // SAFETY: NUL-terminated name shared by both ends of the handshake.
        let msg = unsafe { RegisterWindowMessageW(wide(SHOW_MSG).as_ptr()) };
        if msg == 0 {
            return Err(io::Error::last_os_error());
        }
        // Publish the actual tray window as part of taking the lock. A
        // secondary uses its own temporary window for the challenge.
        let hwnd = create_window(ptr::null_mut())?;
        match instance::acquire(hwnd, |target| activate(msg, hwnd, target)) {
            Ok(Launch::Primary(guard)) => {
                PRIMARY
                    .with(|p| p.set((guard, msg, hwnd)))
                    .map_err(|_| io::Error::other("Instancia ya iniciada"))?;
                Ok(false)
            }
            outcome => {
                // SAFETY: the temporary window belongs to this thread.
                unsafe { DestroyWindow(hwnd) };
                // A confirmed foreign lock owner must not prevent startup.
                outcome.map(|launch| matches!(launch, Launch::Activated))
            }
        }
    }

    /// Only an acknowledged activation is a successful secondary launch.
    pub fn signal_running_instance() -> bool {
        start_instance().unwrap_or_else(|err| {
            // The release binary has no console. A genuine instance that
            // did not acknowledge the request is an explicit failure.
            let text = wide(&tf!("No se pudo iniciar DisCol.\n{}", err));
            // SAFETY: both NUL-terminated strings live through the call.
            unsafe {
                MessageBoxW(
                    ptr::null_mut(),
                    text.as_ptr(),
                    wide(TIP).as_ptr(),
                    MB_ICONERROR,
                )
            };
            std::process::exit(1)
        })
    }

    fn delete_icon(hwnd: HWND, id: u32) {
        let mut nid = base(hwnd);
        nid.uID = id;
        // SAFETY: nid is initialized and remains live throughout the call.
        unsafe { Shell_NotifyIconW(NIM_DELETE, &nid) };
    }

    pub fn dismiss_balloons() {
        let active = TRAY.with(|t| {
            let tray = t.borrow();
            let inner = tray.as_ref()?;
            let live = std::mem::take(&mut inner.balloons.borrow_mut().live);
            Some((inner.hwnd, live))
        });
        if let Some((hwnd, live)) = active {
            for (id, _) in live {
                delete_icon(hwnd, id);
                BALLOON_IDS.forget(id);
            }
        }
    }

    /// The shell identifies the icon, not the text of a balloon. A distinct
    /// hidden registration per notification keeps one visible tray icon and
    /// lets a delayed click find its original destination.
    /// `sound`: with the Windows sound, unless the user turned it off.
    pub fn balloon_for(title: &str, body: &str, sound: bool, on_click: impl FnOnce() + 'static) {
        TRAY.with(|t| {
            let t = t.borrow();
            let Some(inner) = t.as_ref().filter(|i| i.added.get()) else {
                return;
            };
            let Some(id) = BALLOON_IDS.reserve(random_id) else {
                return;
            };
            let mut nid = base(inner.hwnd);
            nid.uID = id;
            nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_STATE | NIF_INFO;
            nid.uCallbackMessage = BALLOON_CALLBACK;
            nid.hIcon = inner.icon;
            nid.dwState = NIS_HIDDEN;
            nid.dwStateMask = NIS_HIDDEN;
            // The app's own 32×32 icon in the balloon; silent if the user said so.
            nid.hBalloonIcon = inner.icon;
            nid.dwInfoFlags = NIIF_USER | NIIF_LARGE_ICON | NIIF_RESPECT_QUIET_TIME;
            if !sound || !crate::notify::prefs().sound {
                nid.dwInfoFlags |= NIIF_NOSOUND;
            }
            fill_wide(&mut nid.szInfoTitle, title);
            fill_wide(&mut nid.szInfo, if body.is_empty() { " " } else { body });
            // SAFETY: initialized data and valid handles. No mutable borrow
            // of the routing table spans a call into the shell.
            let added = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) } != 0;
            let retired = inner
                .balloons
                .borrow_mut()
                .finish(id, added, Box::new(on_click));
            if let Some(old) = retired {
                delete_icon(inner.hwnd, old);
                BALLOON_IDS.forget(old);
            }
            if !added {
                BALLOON_IDS.forget(id);
                eprintln!("tray: Windows no mostró la notificación");
            }
        });
    }

    /// Removes the icon and frees its window. Safe to call twice.
    pub fn remove() {
        delete_icon_now();
        let Some(inner) = TRAY.with(|t| t.borrow_mut().take()) else {
            return;
        };
        inner.retry.stop();
        // SAFETY: handles created by `install`, used once each.
        unsafe {
            DestroyWindow(inner.hwnd);
            if !inner.icon.is_null() {
                DestroyIcon(inner.icon);
            }
        }
    }
}

/// Title of the hidden window that owns the icon.
pub const TITLE: &str = "DisCol (bandeja)";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_panic_keeps_tray_icon() {
        assert_eq!(panic_action(true), PanicAction::Report);
    }

    #[test]
    fn panic_outside_decode_aborts() {
        assert_eq!(panic_action(false), PanicAction::RemoveIconAndAbort);
        assert_eq!(
            panic_action(crate::images::in_decode()),
            PanicAction::RemoveIconAndAbort
        );
    }

    fn note(ch: u64, t: &str) -> Note {
        Note {
            channel: ch,
            guild: None,
            author: 2,
            mentions: MessageMentions::default(),
            title: t.into(),
            body: "hola".into(),
        }
    }

    #[test]
    fn balloon_destinations_are_bound_at_registration_and_expire_with_the_session() {
        let mut q = BalloonQueue::default();
        let now = Instant::now();
        let Offer::Show(first) = q.offer(note(10, "A"), now) else {
            panic!("first balloon should be ready");
        };
        let destination = |channel| Destination {
            generation: 1,
            channel,
        };
        let a = destination(first.channel);
        for channel in [20, 30] {
            assert!(matches!(q.offer(note(channel, "A"), now), Offer::Wait(_)));
        }
        let group = q.flush(now + BALLOON_GAP, |_| true).unwrap();
        let b = destination(group.channel);
        assert_eq!(b.live_channel(Some(1)), Some(30));
        assert_eq!(a.live_channel(Some(1)), Some(10));
        assert_eq!(destination(first.channel).live_channel(None), None);
        assert_eq!(destination(group.channel).live_channel(Some(2)), None);
    }

    #[test]
    fn identical_balloon_text_does_not_change_the_destination() {
        let mut q = BalloonQueue::default();
        let now = Instant::now();
        let mut register = |channel, at| {
            let Offer::Show(n) = q.offer(note(channel, "Llamada entrante"), at) else {
                panic!("balloon should be ready");
            };
            Destination {
                generation: 1,
                channel: n.channel,
            }
        };
        let first = register(10, now);
        let second = register(20, now + BALLOON_GAP);
        assert_eq!(second.live_channel(Some(1)), Some(20));
        assert_eq!(first.live_channel(Some(1)), Some(10));
    }

    #[test]
    fn flush_drops_only_the_focused_channel() {
        let mut q = BalloonQueue::default();
        let t0 = Instant::now();
        q.offer(note(1, "A"), t0);
        q.offer(note(2, "B"), t0);
        q.offer(note(3, "C"), t0);
        q.offer(note(5, "E"), t0);
        // The last note is in the focused channel 5: the rest still shows.
        let g = q.flush(t0 + BALLOON_GAP, |n| n.channel != 5).unwrap();
        assert_eq!(g.title, "2 mensajes nuevos");
        assert_eq!(g.body, "Último: C");
        assert_eq!(g.channel, 3);
        // Nothing left after the filter: no balloon.
        q.offer(note(5, "F"), t0 + BALLOON_GAP);
        assert_eq!(q.flush(t0 + 2 * BALLOON_GAP, |n| n.channel != 5), None);
    }

    #[test]
    fn first_balloon_shows_at_once() {
        let mut q = BalloonQueue::default();
        let t0 = Instant::now();
        assert_eq!(q.offer(note(1, "A"), t0), Offer::Show(note(1, "A")));
        // After the gap the next one shows directly too.
        let t1 = t0 + BALLOON_GAP;
        assert_eq!(q.offer(note(2, "B"), t1), Offer::Show(note(2, "B")));
    }

    #[test]
    fn burst_is_grouped() {
        let mut q = BalloonQueue::default();
        let t0 = Instant::now();
        assert!(matches!(q.offer(note(1, "A"), t0), Offer::Show(_)));
        let t = t0 + Duration::from_millis(500);
        assert_eq!(
            q.offer(note(2, "B"), t),
            Offer::Wait(Duration::from_millis(1500))
        );
        assert!(matches!(
            q.offer(note(3, "C · #general"), t),
            Offer::Wait(_)
        ));
        let g = q
            .flush(t0 + BALLOON_GAP, |_| true)
            .expect("grouped balloon");
        assert_eq!(g.title, "2 mensajes nuevos");
        assert_eq!(g.body, "Último: C · #general");
        assert_eq!(g.channel, 3);
        assert_eq!(q.flush(t0 + BALLOON_GAP, |_| true), None);
        // The flush counts as a balloon: the next one waits again.
        let t2 = t0 + BALLOON_GAP + Duration::from_millis(100);
        assert!(matches!(q.offer(note(4, "D"), t2), Offer::Wait(_)));
    }

    #[test]
    fn same_channel_waits_for_its_own_gap() {
        let mut q = BalloonQueue::default();
        let t0 = Instant::now();
        assert!(matches!(q.offer(note(1, "A"), t0), Offer::Show(_)));
        // Past the global gap, another channel shows at once...
        let t1 = t0 + BALLOON_GAP;
        assert!(matches!(q.offer(note(2, "B"), t1), Offer::Show(_)));
        // ...but channel 1 waits until its 6 s are over.
        let t2 = t0 + 2 * BALLOON_GAP;
        assert_eq!(
            q.offer(note(1, "A2"), t2),
            Offer::Wait(CHANNEL_GAP - 2 * BALLOON_GAP)
        );
        let g = q.flush(t0 + CHANNEL_GAP, |_| true).expect("held note");
        assert_eq!(g, note(1, "A2"));
        // The flush restarts channel 1's gap; after it, it shows again.
        let t3 = t0 + CHANNEL_GAP + BALLOON_GAP;
        assert_eq!(
            q.offer(note(1, "A3"), t3),
            Offer::Wait(CHANNEL_GAP - BALLOON_GAP)
        );
        let t4 = t0 + 2 * CHANNEL_GAP;
        assert_eq!(q.flush(t4, |_| true), Some(note(1, "A3")));
        assert!(matches!(
            q.offer(note(1, "A4"), t4 + CHANNEL_GAP),
            Offer::Show(_)
        ));
    }

    #[test]
    fn single_held_note_keeps_its_text() {
        let mut q = BalloonQueue::default();
        let t0 = Instant::now();
        q.offer(note(1, "A"), t0);
        q.offer(note(2, "B"), t0 + Duration::from_millis(10));
        assert_eq!(q.flush(t0 + BALLOON_GAP, |_| true), Some(note(2, "B")));
    }

    #[test]
    fn icon_add_is_retried_six_times() {
        let mut r = AddRetry::default();
        let tries = std::iter::from_fn(|| r.take().then_some(())).count();
        assert_eq!(tries, 6);
        assert!(!r.take());
        assert_eq!(ADD_RETRY_EVERY, Duration::from_secs(5));
    }

    #[test]
    fn wide_strings_are_cut_and_terminated() {
        let mut b = [1u16; 5];
        fill_wide(&mut b, "abcdefgh");
        assert_eq!(b, [97, 98, 99, 100, 0]);
        let mut b = [1u16; 4];
        // A surrogate pair never gets split.
        fill_wide(&mut b, "ab😀");
        assert_eq!(&b[..3], &[97, 98, 0]);
    }
}
