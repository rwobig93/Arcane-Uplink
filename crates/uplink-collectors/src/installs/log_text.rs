//! Reading the text of a package manager's log.

use std::io::Read;

/// The rest of `reader` as text. A package name or script output can put
/// invalid UTF-8 in a log, which must not block the lines around it.
pub fn read_to_end(mut reader: impl Read) -> std::io::Result<String> {
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_bytes_do_not_lose_the_log() {
        let log: &[u8] = b"[1] \xff\xfe broken\n[2] installed vim\n";
        let text = read_to_end(log).unwrap();
        assert_eq!(text.lines().nth(1), Some("[2] installed vim"));
    }
}
