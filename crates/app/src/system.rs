//! Small Windows queries done once at start-up.

/// Whether the app must stay still because Windows asks for it. The user
/// can overrule Windows for this app only (`prefs::always_animate`).
pub fn reduce_motion() -> bool {
    windows_still() && !crate::prefs::get().always_animate
}

/// `true` when Windows has client-area animations turned off
/// (Settings > Accessibility > Visual effects > Animation effects).
#[cfg(windows)]
pub fn windows_still() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW,
    };
    let mut enabled: i32 = 1;
    // SAFETY: SPI_GETCLIENTAREAANIMATION writes one BOOL to `pvparam`.
    let ok = unsafe {
        SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut enabled).cast(), 0)
    };
    ok != 0 && enabled == 0
}

#[cfg(not(windows))]
pub fn windows_still() -> bool {
    false
}

/// Opens `url` with the system's default browser. The caller checks the
/// scheme first (`ui::web_url_ok`): only http and https get here.
/// `ShellExecuteW` can take seconds (browser start, shell hooks): it runs
/// on a short-lived thread so Slint never waits for it (I4).
#[cfg(windows)]
pub fn open_url(url: &str) {
    let url = url.to_owned();
    let _ = std::thread::Builder::new()
        .name("abrir-enlace".into())
        .stack_size(256 * 1024)
        .spawn(move || shell_open(&url));
}

#[cfg(windows)]
fn shell_open(url: &str) {
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    };
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let (verb, target) = (wide("open"), wide(url));
    // SAFETY: ShellExecute wants COM on its thread (documented); balanced
    // by CoUninitialize below when it succeeded.
    let com = unsafe {
        CoInitializeEx(
            std::ptr::null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        )
    };
    // SAFETY: both strings are NUL-terminated UTF-16 that outlive the call;
    // the other pointers may be null.
    unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if com >= 0 {
        // SAFETY: pairs with the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    }
}

#[cfg(not(windows))]
pub fn open_url(_url: &str) {}

/// Native handle of a Slint window (`None` while it has no native window,
/// e.g. hidden).
#[cfg(windows)]
pub fn native_hwnd(w: &slint::Window) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match w.window_handle().window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
        _ => None,
    }
}

/// Windows 11: esquinas redondas y borde de `color`; en versiones anteriores
/// no hace nada.
#[cfg(windows)]
pub fn round_window(hwnd: isize, color: slint::Color) {
    use windows_sys::Win32::Graphics::Dwm::{
        DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
    };
    let border = u32::from_le_bytes([color.red(), color.green(), color.blue(), 0]);
    for (what, value) in [
        (DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND as u32),
        (DWMWA_BORDER_COLOR, border),
    ] {
        // SAFETY: ventana nuestra y un valor de 4 bytes vivo en la llamada.
        unsafe {
            DwmSetWindowAttribute(hwnd as _, what as u32, (&raw const value).cast(), 4);
        }
    }
}

#[cfg(not(windows))]
pub fn round_window(_hwnd: isize, _color: slint::Color) {}

#[cfg(not(windows))]
pub fn native_hwnd(_w: &slint::Window) -> Option<isize> {
    None
}

#[cfg(windows)]
thread_local! {
    static OPENING_BALLOON: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Restoring a window can give it foreground status synchronously. That
/// alone must not acknowledge a channel, including for an automatic channel
/// selected on the way. Normal view updates check focus again after return.
#[cfg(windows)]
pub(crate) fn open_from_balloon(navigate: impl FnOnce()) {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            OPENING_BALLOON.set(self.0);
        }
    }
    let _restore = Restore(OPENING_BALLOON.replace(true));
    navigate();
}

#[cfg(windows)]
fn view_has_focus(hwnd: Option<isize>, foreground: isize) -> bool {
    !OPENING_BALLOON.get() && foreground != 0 && hwnd == Some(foreground)
}

/// Whether the main view has focus for normal interaction. Tray menus
/// and the synchronous part of a balloon click do not count.
#[cfg(windows)]
pub fn is_foreground(hwnd: Option<isize>) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    // SAFETY: no arguments.
    let fg = unsafe { GetForegroundWindow() };
    view_has_focus(hwnd, fg as isize)
}

#[cfg(windows)]
#[test]
fn balloon_navigation_defers_ack_until_the_normal_focused_view() {
    let focused =
        |visible, fg| crate::ui::focused_channel(visible, view_has_focus(Some(10), fg), Some(42));
    assert_eq!(focused(true, 10), Some(42));
    open_from_balloon(|| {
        assert_eq!(focused(true, 10), None);
        open_from_balloon(|| assert_eq!(focused(true, 10), None));
        assert_eq!(focused(true, 10), None);
    });
    assert_eq!(focused(false, 10), None);
    assert_eq!(focused(true, 22), None);
    assert_eq!(focused(true, 10), Some(42));
}

#[cfg(not(windows))]
pub fn is_foreground(_hwnd: Option<isize>) -> bool {
    true
}

/// Restores `hwnd` if minimized and brings it to the front.
#[cfg(windows)]
pub fn bring_to_front(hwnd: isize) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindow,
    };
    let h = hwnd as windows_sys::Win32::Foundation::HWND;
    // SAFETY: `h` is a window of this process; the calls tolerate a stale
    // handle.
    unsafe {
        if IsIconic(h) != 0 {
            ShowWindow(h, SW_RESTORE);
        }
        SetForegroundWindow(h);
    }
}

#[cfg(not(windows))]
pub fn bring_to_front(_hwnd: isize) {}

// Not in the windows-sys features this crate enables; plain kernel32 and
// user32 exports with stable signatures.
#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetProcessHeap() -> *mut core::ffi::c_void;
    fn HeapCompact(heap: *mut core::ffi::c_void, flags: u32) -> usize;
    fn HeapSetInformation(
        heap: *mut core::ffi::c_void,
        class: u32,
        info: *const core::ffi::c_void,
        len: usize,
    ) -> i32;
}

#[cfg(windows)]
type WinEventProc = unsafe extern "system" fn(isize, u32, isize, i32, i32, u32, u32);

#[cfg(windows)]
#[link(name = "user32")]
unsafe extern "system" {
    fn SetWinEventHook(
        event_min: u32,
        event_max: u32,
        module: isize,
        callback: Option<WinEventProc>,
        process: u32,
        thread: u32,
        flags: u32,
    ) -> isize;
}

/// Gives memory back to Windows: first the free blocks of the process
/// heap (they stop counting as private memory), then every page of the
/// working set that Windows can take. Pages come back on demand, so the
/// cost is a few soft faults on the next frame.
/// Used after hiding into the tray, after minimizing and once the
/// start-up burst (READY, first history, first pictures) is over.
#[cfg(windows)]
pub fn trim_working_set() {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
    // SAFETY: the process heap handle is always valid; `compact_heap` only
    // coalesces and decommits free blocks. (usize::MAX, usize::MAX) on the
    // current process means "remove as many pages as possible"; no
    // pointers involved.
    unsafe {
        compact_heap();
        SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

#[cfg(not(windows))]
pub fn trim_working_set() {}

/// Only the first half of [`trim_working_set`]: the free blocks of the
/// heap stop counting as private memory; the pages in use stay.
#[cfg(windows)]
pub fn compact_heap() {
    /// `HeapOptimizeResources`: also the blocks each heap keeps at hand
    /// for its next allocations.
    const OPTIMIZE_RESOURCES: u32 = 3;
    // HEAP_OPTIMIZE_RESOURCES_INFORMATION: version 1, no flags.
    let info: [u32; 2] = [1, 0];
    // SAFETY: as in `trim_working_set`; `info` outlives the call, and no
    // heap at all means every heap of the process.
    unsafe {
        HeapSetInformation(
            core::ptr::null_mut(),
            OPTIMIZE_RESOURCES,
            info.as_ptr().cast(),
            size_of_val(&info),
        );
        HeapCompact(GetProcessHeap(), 0);
    }
}

#[cfg(not(windows))]
pub fn compact_heap() {}

#[cfg(windows)]
#[test]
fn trim_hands_touched_pages_back() {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    fn working_set() -> usize {
        let mut c = PROCESS_MEMORY_COUNTERS::default();
        let len = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        // SAFETY: valid pseudo-handle; the output has exactly `len` bytes.
        assert_ne!(
            unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, len) },
            0
        );
        c.WorkingSetSize
    }
    // 64 MiB written page by page: all of it is in the working set.
    let block = vec![1u8; 64 << 20];
    let before = working_set();
    trim_working_set();
    let after = working_set();
    assert!(std::hint::black_box(&block)[12345] == 1);
    assert!(
        after + (32 << 20) < before,
        "trim left {after} of {before} bytes"
    );
}

/// When the start-up burst is over: READY, the first history and its
/// pictures have arrived and their buffers are free again.
pub const STARTUP_TRIM: std::time::Duration = std::time::Duration::from_secs(15);
/// Wait after a minimize before trimming (the minimize animation and the
/// last frame are done by then).
pub const MINIMIZE_TRIM: std::time::Duration = std::time::Duration::from_secs(1);

/// Trims once after start-up and after every minimize of one of this
/// process's windows. Event driven: nothing polls while the app rests.
/// Call on the UI thread, inside the Slint event loop.
pub fn start_memory_care() {
    slint::Timer::single_shot(STARTUP_TRIM, trim_working_set);
    watch_minimize();
    watch_foreground();
}

/// First line of `main`, before any window or thread exists.
///
/// A window hidden into the tray is destroyed with its pixel buffer
/// (width × height × 4 bytes of private memory: 3 MB at 1100×700, 7 MB
/// at 1700×1000, 15 MB at 2560×1440) and Slint rebuilds it on show.
/// [`remember_window`], [`before_show`] and [`after_show`] keep its size
/// and its maximized state.
///
/// DAVE (openmls) spreads the keys of a call over rayon, whose pool starts
/// one thread per core at the first call and keeps them until the process
/// ends: 16 idle threads and their stacks for keys of a few people. One is
/// enough.
pub fn prepare_process() {
    // SAFETY: called before any other thread exists, so nothing reads the
    // environment at the same time.
    unsafe {
        std::env::set_var("SLINT_DESTROY_WINDOW_ON_HIDE", "1");
        std::env::set_var("RAYON_NUM_THREADS", "1");
    }
}

thread_local! {
    /// Size and maximized state of the main window when it hid.
    static HIDDEN_AS: std::cell::Cell<Option<(slint::PhysicalSize, bool)>> =
        const { std::cell::Cell::new(None) };
}

/// Just before the main window hides into the tray.
pub fn remember_window(w: &slint::Window) {
    let size = w.size();
    if size.width > 0 && size.height > 0 {
        HIDDEN_AS.set(Some((size, w.is_maximized())));
    }
}

/// Just before the main window shows again. Slint creates a rebuilt
/// window at the preferred size of the .slint file unless a size was
/// set: this gives it back the size the user left.
pub fn before_show(w: &slint::Window) {
    if let Some((size, _)) = HIDDEN_AS.get() {
        w.set_size(size);
    }
}

/// Just after the main window shows again: maximized back if it was.
/// Slint still believes it is maximized and would skip a plain
/// `set_maximized(true)`: the state goes down first so the second call
/// reaches the new window.
pub fn after_show(w: &slint::Window) {
    if let Some((_, true)) = HIDDEN_AS.take() {
        w.set_maximized(false);
        w.set_maximized(true);
    }
}

/// Another app in front this long: hand the pages back once. Returning
/// costs a few soft faults (the pages are still in RAM, on standby).
pub const BLUR_TRIM: std::time::Duration = std::time::Duration::from_secs(30);

/// What a foreground change does to the away state: `(away, start)`,
/// where `start` arms the [`BLUR_TRIM`] timer. One trim per departure,
/// never a trim every time focus moves between other apps.
fn blur_step(away: bool, ours: bool) -> (bool, bool) {
    match (away, ours) {
        (_, true) => (false, false),
        (false, false) => (true, true),
        (true, false) => (true, false),
    }
}

#[test]
fn blur_trims_once_per_departure() {
    assert_eq!(blur_step(false, false), (true, true));
    // Still away, focus moving between other apps: no new timer.
    assert_eq!(blur_step(true, false), (true, false));
    // Back in DisCol: the timer stops (`start` false and not away).
    assert_eq!(blur_step(true, true), (false, false));
    assert_eq!(blur_step(false, true), (false, false));
}

#[cfg(windows)]
fn is_ours(hwnd: isize) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    let mut pid = 0u32;
    // SAFETY: tolerates a stale or null handle (returns 0, pid stays 0).
    unsafe { GetWindowThreadProcessId(hwnd as _, &mut pid) };
    pid == std::process::id()
}

/// Foreground changes of every window (only the notification, no input
/// is read or sent). Out-of-context: runs on the UI thread.
#[cfg(windows)]
fn watch_foreground() {
    const EVENT_SYSTEM_FOREGROUND: u32 = 0x0003;
    const WINEVENT_OUTOFCONTEXT: u32 = 0;
    thread_local! {
        static AWAY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        static TIMER: slint::Timer = slint::Timer::default();
    }

    unsafe extern "system" fn on_foreground(
        _hook: isize,
        _event: u32,
        hwnd: isize,
        _object: i32,
        _child: i32,
        _thread: u32,
        _time: u32,
    ) {
        let ours = is_ours(hwnd);
        let (away, start) = blur_step(AWAY.get(), ours);
        AWAY.set(away);
        TIMER.with(|t| {
            if ours {
                t.stop();
            } else if start {
                t.start(slint::TimerMode::SingleShot, BLUR_TRIM, || {
                    use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
                    // SAFETY: no arguments.
                    // «Desactivar optimización en segundo plano» (plugins).
                    if !is_ours(unsafe { GetForegroundWindow() } as isize)
                        && !crate::plugins::no_trim()
                    {
                        trim_working_set();
                    }
                });
            }
        });
    }

    // SAFETY: as in `watch_minimize`.
    unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            0,
            Some(on_foreground),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        );
    }
}

#[cfg(not(windows))]
fn watch_foreground() {}

/// Minimize notifications for this process only. The hook is
/// out-of-context: Windows delivers it through this thread's message
/// loop (winit's), so the callback runs on the UI thread.
#[cfg(windows)]
fn watch_minimize() {
    const EVENT_SYSTEM_MINIMIZESTART: u32 = 0x0016;
    const WINEVENT_OUTOFCONTEXT: u32 = 0;
    const OBJID_WINDOW: i32 = 0;

    unsafe extern "system" fn on_minimize(
        _hook: isize,
        _event: u32,
        hwnd: isize,
        object: i32,
        _child: i32,
        _thread: u32,
        _time: u32,
    ) {
        if object != OBJID_WINDOW {
            return;
        }
        slint::Timer::single_shot(MINIMIZE_TRIM, move || {
            use windows_sys::Win32::UI::WindowsAndMessaging::IsIconic;
            // SAFETY: IsIconic tolerates a stale handle.
            if unsafe { IsIconic(hwnd as _) } != 0 && !crate::plugins::no_trim() {
                trim_working_set();
            }
        });
    }

    // SAFETY: plain registration; the callback is a `'static` function and
    // the hook lives as long as the process (Windows removes it on exit).
    unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_MINIMIZESTART,
            EVENT_SYSTEM_MINIMIZESTART,
            0,
            Some(on_minimize),
            std::process::id(),
            0,
            WINEVENT_OUTOFCONTEXT,
        );
    }
}

#[cfg(not(windows))]
fn watch_minimize() {}

/// Current offset of local time from UTC, in minutes (UTC+1 → 60).
#[cfg(windows)]
pub fn utc_offset_minutes() -> i32 {
    use windows_sys::Win32::System::Time::{
        GetTimeZoneInformation, TIME_ZONE_ID_INVALID, TIME_ZONE_INFORMATION,
    };
    const TIME_ZONE_ID_DAYLIGHT: u32 = 2;
    // SAFETY: plain C struct; all-zero is a valid value.
    let mut tz: TIME_ZONE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: `tz` is a valid out pointer for the call.
    let id = unsafe { GetTimeZoneInformation(&mut tz) };
    if id == TIME_ZONE_ID_INVALID {
        return 0;
    }
    let extra = if id == TIME_ZONE_ID_DAYLIGHT {
        tz.DaylightBias
    } else {
        tz.StandardBias
    };
    // Windows: UTC = local + bias.
    -(tz.Bias + extra)
}

#[cfg(not(windows))]
pub fn utc_offset_minutes() -> i32 {
    0
}

/// Per-user single instance. Only the primary holds the exclusive data stream.
#[cfg(windows)]
pub(crate) mod instance {
    use std::ffi::OsString;
    use std::fs::{File, OpenOptions};
    use std::io::{self, Read, Write};
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::path::{Path, PathBuf};
    use std::ptr;
    use std::time::{Duration, Instant};

    use windows_sys::Wdk::Storage::FileSystem::{
        FileProcessIdsUsingFileInformation, NtQueryInformationFile,
    };
    use windows_sys::Win32::Foundation::{
        ERROR_ALREADY_EXISTS, ERROR_INVALID_FUNCTION, ERROR_INVALID_NAME, ERROR_NOT_SUPPORTED,
        ERROR_SHARING_VIOLATION, HANDLE, HWND, NTSTATUS, STATUS_BUFFER_OVERFLOW,
        STATUS_BUFFER_TOO_SMALL, STATUS_INVALID_DEVICE_REQUEST, STATUS_INVALID_INFO_CLASS,
        STATUS_NOT_SUPPORTED,
    };
    use windows_sys::Win32::Security::{
        ACL, ACL_REVISION, AddAccessAllowedAceEx, CONTAINER_INHERIT_ACE, CreateWellKnownSid,
        DACL_SECURITY_INFORMATION, GetLengthSid, GetSidSubAuthority, GetSidSubAuthorityCount,
        GetTokenInformation, InitializeAcl, InitializeSecurityDescriptor, OBJECT_INHERIT_ACE,
        PROTECTED_DACL_SECURITY_INFORMATION, PSID, SE_DACL_PROTECTED, SECURITY_ATTRIBUTES,
        SECURITY_DESCRIPTOR, SECURITY_MAX_SID_SIZE, SetKernelObjectSecurity,
        SetSecurityDescriptorControl, SetSecurityDescriptorDacl, TOKEN_MANDATORY_LABEL,
        TOKEN_QUERY, TOKEN_USER, TokenIntegrityLevel, TokenUser, WinLocalSystemSid,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, CreateDirectoryW, FILE_ALL_ACCESS,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileInformationByHandle,
        GetVolumeInformationByHandleW, WRITE_DAC,
    };
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
    use windows_sys::Win32::System::SystemServices::{
        FILE_NAMED_STREAMS, SECURITY_DESCRIPTOR_REVISION,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;

    struct Identity {
        // DWORD-aligned copy independent of the token handle.
        sid: Vec<u32>,
        integrity: u32,
    }

    impl Identity {
        fn read(process: HANDLE) -> io::Result<Self> {
            let mut token = ptr::null_mut();
            // SAFETY: process is live and token is a writable handle slot.
            if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: OpenProcessToken transferred ownership on success.
            let token = unsafe { OwnedHandle::from_raw_handle(token) };
            let mut buffer = [0usize; 32];
            let mut query = |class| -> io::Result<*const usize> {
                let mut len = 0;
                // SAFETY: aligned for TOKEN_USER and TOKEN_MANDATORY_LABEL,
                // with room for either header and a maximum-size SID.
                if unsafe {
                    GetTokenInformation(
                        token.as_raw_handle(),
                        class,
                        buffer.as_mut_ptr().cast(),
                        size_of_val(&buffer) as u32,
                        &mut len,
                    )
                } == 0
                {
                    return Err(io::Error::last_os_error());
                }
                Ok(buffer.as_ptr())
            };
            // SAFETY: TokenUser returns a DWORD-aligned SID within buffer.
            // Copy all its DWORDs before reusing the storage for the label.
            let sid = unsafe {
                let sid = (*query(TokenUser)?.cast::<TOKEN_USER>()).User.Sid;
                let words = GetLengthSid(sid) as usize / size_of::<u32>();
                std::slice::from_raw_parts(sid.cast(), words).to_vec()
            };
            // SAFETY: the label SID is valid until buffer goes out of scope.
            // Check the subauthority count before reading its final RID.
            let integrity = unsafe {
                let label = (*query(TokenIntegrityLevel)?.cast::<TOKEN_MANDATORY_LABEL>())
                    .Label
                    .Sid;
                let count = *GetSidSubAuthorityCount(label);
                if count == 0 {
                    return Err(io::Error::other("Etiqueta de integridad sin RID"));
                }
                *GetSidSubAuthority(label, u32::from(count - 1))
            };
            Ok(Self { sid, integrity })
        }

        fn accepts(&self, peer: &Self) -> bool {
            self.sid == peer.sid && peer.integrity >= self.integrity
        }

        fn with_dacl<T>(
            &self,
            use_sd: impl FnOnce(&SECURITY_DESCRIPTOR) -> io::Result<T>,
        ) -> io::Result<T> {
            let mut system = [0u32; SECURITY_MAX_SID_SIZE as usize / size_of::<u32>()];
            let mut system_len = size_of_val(&system) as u32;
            let mut storage = [0u32; 48];
            let acl = storage.as_mut_ptr().cast::<ACL>();
            let mut descriptor = SECURITY_DESCRIPTOR::default();
            let sd = (&raw mut descriptor).cast();
            let sid: PSID = self.sid.as_ptr().cast_mut().cast();
            let inherit = OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE;
            // SAFETY: DWORD-aligned storage fits the ACL and two ACEs with maximum-size
            // SIDs. Each ACE copies its live SID. The ACL outlives the descriptor's use.
            let ok = unsafe {
                CreateWellKnownSid(
                    WinLocalSystemSid,
                    ptr::null_mut(),
                    system.as_mut_ptr().cast(),
                    &mut system_len,
                ) != 0
                    && InitializeAcl(acl, size_of_val(&storage) as u32, ACL_REVISION) != 0
                    && AddAccessAllowedAceEx(acl, ACL_REVISION, inherit, FILE_ALL_ACCESS, sid) != 0
                    && AddAccessAllowedAceEx(
                        acl,
                        ACL_REVISION,
                        inherit,
                        FILE_ALL_ACCESS,
                        system.as_mut_ptr().cast(),
                    ) != 0
                    && InitializeSecurityDescriptor(sd, SECURITY_DESCRIPTOR_REVISION) != 0
                    && SetSecurityDescriptorDacl(sd, 1, acl, 0) != 0
                    && SetSecurityDescriptorControl(sd, SE_DACL_PROTECTED, SE_DACL_PROTECTED) != 0
            };
            if !ok {
                return Err(io::Error::last_os_error());
            }
            use_sd(&descriptor)
        }

        fn private_directory(&self, path: &Path) -> io::Result<File> {
            self.with_dacl(|descriptor| {
                let name: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
                let sd = ptr::from_ref(descriptor).cast_mut().cast();
                let attrs = SECURITY_ATTRIBUTES {
                    nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                    lpSecurityDescriptor: sd,
                    bInheritHandle: 0,
                };
                // SAFETY: NUL-terminated path and live security attributes.
                if unsafe { CreateDirectoryW(name.as_ptr(), &attrs) } == 0 {
                    let err = io::Error::last_os_error();
                    if err.raw_os_error() != Some(ERROR_ALREADY_EXISTS as i32) {
                        return Err(err);
                    }
                }
                // Also secure a pre-existing settings directory. Pin the actual
                // directory while opening the lock and never follow a junction.
                let dir = OpenOptions::new()
                    .access_mode(FILE_READ_ATTRIBUTES | WRITE_DAC)
                    .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                    .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                    .open(path)?;
                let meta = dir.metadata()?;
                if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                    return Err(io::Error::other("Directorio de instancia no válido"));
                }
                // SAFETY: dir owns a live handle and with_dacl keeps the ACL alive.
                if unsafe {
                    SetKernelObjectSecurity(
                        dir.as_raw_handle(),
                        DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                        sd,
                    )
                } == 0
                {
                    return Err(io::Error::last_os_error());
                }
                Ok(dir)
            })
        }
    }

    fn process(pid: u32) -> io::Result<OwnedHandle> {
        // SAFETY: scalar arguments. On success OpenProcess returns a new handle.
        let other = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if other.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the non-null handle is exclusively owned by this function.
        Ok(unsafe { OwnedHandle::from_raw_handle(other) })
    }

    #[derive(Debug, Eq, PartialEq)]
    struct FileId {
        volume: u32,
        index: u64,
    }

    fn file_id(path: &Path) -> io::Result<FileId> {
        let file = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .open(path)?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: the file owns the handle and info is writable for the whole call.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(FileId {
            volume: info.dwVolumeSerialNumber,
            index: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        })
    }

    fn image(process: HANDLE) -> io::Result<FileId> {
        let mut path = vec![0; 32768];
        let mut len = path.len() as u32;
        // SAFETY: len is in UTF-16 units and the buffer is writable.
        if unsafe { QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut len) } == 0 {
            return Err(io::Error::last_os_error());
        }
        file_id(Path::new(&OsString::from_wide(&path[..len as usize])))
    }

    struct Peer {
        user: Identity,
        image: FileId,
    }

    impl Peer {
        fn current() -> io::Result<Self> {
            // SAFETY: no arguments. The pseudo-handle needs no close.
            let this = unsafe { GetCurrentProcess() };
            Ok(Self {
                user: Identity::read(this)?,
                image: image(this)?,
            })
        }

        fn accepts(&self, other: &OwnedHandle) -> bool {
            let handle = other.as_raw_handle();
            Identity::read(handle).is_ok_and(|user| self.user.accepts(&user))
                && image(handle).is_ok_and(|id| self.image == id)
        }
    }

    /// Never grant foreground rights based on a window class or a claimed PID.
    pub fn peer_pid(hwnd: HWND) -> Option<u32> {
        let mut pid = 0;
        // SAFETY: Windows validates the HWND and pid is a valid out pointer.
        if unsafe { GetWindowThreadProcessId(hwnd, &mut pid) } == 0 || pid == 0 {
            return None;
        }
        let other = process(pid).ok()?;
        if !Peer::current().ok()?.accepts(&other) {
            return None;
        }
        let mut check = 0;
        // SAFETY: Windows validates the HWND and check is a valid out pointer.
        unsafe { GetWindowThreadProcessId(hwnd, &mut check) };
        (check == pid).then_some(pid)
    }

    #[repr(C)]
    #[derive(Default)]
    struct ProcessIds {
        count: u32,
        ids: [usize; 32],
    }

    #[derive(Debug, Eq, PartialEq)]
    enum Holder {
        Peer(u32),
        Retry,
        Unlocked,
    }

    fn select_holder(
        code: NTSTATUS,
        result: &ProcessIds,
        accepts: impl Fn(u32) -> bool,
    ) -> io::Result<Holder> {
        // A partial list cannot establish uniqueness, even with one apparent match.
        if matches!(
            code,
            STATUS_BUFFER_OVERFLOW
                | STATUS_BUFFER_TOO_SMALL
                | STATUS_INVALID_DEVICE_REQUEST
                | STATUS_INVALID_INFO_CLASS
                | STATUS_NOT_SUPPORTED
        ) {
            return Ok(Holder::Unlocked);
        }
        if code < 0 {
            return Err(io::Error::other(format!("Consulta del bloqueo: {code:#x}")));
        }
        let Some(ids) = result.ids.get(..result.count as usize) else {
            return Ok(Holder::Unlocked);
        };
        if ids.is_empty() {
            // The owner closed its handle between the sharing violation and the query.
            return Ok(Holder::Retry);
        }
        let mut peers = ids
            .iter()
            .filter_map(|&id| u32::try_from(id).ok())
            .filter(|&pid| pid != 0 && accepts(pid));
        let Some(pid) = peers.next() else {
            return Ok(Holder::Unlocked);
        };
        if peers.any(|other| other != pid) {
            return Ok(Holder::Retry);
        }
        Ok(Holder::Peer(pid))
    }

    /// Query through a metadata handle. Other processes can also hold such
    /// handles, so only a unique verified peer is an activation candidate.
    fn holder(path: &Path, this: &Peer) -> io::Result<Holder> {
        let file = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let mut result = ProcessIds::default();
        let mut status = IO_STATUS_BLOCK::default();
        // SAFETY: synchronous handle and two writable outputs. FileProcessIdsUsingFileInformation
        // returns a ULONG count followed by a naturally aligned array of ULONG_PTRs.
        let code = unsafe {
            NtQueryInformationFile(
                file.as_raw_handle(),
                &mut status,
                (&raw mut result).cast(),
                size_of::<ProcessIds>() as u32,
                FileProcessIdsUsingFileInformation,
            )
        };
        select_holder(code, &result, |pid| {
            process(pid).is_ok_and(|other| this.accepts(&other))
        })
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct Endpoint {
        pub pid: u32,
        pub hwnd: HWND,
    }

    /// A named NTFS stream belongs to the same file, with the same security
    /// descriptor, but independent sharing checks. No unlock/relock window.
    fn endpoint_path(path: &Path) -> PathBuf {
        let mut stream = path.as_os_str().to_owned();
        stream.push(":primary");
        stream.into()
    }

    fn read_endpoint(path: &Path, holder: u32) -> Option<Endpoint> {
        let mut record = [0u8; 12];
        let mut stream = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(endpoint_path(path))
            .ok()?;
        stream.read_exact(&mut record).ok()?;
        let pid = u32::from_le_bytes(record[..4].try_into().ok()?);
        let hwnd = usize::try_from(u64::from_le_bytes(record[4..].try_into().ok()?)).ok()? as HWND;
        (pid == holder && peer_pid(hwnd) == Some(pid)).then_some(Endpoint { pid, hwnd })
    }

    pub struct Instance {
        // Rust drops fields in declaration order. Close the record before
        // another primary can acquire the lock and publish its own endpoint.
        _record: File,
        _lock: File,
    }

    pub enum Launch {
        Primary(Instance),
        Activated,
        Unlocked,
    }

    fn lock(path: &Path) -> io::Result<File> {
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::other("Archivo de instancia no válido"));
        }
        Ok(file)
    }

    fn publish(stream: &Path, hwnd: HWND) -> io::Result<File> {
        let mut record = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .share_mode(FILE_SHARE_READ)
            .open(stream)?;
        record.write_all(&std::process::id().to_le_bytes())?;
        record.write_all(&(hwnd as usize as u64).to_le_bytes())?;
        Ok(record)
    }

    fn unsupported_stream(err: &io::Error) -> bool {
        matches!(
            err.raw_os_error().map(|code| code as u32),
            Some(ERROR_INVALID_FUNCTION | ERROR_INVALID_NAME | ERROR_NOT_SUPPORTED)
        )
    }

    fn volume_flags(dir: &Path) -> io::Result<u32> {
        let dir = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(dir)?;
        let mut flags = 0;
        // SAFETY: live directory handle and writable flags. All unused buffers
        // are null with zero lengths.
        if unsafe {
            GetVolumeInformationByHandleW(
                dir.as_raw_handle(),
                ptr::null_mut(),
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut flags,
                ptr::null_mut(),
                0,
            )
        } == 0
        {
            let err = io::Error::last_os_error();
            if !unsupported_stream(&err) {
                return Err(err);
            }
            return Ok(0);
        }
        Ok(flags)
    }

    #[cfg(test)]
    pub(crate) fn acquire_test_lock(
        path: &Path,
        hwnd: HWND,
        activate: impl FnMut(Endpoint) -> bool,
    ) -> io::Result<Launch> {
        acquire_at(&Peer::current()?, path, hwnd, activate)
    }

    fn acquire_at(
        this: &Peer,
        path: &Path,
        hwnd: HWND,
        mut activate: impl FnMut(Endpoint) -> bool,
    ) -> io::Result<Launch> {
        let stream = endpoint_path(path);
        let busy = |e: &io::Error| e.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32);
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let blocked = match lock(path) {
                Ok(lock) => match publish(&stream, hwnd) {
                    Ok(record) => {
                        return Ok(Launch::Primary(Instance {
                            _record: record,
                            _lock: lock,
                        }));
                    }
                    Err(e) if busy(&e) => stream.as_path(),
                    Err(e) if unsupported_stream(&e) => return Ok(Launch::Unlocked),
                    Err(e) => return Err(e),
                },
                Err(e) if busy(&e) => path,
                Err(e) => return Err(e),
            };
            match holder(blocked, this)? {
                Holder::Unlocked => return Ok(Launch::Unlocked),
                Holder::Peer(pid) if blocked == path => {
                    if let Some(endpoint) = read_endpoint(path, pid)
                        && activate(endpoint)
                    {
                        return Ok(Launch::Activated);
                    }
                }
                Holder::Peer(_) | Holder::Retry => {}
            }
            if Instant::now() >= deadline {
                return Err(io::Error::other(
                    "La otra instancia no confirmó la activación.",
                ));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    pub fn acquire(hwnd: HWND, activate: impl FnMut(Endpoint) -> bool) -> io::Result<Launch> {
        let base = std::env::var_os("LOCALAPPDATA")
            .ok_or_else(|| io::Error::other("No se encontró LOCALAPPDATA"))?;
        let base = Path::new(&base);
        acquire_in(base, volume_flags(base)?, hwnd, activate)
    }

    fn acquire_in(
        base: &Path,
        flags: u32,
        hwnd: HWND,
        activate: impl FnMut(Endpoint) -> bool,
    ) -> io::Result<Launch> {
        // Check before creating the protected directory. A volume without
        // named streams may also lack support for persistent ACLs.
        if flags & FILE_NAMED_STREAMS == 0 {
            return Ok(Launch::Unlocked);
        }
        let path = base.join("DiscordLigero");
        let this = Peer::current()?;
        let _dir = this.user.private_directory(&path)?;
        acquire_at(&this, &path.join("instance.lock"), hwnd, activate)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows_sys::Win32::Security::{ACCESS_ALLOWED_ACE, EqualSid, GetAce, IsWellKnownSid};

        fn current() -> Identity {
            // SAFETY: no parameters, pseudo-handle valid throughout the test.
            Identity::read(unsafe { GetCurrentProcess() }).unwrap()
        }

        #[test]
        fn directory_dacl_inherits_only_the_current_user_and_system() {
            let user = current();
            user.with_dacl(|sd| {
                let mut ace = ptr::null_mut();
                assert_ne!(sd.Control & SE_DACL_PROTECTED, 0);
                assert!(!sd.Dacl.is_null());
                // SAFETY: with_dacl keeps the ACL and both ACEs live. Check
                // GetAce and the type before reading each access-allowed SID.
                unsafe {
                    assert_eq!((*sd.Dacl).AceCount, 2);
                    for i in 0..2 {
                        assert_ne!(GetAce(sd.Dacl, i, &mut ace), 0);
                        let allow = ace.cast::<ACCESS_ALLOWED_ACE>();
                        assert_eq!((*allow).Header.AceType, 0);
                        assert_eq!(
                            u32::from((*allow).Header.AceFlags),
                            OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE
                        );
                        assert_eq!((*allow).Mask, FILE_ALL_ACCESS);
                        let sid = (&raw mut (*allow).SidStart).cast();
                        if i == 0 {
                            assert_ne!(EqualSid(sid, user.sid.as_ptr().cast_mut().cast()), 0);
                        } else {
                            assert_ne!(IsWellKnownSid(sid, WinLocalSystemSid), 0);
                        }
                    }
                }
                Ok(())
            })
            .unwrap();
        }

        #[test]
        fn only_same_user_at_equal_or_higher_integrity_is_a_peer() {
            let this = current();
            let mut peer = current();
            assert!(this.accepts(&peer));
            peer.integrity += 1;
            assert!(this.accepts(&peer));
            peer.sid.push(0);
            assert!(!this.accepts(&peer));
            let mut lower = current();
            lower.integrity = 0;
            assert!(!this.accepts(&lower));
            assert_eq!(peer_pid(ptr::null_mut()), None);
        }

        #[test]
        fn image_identity_follows_hard_links_but_distinguishes_copies_and_volumes() {
            let path = std::env::temp_dir().join(format!("dl-image-{}.tmp", std::process::id()));
            let alias = path.with_extension("alias");
            let copy = path.with_extension("copy");
            File::create_new(&path).unwrap();
            std::fs::hard_link(&path, &alias).unwrap();
            std::fs::copy(&path, &copy).unwrap();
            let id = file_id(&path).unwrap();
            assert_eq!(id, file_id(&alias).unwrap());
            assert_ne!(id, file_id(&copy).unwrap());
            assert_ne!(
                id,
                FileId {
                    volume: id.volume ^ 1,
                    index: id.index
                }
            );
            for file in [path, alias, copy] {
                std::fs::remove_file(file).unwrap();
            }
        }

        #[test]
        fn same_image_with_an_unaccepted_identity_cannot_block_or_activate() {
            let path =
                std::env::temp_dir().join(format!("dl-identity-{}.lock", std::process::id()));
            let mut higher = Peer::current().unwrap();
            higher.user.integrity += 1;
            let mut other_user = Peer::current().unwrap();
            other_user.user.sid.push(0);
            for blocked in [&path, &endpoint_path(&path)] {
                let _lock = lock(blocked).unwrap();
                for caller in [&higher, &other_user] {
                    let result = acquire_at(caller, &path, ptr::null_mut(), |_| {
                        panic!("untrusted activation")
                    });
                    assert!(matches!(result.unwrap(), Launch::Unlocked));
                }
            }
            std::fs::remove_file(path).unwrap();
        }

        #[test]
        fn holder_requires_just_one_accepted_pid_after_filtering() {
            let mut list = ProcessIds::default();
            assert_eq!(select_holder(0, &list, |_| true).unwrap(), Holder::Retry);
            list.ids[..5].copy_from_slice(&[0, 14, 27, 32, 27]);
            list.count = 5;
            assert_eq!(
                select_holder(0, &list, |pid| pid == 27).unwrap(),
                Holder::Peer(27)
            );
            assert_eq!(select_holder(0, &list, |_| true).unwrap(), Holder::Retry);
            assert_eq!(
                select_holder(0, &list, |_| false).unwrap(),
                Holder::Unlocked
            );
        }

        #[test]
        fn incomplete_holder_lists_are_never_used_for_activation() {
            let mut list = ProcessIds {
                count: 1,
                ..Default::default()
            };
            list.ids[0] = 27;
            for code in [
                STATUS_BUFFER_OVERFLOW,
                STATUS_BUFFER_TOO_SMALL,
                STATUS_NOT_SUPPORTED,
            ] {
                assert_eq!(
                    select_holder(code, &list, |_| panic!("partial result")).unwrap(),
                    Holder::Unlocked
                );
            }
            list.count = list.ids.len() as u32 + 1;
            assert_eq!(
                select_holder(0, &list, |_| panic!("invalid count")).unwrap(),
                Holder::Unlocked
            );
        }

        #[test]
        fn missing_stream_support_skips_the_lock_and_private_directory() {
            let base = std::env::temp_dir().join(format!("dl-no-ads-{}", std::process::id()));
            let flags = volume_flags(&std::env::temp_dir()).unwrap() & !FILE_NAMED_STREAMS;
            let result = acquire_in(&base, flags, ptr::null_mut(), |_| {
                panic!("unexpected activation")
            });
            assert!(matches!(result.unwrap(), Launch::Unlocked));
            assert!(!base.exists());
            for code in [
                ERROR_INVALID_NAME,
                ERROR_NOT_SUPPORTED,
                ERROR_INVALID_FUNCTION,
            ] {
                assert!(unsupported_stream(&io::Error::from_raw_os_error(
                    code as i32
                )));
            }
            assert!(!unsupported_stream(&io::Error::from_raw_os_error(
                ERROR_SHARING_VIOLATION as i32
            )));
        }

        #[test]
        fn exclusive_lock_publishes_only_its_own_window_and_can_be_reacquired() {
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                CreateWindowExW, DestroyWindow, HWND_MESSAGE,
            };
            let path = std::env::temp_dir().join(format!("dl-lock-{}.lock", std::process::id()));
            // SAFETY: the built-in class name is NUL-terminated, other pointers optional.
            let hwnd = unsafe {
                CreateWindowExW(
                    0,
                    windows_sys::w!("STATIC"),
                    ptr::null(),
                    0,
                    0,
                    0,
                    0,
                    0,
                    HWND_MESSAGE,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null(),
                )
            };
            assert!(!hwnd.is_null());
            let first =
                acquire_test_lock(&path, hwnd, |_| panic!("unexpected activation")).unwrap();
            assert!(matches!(first, Launch::Primary(_)));
            let pid = std::process::id();
            assert_eq!(
                File::open(&path).unwrap_err().raw_os_error(),
                Some(ERROR_SHARING_VIOLATION as i32)
            );
            assert_eq!(
                holder(&path, &Peer::current().unwrap()).unwrap(),
                Holder::Peer(pid)
            );
            assert_eq!(read_endpoint(&path, pid + 1), None);
            assert!(matches!(
                acquire_test_lock(&path, ptr::null_mut(), |peer| peer
                    == Endpoint { pid, hwnd })
                .unwrap(),
                Launch::Activated
            ));
            // SAFETY: hwnd is owned by this thread and destroyed only once.
            unsafe { DestroyWindow(hwnd) };
            assert_eq!(read_endpoint(&path, pid), None);
            drop(first);
            drop(lock(&path).unwrap());
            std::fs::remove_file(path).unwrap();
        }

        #[test]
        fn a_different_executable_holding_the_lock_does_not_block_startup() {
            use std::process::{Command, Stdio};
            let path = std::env::temp_dir().join(format!("dl-foreign-{}.lock", std::process::id()));
            let sort =
                PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/sort.exe");
            for blocked in [&path, &endpoint_path(&path)] {
                // sort waits for EOF on its anonymous stdin pipe with the lock as stdout.
                let mut child = Command::new(&sort)
                    .stdin(Stdio::piped())
                    .stdout(lock(blocked).unwrap())
                    .spawn()
                    .unwrap();
                let result =
                    acquire_test_lock(&path, ptr::null_mut(), |_| panic!("foreign activation"));
                drop(child.stdin.take());
                child.wait().unwrap();
                assert!(matches!(result.unwrap(), Launch::Unlocked));
            }
            std::fs::remove_file(path).unwrap();
        }
    }
}
