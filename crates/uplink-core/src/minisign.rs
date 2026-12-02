//! Parsing helpers shared by the release signer (`xtask`) and the update
//! verifier. Pure functions: no I/O and no key handling.
//!
//! Signature and public-key files are stored as single-line base64 around the
//! minisign text; the signed trusted comment is `timestamp:<unix seconds>\tfile:<asset name>`.

use base64::engine::general_purpose::STANDARD;
use base64::Engine;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum WrappedTextError {
    #[error("not base64")]
    NotBase64,
    #[error("not UTF-8 text")]
    NotUtf8,
}

/// Decodes base64-wrapped minisign text, ignoring any whitespace in `wrapped`.
pub fn decode_wrapped(wrapped: &str) -> Result<String, WrappedTextError> {
    let compact: String = wrapped.chars().filter(|c| !c.is_whitespace()).collect();
    let bytes = STANDARD
        .decode(compact)
        .map_err(|_| WrappedTextError::NotBase64)?;
    String::from_utf8(bytes).map_err(|_| WrappedTextError::NotUtf8)
}

/// Wraps minisign text as single-line base64.
pub fn encode_wrapped(text: &str) -> String {
    STANDARD.encode(text)
}

/// Builds the trusted comment the signer embeds.
pub fn trusted_comment(timestamp: u64, file_name: &str) -> String {
    format!("timestamp:{timestamp}\tfile:{file_name}")
}

/// `file:` value of a trusted comment (`timestamp:<n>\tfile:<name>`).
pub fn signed_file_name(trusted_comment: &str) -> Option<&str> {
    trusted_comment
        .split('\t')
        .find_map(|field| field.trim().strip_prefix("file:"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapped_text_round_trips_and_ignores_whitespace() {
        let wrapped = encode_wrapped("untrusted comment: x\nabc\n");
        assert!(!wrapped.contains('\n'));
        let spaced = format!("{}\r\n{} ", &wrapped[..4], &wrapped[4..]);
        assert_eq!(
            decode_wrapped(&spaced).unwrap(),
            "untrusted comment: x\nabc\n"
        );
    }

    #[test]
    fn malformed_wrapped_text_has_typed_errors() {
        assert_eq!(
            decode_wrapped("not base64!"),
            Err(WrappedTextError::NotBase64)
        );
        assert_eq!(decode_wrapped(""), Ok(String::new()));
        let invalid_utf8 = STANDARD.encode([0xff, 0xfe]);
        assert_eq!(
            decode_wrapped(&invalid_utf8),
            Err(WrappedTextError::NotUtf8)
        );
    }

    #[test]
    fn the_signed_file_name_is_read_from_the_trusted_comment() {
        assert_eq!(
            signed_file_name("timestamp:1\tfile:a_1.0.0.deb"),
            Some("a_1.0.0.deb")
        );
        assert_eq!(
            signed_file_name(&trusted_comment(7, "b.exe")),
            Some("b.exe")
        );
        assert_eq!(signed_file_name("timestamp:1"), None);
        assert_eq!(signed_file_name("file:"), Some(""));
        assert_eq!(signed_file_name("timestamp:1\tother:file:x"), None);
    }
}
