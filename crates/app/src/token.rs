//! Discord token in the Windows Credential Manager. The token is a secret:
//! never print or log it.
//!
//! Zeroizing wipes the token and any buffer abandoned during
//! serialization. Action::Send takes the completed frame as an ordinary String.
//! Tungstenite frees the sent frame without wiping it. We accept this residual
//! risk along with internal copies in keyring (UTF-16), Slint (SharedString)
//! and reqwest (HeaderValue/Bytes). A sensitive header only limits logging.

use std::borrow::Cow;

use keyring::Entry;
use reqwest::header::{HeaderValue, InvalidHeaderValue};
use zeroize::{Zeroize, Zeroizing};

const SERVICE: &str = "discord-ligero";
const USER: &str = "token";

/// Secret wrapper: `Debug` hides the value, there is no `Display`.
pub struct Token(Zeroizing<String>);

impl Token {
    pub fn new<'a>(value: impl Into<Cow<'a, str>>) -> Self {
        match value.into() {
            Cow::Owned(s) => Self(Zeroizing::new(s)),
            Cow::Borrowed(s) => {
                let mut secret = Zeroizing::new(String::with_capacity(s.len()));
                secret.push_str(s);
                Self(secret)
            }
        }
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl TryFrom<&Token> for HeaderValue {
    type Error = InvalidHeaderValue;

    /// The HTTP library owns the wire copy. Never stage it in another String.
    fn try_from(token: &Token) -> Result<Self, Self::Error> {
        let mut header = Self::from_str(token.expose())?;
        header.set_sensitive(true);
        Ok(header)
    }
}

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("***")
    }
}

/// No conserva el error original: BadEncoding puede contener el token.
#[derive(Debug)]
pub struct TokenError;

impl std::fmt::Display for TokenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("No se pudo completar la operación en el llavero de Windows.")
    }
}

impl std::error::Error for TokenError {}

impl From<keyring::Error> for TokenError {
    fn from(error: keyring::Error) -> Self {
        if let keyring::Error::BadEncoding(mut bytes) = error {
            bytes.zeroize();
        }
        Self
    }
}

fn load_in(service: &str) -> Result<Option<Token>, TokenError> {
    match Entry::new(service, USER)?.get_password() {
        Ok(value) => Ok(Some(Token(Zeroizing::new(value)))),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn save_in(service: &str, token: &Token) -> Result<(), TokenError> {
    Entry::new(service, USER)?.set_password(token.expose())?;
    Ok(())
}

fn delete_in(service: &str) -> Result<(), TokenError> {
    match Entry::new(service, USER)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

pub fn load_checked() -> Result<Option<Token>, TokenError> {
    load_in(SERVICE)
}

pub fn save(token: &Token) -> Result<(), TokenError> {
    save_in(SERVICE, token)
}

pub fn delete_checked() -> Result<(), TokenError> {
    delete_in(SERVICE)
}

/// Marker left when a requested logout could not delete the token: while it
/// exists the app never signs in by itself.
fn marker() -> Option<std::path::PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(
        std::path::PathBuf::from(base)
            .join("DiscordLigero")
            .join("cierre-de-sesion-pendiente"),
    )
}

/// Logout: deletes the saved token. The pending marker is written first
/// and cleared only after the deletion, so a crash or a refusal in
/// between never leaves a token that signs in by itself (final review I3).
pub fn forget() -> bool {
    mark_logout_pending();
    let deleted = delete_checked().is_ok();
    if deleted {
        clear_logout_pending();
    }
    deleted
}

pub fn mark_logout_pending() {
    if let Some(path) = marker() {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, b"1");
    }
}

pub fn logout_pending() -> bool {
    marker().is_some_and(|p| p.exists())
}

pub fn clear_logout_pending() {
    if let Some(path) = marker() {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_owns_the_original_buffer_until_sensitive_authorization() {
        fn wipes_on_drop(_: &impl zeroize::ZeroizeOnDrop) {}

        let login = String::from("test-credential");
        let buffer = login.as_ptr();
        let token = Token::new(login);
        wipes_on_drop(&token.0);
        assert_eq!(token.expose().as_ptr(), buffer);
        let header = HeaderValue::try_from(&token).unwrap();
        assert!(header.is_sensitive());
        assert!(header.as_bytes() == token.expose().as_bytes());
        assert!(!format!("{header:?}").contains(token.expose()));
        let error = HeaderValue::try_from(&Token::new("credential-for-test\r\n")).unwrap_err();
        assert!(!format!("{error} {error:?}").contains("credential-for-test"));
    }

    #[cfg(windows)]
    #[test]
    fn bad_encoding_is_not_a_missing_token() {
        // Un número impar de bytes no codifica una contraseña UTF-16 de Windows.
        let service = "discord-ligero-test-bad-encoding";
        let entry = Entry::new(service, USER).unwrap();
        entry.set_secret(&[123, 222, 253]).unwrap();
        let result = load_in(service);
        entry.delete_credential().unwrap();
        let err = result.unwrap_err();
        assert!(err.to_string().contains("llavero"));
        assert!(!format!("{err} {err:?}").contains("123, 222, 253"));
    }

    #[cfg(windows)]
    #[test]
    fn load_reports_keyring_failure() {
        let invalid_service = "x".repeat(40_000);
        assert!(load_in(&invalid_service).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn delete_reports_keyring_failure() {
        let invalid_service = "x".repeat(40_000);
        assert!(delete_in(&invalid_service).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn keyring_error_is_generic() {
        let err = save_in(&"x".repeat(40_000), &Token::new("fake")).unwrap_err();
        assert!(err.to_string().contains("llavero"));
        assert!(!format!("{err:?}").contains("TooLong"));
    }

    #[test]
    fn roundtrip_and_delete() {
        // The credential store is shared by every process of the user.
        let service = format!("discord-ligero-test-{}", std::process::id());
        delete_in(&service).unwrap();
        save_in(&service, &Token::new("secret-abc")).unwrap();
        let loaded = load_in(&service).unwrap().expect("token saved");
        assert_eq!(loaded.expose(), "secret-abc");
        delete_in(&service).unwrap();
        assert!(load_in(&service).unwrap().is_none());
        delete_in(&service).unwrap();
    }

    #[test]
    fn debug_hides_token() {
        assert_eq!(format!("{:?}", Token::new("secret-abc")), "***");
    }
}
