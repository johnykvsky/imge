//! Turning command-line arguments and clipboard text into file paths.

use std::path::PathBuf;

fn decode_percent_encoded(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            // `get` returns None if the slice would split a multi-byte character.
            if let Some(byte) = input
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
            {
                decoded.push(byte);
                i += 3;
                continue;
            }
        }
        decoded.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(decoded).unwrap_or_else(|_| input.to_string())
}

/// Accepts a plain path or a `file://` URI, percent-encoded or not.
pub fn parse_image_path(arg: &str) -> PathBuf {
    // If it starts with file://, strip the scheme
    let raw_path = if let Some(stripped) = arg.strip_prefix("file://") {
        stripped.strip_prefix("localhost").unwrap_or(stripped)
    } else {
        arg
    };

    let decoded = PathBuf::from(decode_percent_encoded(raw_path));
    let raw = PathBuf::from(raw_path);
    if !decoded.exists() && raw.exists() {
        raw
    } else {
        decoded
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_decode_percent_encoded() {
        assert_eq!(
            decode_percent_encoded("/path/to/my%20image.png"),
            "/path/to/my image.png"
        );
        assert_eq!(
            decode_percent_encoded("/path/hello%2Fworld"),
            "/path/hello/world"
        );
        assert_eq!(decode_percent_encoded("no_percent"), "no_percent");
        assert_eq!(decode_percent_encoded("100%aż"), "100%aż");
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
