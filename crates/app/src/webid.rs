//! Identity for tokens copied from the browser: DisCol presents itself as
//! Discord web in the user's default browser (Edge or Chrome, same major
//! version) with the web's current build number. A desktop identity on a
//! browser token makes Discord revoke it (2026-12-18).

use std::time::Duration;

use dl_core::identity::{self, BROWSER_MAJOR_FALLBACK, WEB_BUILD_FALLBACK};

/// Sets the process identity once, before the first request. Reads the
/// browser from the registry and the build number from discord.com/app;
/// any failure keeps the fallback values.
pub async fn init() {
    if identity::is_set() {
        return;
    }
    let (edge, major) = default_browser();
    let probe = identity::web(edge, major, WEB_BUILD_FALLBACK, "es-ES");
    let build = fetch_build(probe.user_agent)
        .await
        .unwrap_or(WEB_BUILD_FALLBACK);
    let _ = identity::set_current(identity::web(edge, major, build, "es-ES"));
}

/// `BUILD_NUMBER":"697750"` in the web app page.
pub fn parse_build(html: &str) -> Option<u32> {
    let rest = &html[html.find("BUILD_NUMBER\":\"")? + 15..];
    let end = rest.find('"')?;
    rest[..end].parse().ok().filter(|n| *n > 0)
}

async fn fetch_build(user_agent: &str) -> Option<u32> {
    let http = crate::tls::client()
        .user_agent(user_agent)
        .https_only(true)
        .redirect(reqwest::redirect::Policy::limited(3))
        .timeout(Duration::from_secs(6))
        .build()
        .ok()?;
    crate::guard::contact("https://discord.com", "Inicio de sesión");
    let body = http
        .get("https://discord.com/app")
        .send()
        .await
        .ok()?
        .text()
        .await
        .ok()?;
    parse_build(&body)
}

/// Pure part of the choice: the `https` handler's ProgId and the installed
/// versions of Edge and of Chrome/Brave (`"159.0.4402.55"`).
pub fn choose(prog_id: &str, edge: Option<&str>, chrome: Option<&str>) -> (bool, u32) {
    let major = |v: Option<&str>| v.and_then(|v| v.split('.').next()?.parse::<u32>().ok());
    let id = prog_id.to_ascii_lowercase();
    if id.starts_with("msedge") {
        return (true, major(edge).unwrap_or(BROWSER_MAJOR_FALLBACK));
    }
    if id.starts_with("chrome") || id.starts_with("brave") {
        return (false, major(chrome).unwrap_or(BROWSER_MAJOR_FALLBACK));
    }
    match (major(edge), major(chrome)) {
        (_, Some(c)) => (false, c),
        (Some(e), None) => (true, e),
        _ => (false, BROWSER_MAJOR_FALLBACK),
    }
}

#[cfg(windows)]
fn default_browser() -> (bool, u32) {
    let prog = reg_string(
        r"Software\Microsoft\Windows\Shell\Associations\UrlAssociations\https\UserChoice",
        "ProgId",
    )
    .unwrap_or_default();
    let edge = reg_string(r"Software\Microsoft\Edge\BLBeacon", "version");
    let chrome = if prog.to_ascii_lowercase().starts_with("brave") {
        reg_string(r"Software\BraveSoftware\Brave-Browser\BLBeacon", "version")
    } else {
        reg_string(r"Software\Google\Chrome\BLBeacon", "version")
            .or_else(|| reg_string(r"Software\BraveSoftware\Brave-Browser\BLBeacon", "version"))
    };
    choose(&prog, edge.as_deref(), chrome.as_deref())
}

#[cfg(not(windows))]
fn default_browser() -> (bool, u32) {
    (false, BROWSER_MAJOR_FALLBACK)
}

/// A REG_SZ value under HKEY_CURRENT_USER.
#[cfg(windows)]
fn reg_string(key: &str, value: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let (key, value) = (wide(key), wide(value));
    let mut buf = [0u16; 256];
    let mut len = (buf.len() * 2) as u32;
    // SAFETY: NUL-terminated strings and a buffer of `len` bytes, all alive
    // through the call.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut len,
        )
    };
    if status != 0 {
        return None;
    }
    let units = (len as usize / 2).saturating_sub(1).min(buf.len());
    Some(String::from_utf16_lossy(&buf[..units]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_number_from_the_web_page() {
        let html = r#"window.GLOBAL_ENV = {"BUILD_NUMBER":"697750","X":"1"}"#;
        assert_eq!(parse_build(html), Some(697750));
        assert_eq!(parse_build("nothing here"), None);
        assert_eq!(parse_build(r#"BUILD_NUMBER":"abc""#), None);
    }

    #[test]
    fn default_browser_choice() {
        assert_eq!(
            choose("MSEdgeHTM", Some("159.0.4402.55"), None),
            (true, 159)
        );
        assert_eq!(
            choose("BraveHTML", None, Some("159.1.101.66")),
            (false, 159)
        );
        assert_eq!(choose("ChromeHTML", None, Some("150.0.1.2")), (false, 150));
        assert_eq!(choose("FirefoxURL", Some("158.0.1.1"), None), (true, 158));
        assert_eq!(choose("", None, None), (false, BROWSER_MAJOR_FALLBACK));
    }
}

/// Prints the identity this machine would use. Reaches discord.com/app (no
/// token): `cargo test -p app webid::live -- --ignored --nocapture`.
#[cfg(test)]
mod live {
    #[test]
    #[ignore = "reaches discord.com"]
    fn live() {
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let fetched = rt.block_on(super::fetch_build("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36 Edg/159.0.0.0"));
        println!("build leído de la web: {fetched:?}");
        rt.block_on(super::init());
        let id = dl_core::identity::current();
        println!("UA: {}", id.user_agent);
        println!("{}", id.super_properties_json());
    }
}
