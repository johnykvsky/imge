//! Turning command-line arguments and clipboard text into file paths.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;

fn decode_percent_encoded(input: &[u8]) -> Vec<u8> {
    let mut decoded = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i] == b'%'
            && let Some(hex) = input.get(i + 1..i + 3)
            && hex.iter().all(u8::is_ascii_hexdigit)
            && let Ok(hex) = std::str::from_utf8(hex)
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            decoded.push(byte);
            i += 3;
        } else {
            decoded.push(input[i]);
            i += 1;
        }
    }
    decoded
}

/// Accepts a plain path or a `file://` URI, percent-encoded or not. File names on Unix
/// are arbitrary bytes, so nothing here requires valid UTF-8.
pub fn parse_image_path(arg: impl AsRef<OsStr>) -> PathBuf {
    let arg = arg.as_ref().as_bytes();
    let uri_path = arg
        .strip_prefix(b"file://")
        .map(|rest| rest.strip_prefix(b"localhost").unwrap_or(rest));
    let raw_path = uri_path.unwrap_or(arg);

    let to_path = |bytes: Vec<u8>| PathBuf::from(OsString::from_vec(bytes));
    let raw = to_path(raw_path.to_vec());
    let decoded = to_path(decode_percent_encoded(raw_path));

    // A plain path means what it says; a URI is normally encoded. Fall back to the
    // other reading if only that one exists.
    let (first, second) = if uri_path.is_some() {
        (decoded, raw)
    } else {
        (raw, decoded)
    };
    if !first.exists() && second.exists() {
        second
    } else {
        first
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_decode_percent_encoded() {
        for (input, expected) in [
            ("/path/to/my%20image.png", "/path/to/my image.png"),
            ("/path/hello%2Fworld", "/path/hello/world"),
            ("no_percent", "no_percent"),
            ("100%aż", "100%aż"),
            ("50%", "50%"),
        ] {
            assert_eq!(
                decode_percent_encoded(input.as_bytes()),
                expected.as_bytes()
            );
        }
    }

    #[test]
    fn test_non_utf8_names() {
        let name = OsStr::from_bytes(b"/tmp/zdj\xeacie.png");
        assert_eq!(parse_image_path(name).as_os_str(), name);
        assert_eq!(
            parse_image_path("file:///tmp/zdj%EAcie.png").as_os_str(),
            name
        );
    }

    #[test]
    fn test_parse_image_path() {
        let p = parse_image_path("file:///tmp/nonexistent.png");
        assert_eq!(p, PathBuf::from("/tmp/nonexistent.png"));

        let p2 = parse_image_path("file://localhost/tmp/photo%201.jpg");
        assert_eq!(p2, PathBuf::from("/tmp/photo 1.jpg"));

        let p3 = parse_image_path("/tmp/regular.png");
        assert_eq!(p3, PathBuf::from("/tmp/regular.png"));
    }
}
