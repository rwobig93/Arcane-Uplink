//! Bearer token generation for the local REST API.
//!
//! The token is the *only* authenticator this surface has - loopback TCP
//! carries no peer identity (`docs/security/local-api-threat-model.md`, T2) -
//! so it is drawn from the operating system CSPRNG and nothing else. There is
//! deliberately no fallback to a clock-, pid- or hash-derived value: if the
//! OS RNG cannot be read, generation fails and the API stays off rather than
//! running with a guessable credential.
//!
//! 256 bits are drawn and rendered as 64 lowercase hex characters, comfortably
//! above [`super::MIN_TOKEN_LEN`].

use std::fmt;

/// Why a token could not be produced. Carries no token material.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TokenError {
    #[error("the operating system random number generator is unavailable: {0}")]
    Unavailable(String),
}

/// A freshly generated bearer token. `Debug` is redacted, mirroring
/// `uplink_proto::alerts::Secret`, so it cannot reach a log or panic message.
#[derive(Clone, PartialEq, Eq)]
pub struct ApiToken(String);

impl fmt::Debug for ApiToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ApiToken(<redacted>)")
    }
}

impl ApiToken {
    /// Entropy drawn per token. 32 bytes = 256 bits = 64 hex characters.
    pub const BYTES: usize = 32;

    /// A new token from the OS CSPRNG, or an error - never a weaker source.
    pub fn generate() -> Result<Self, TokenError> {
        let mut bytes = [0u8; Self::BYTES];
        os_random(&mut bytes)?;
        let mut hex = String::with_capacity(Self::BYTES * 2);
        for byte in bytes {
            use fmt::Write;
            // Writing to a String is infallible; the Result is only there to
            // satisfy the trait.
            let _ = write!(hex, "{byte:02x}");
        }
        Ok(Self(hex))
    }

    /// The token value. Named so every call site reads as a deliberate
    /// disclosure, as with `uplink_proto::alerts::Secret`.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Whether a stored value is long enough to be accepted at startup.
    /// [`super::LocalApi::new`] enforces the same bound; this is here so the
    /// runtime can explain *why* it refused before constructing anything.
    pub fn is_strong(value: &str) -> bool {
        value.len() >= super::MIN_TOKEN_LEN
    }
}

/// Fills `buffer` from the OS CSPRNG.
///
/// Windows uses `BCryptGenRandom` with the system-preferred RNG. It is
/// declared here rather than taken from the `windows` crate because that
/// dependency's feature list (`crates/uplink-agent/Cargo.toml`) does not
/// include `Win32_Security_Cryptography`, and this item does not own that
/// manifest - see the item notes. `bcrypt.lib` ships with the Windows SDK, so
/// the link name resolves without any new dependency.
#[cfg(windows)]
fn os_random(buffer: &mut [u8]) -> Result<(), TokenError> {
    const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
    const STATUS_SUCCESS: i32 = 0;

    #[link(name = "bcrypt")]
    extern "system" {
        fn BCryptGenRandom(
            algorithm: *mut core::ffi::c_void,
            buffer: *mut u8,
            length: u32,
            flags: u32,
        ) -> i32;
    }

    let length = u32::try_from(buffer.len())
        .map_err(|_| TokenError::Unavailable("request too large".into()))?;
    // SAFETY: `buffer` is a valid, uniquely borrowed slice of exactly
    // `length` bytes, and a null algorithm handle is what
    // BCRYPT_USE_SYSTEM_PREFERRED_RNG requires. The call writes only within
    // that slice and returns an NTSTATUS.
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            buffer.as_mut_ptr(),
            length,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status == STATUS_SUCCESS {
        Ok(())
    } else {
        Err(TokenError::Unavailable(format!(
            "BCryptGenRandom returned status {status:#x}"
        )))
    }
}

/// Unix reads `/dev/urandom`, the kernel CSPRNG, with no crate dependency and
/// no `unsafe`.
#[cfg(unix)]
fn os_random(buffer: &mut [u8]) -> Result<(), TokenError> {
    use std::io::Read;

    let mut source = std::fs::File::open("/dev/urandom")
        .map_err(|err| TokenError::Unavailable(format!("/dev/urandom: {err}")))?;
    source
        .read_exact(buffer)
        .map_err(|err| TokenError::Unavailable(format!("/dev/urandom: {err}")))
}

#[cfg(not(any(windows, unix)))]
fn os_random(_buffer: &mut [u8]) -> Result<(), TokenError> {
    Err(TokenError::Unavailable(
        "no CSPRNG is available on this platform".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// A token must be unpredictable and long. Distinctness across many
    /// draws is what fails if the CSPRNG is ever swapped for a constant,
    /// counter or clock-derived value.
    #[test]
    fn generated_tokens_are_long_random_hex_and_never_repeat() {
        let mut seen = BTreeSet::new();
        for _ in 0..32 {
            let token = ApiToken::generate().expect("the OS CSPRNG is available");
            let value = token.expose().to_string();
            assert_eq!(value.len(), ApiToken::BYTES * 2, "256 bits of hex");
            assert!(
                value.len() >= super::super::MIN_TOKEN_LEN,
                "a generated token must satisfy the startup bound"
            );
            assert!(
                value
                    .chars()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_uppercase()),
                "unexpected token alphabet: {value}"
            );
            assert!(seen.insert(value), "the same token was generated twice");
        }
    }

    #[test]
    fn short_tokens_are_not_strong_enough_to_start_with() {
        assert!(!ApiToken::is_strong(""));
        assert!(!ApiToken::is_strong(
            &"a".repeat(super::super::MIN_TOKEN_LEN - 1)
        ));
        assert!(ApiToken::is_strong(
            &"a".repeat(super::super::MIN_TOKEN_LEN)
        ));
        assert!(ApiToken::is_strong(
            ApiToken::generate().expect("generates").expose()
        ));
    }

    #[test]
    fn the_token_is_redacted_in_debug_output() {
        let token = ApiToken::generate().expect("generates");
        let printed = format!("{token:?}");
        assert_eq!(printed, "ApiToken(<redacted>)");
        assert!(!printed.contains(token.expose()));
    }
}
