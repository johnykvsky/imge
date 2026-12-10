//! Carries JPEG metadata (EXIF, XMP, ICC profile, IPTC) across a re-encode.

/// Returns the raw metadata segments of a JPEG, ready to be spliced into another one.
/// Returns an empty buffer for non-JPEG input.
pub fn extract_segments(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    if !data.starts_with(&[0xFF, 0xD8]) {
        return out;
    }

    let mut pos = 2;
    let mut keep_icc = false;
    while pos + 4 <= data.len() && data[pos] == 0xFF {
        let marker = data[pos + 1];
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        let seg_len = u16::from_be_bytes([data[pos + 2], data[pos + 3]]) as usize;
        if seg_len < 2 || pos + 2 + seg_len > data.len() {
            break;
        }
        let segment = &data[pos..pos + 2 + seg_len];
        let payload = &segment[4..];

        let keep = match marker {
            // APP1: EXIF and XMP
            0xE1 => true,
            // APP2: ICC profile, possibly split into numbered chunks. We always encode
            // RGB, so a CMYK or grayscale profile would corrupt the colors.
            0xE2 if payload.starts_with(b"ICC_PROFILE\0") => {
                // Chunk 1 holds the profile header; bytes 16..20 name the color space.
                if payload.get(12) == Some(&1) {
                    keep_icc = payload.get(30..34) == Some(b"RGB ".as_slice());
                }
                keep_icc
            }
            // APP13: IPTC
            0xED => true,
            _ => false,
        };
        if keep {
            out.extend_from_slice(segment);
        }
        pos += 2 + seg_len;
    }
    out
}

/// Inserts `segments` into an encoded JPEG, after the JFIF header if there is one.
pub fn insert_segments(jpeg: &mut Vec<u8>, segments: &[u8]) {
    if segments.is_empty() || !jpeg.starts_with(&[0xFF, 0xD8]) {
        return;
    }
    let mut at = 2;
    if jpeg.len() >= 6 && jpeg[2] == 0xFF && jpeg[3] == 0xE0 {
        at += 2 + u16::from_be_bytes([jpeg[4], jpeg[5]]) as usize;
    }
    if at <= jpeg.len() {
        jpeg.splice(at..at, segments.iter().copied());
    }
}
