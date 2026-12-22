//! Carries JPEG metadata (EXIF, XMP, IPTC) across a re-encode.
//!
//! Embedded previews are left out: they show the picture as it was before editing, so
//! they could reveal what was cropped away. ICC profiles are handled by the engine.

/// Returns the raw metadata segments of a JPEG, ready to be spliced into another one.
/// Returns an empty buffer for non-JPEG input.
pub fn extract_segments(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    if !data.starts_with(&[0xFF, 0xD8]) {
        return out;
    }

    let mut pos = 2;
    while pos + 4 <= data.len() && data[pos] == 0xFF {
        let marker = data[pos + 1];
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        let seg_len = u16::from_be_bytes([data[pos + 2], data[pos + 3]]) as usize;
        if seg_len < 2 || pos + 2 + seg_len > data.len() {
            break;
        }
        let payload = &data[pos + 4..pos + 2 + seg_len];
        let kept = match marker {
            0xE1 => clean_app1(payload),
            0xED => clean_photoshop(payload),
            _ => None,
        };
        if let Some(payload) = kept {
            // Cleaning never makes a payload longer, so the length still fits.
            out.extend_from_slice(&[0xFF, marker]);
            out.extend_from_slice(&(payload.len() as u16 + 2).to_be_bytes());
            out.extend_from_slice(&payload);
        }
        pos += 2 + seg_len;
    }
    out
}

/// EXIF or XMP, without previews.
fn clean_app1(payload: &[u8]) -> Option<Vec<u8>> {
    let contains = |needle: &[u8]| payload.windows(needle.len()).any(|w| w == needle);
    // Extended XMP is where cameras and editors put embedded images.
    if payload.starts_with(b"http://ns.adobe.com/xmp/extension/\0")
        || contains(b"xmpGImg:image")
        || contains(b"xapGImg:image")
        || contains(b"GImage:Data")
    {
        return None;
    }
    let mut payload = payload.to_vec();
    if payload.starts_with(b"Exif\0\0") {
        remove_exif_thumbnail(&mut payload[6..]);
    }
    Some(payload)
}

/// Unlinks the second EXIF directory, which describes the thumbnail, and blanks its data.
fn remove_exif_thumbnail(tiff: &mut [u8]) -> Option<()> {
    let little_endian = match tiff.get(..4)? {
        b"II*\0" => true,
        b"MM\0*" => false,
        _ => return None,
    };
    let short = |t: &[u8], at: usize| -> Option<usize> {
        let b: [u8; 2] = t.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(usize::from(if little_endian {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        }))
    };
    let long = |t: &[u8], at: usize| -> Option<usize> {
        let b: [u8; 4] = t.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(if little_endian {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        } as usize)
    };

    let main_dir = long(tiff, 4)?;
    let link = main_dir + 2 + short(tiff, main_dir)? * 12;
    let thumb_dir = long(tiff, link)?;
    if thumb_dir == 0 {
        return Some(());
    }
    tiff[link..link + 4].fill(0);

    let (mut start, mut len) = (None, None);
    for i in 0..short(tiff, thumb_dir)? {
        let entry = thumb_dir + 2 + i * 12;
        let value = match short(tiff, entry + 2)? {
            3 => short(tiff, entry + 8)?,
            _ => long(tiff, entry + 8)?,
        };
        match short(tiff, entry)? {
            // JPEG thumbnail, or a single uncompressed strip.
            0x0201 | 0x0111 => start = Some(value),
            0x0202 | 0x0117 => len = Some(value),
            _ => {}
        }
    }
    let (start, len) = (start?, len?);
    if start > link {
        tiff.get_mut(start..start.checked_add(len)?)?.fill(0);
    }
    Some(())
}

/// Photoshop resources (IPTC captions and so on) without the thumbnail ones.
fn clean_photoshop(payload: &[u8]) -> Option<Vec<u8>> {
    const HEADER: &[u8] = b"Photoshop 3.0\0";
    const THUMBNAILS: [u16; 2] = [0x0409, 0x040C];

    let mut rest = payload.strip_prefix(HEADER)?;
    let mut out = HEADER.to_vec();
    while rest.starts_with(b"8BIM") {
        let Some(size) = photoshop_resource_len(rest) else {
            break;
        };
        let (resource, tail) = rest.split_at(size);
        if !THUMBNAILS.contains(&u16::from_be_bytes([resource[4], resource[5]])) {
            out.extend_from_slice(resource);
        }
        rest = tail;
    }
    (out.len() > HEADER.len()).then_some(out)
}

/// Length of the resource at the start of `data`: signature, id, name, size and content,
/// with name and content padded to an even length.
fn photoshop_resource_len(data: &[u8]) -> Option<usize> {
    let name = (usize::from(*data.get(6)?) + 1).next_multiple_of(2);
    let size_at = 6 + name;
    let size = u32::from_be_bytes(data.get(size_at..size_at + 4)?.try_into().ok()?) as usize;
    let end = size_at + 4 + size;
    // The padding of the last resource is sometimes missing.
    (end <= data.len()).then(|| end.next_multiple_of(2).min(data.len()))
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

#[cfg(test)]
mod tests {
    use super::*;

    fn jpeg_with(marker: u8, payload: &[u8]) -> Vec<u8> {
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, marker];
        jpeg.extend_from_slice(&(payload.len() as u16 + 2).to_be_bytes());
        jpeg.extend_from_slice(payload);
        jpeg.extend_from_slice(&[0xFF, 0xD9]);
        jpeg
    }

    #[test]
    fn exif_thumbnail_is_removed_and_tags_are_kept() {
        let mut exif = b"Exif\0\0II*\0\x08\0\0\0".to_vec();
        // Main directory: orientation 6, linking to a directory at 26.
        exif.extend_from_slice(&[1, 0, 0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 26, 0, 0, 0]);
        // Thumbnail directory: 5 bytes at offset 56.
        exif.extend_from_slice(&[2, 0]);
        exif.extend_from_slice(&[0x01, 0x02, 4, 0, 1, 0, 0, 0, 56, 0, 0, 0]);
        exif.extend_from_slice(&[0x02, 0x02, 4, 0, 1, 0, 0, 0, 5, 0, 0, 0]);
        exif.extend_from_slice(&[0, 0, 0, 0]);
        exif.extend_from_slice(b"THUMB");

        let out = extract_segments(&jpeg_with(0xE1, &exif));
        assert!(!out.windows(5).any(|w| w == b"THUMB"));
        let fields = exif::Reader::new()
            .read_raw(out[10..].to_vec())
            .expect("still valid EXIF");
        assert_eq!(fields.fields().count(), 1);
    }

    #[test]
    fn malformed_exif_does_not_panic() {
        let mut exif = b"Exif\0\0II*\0\x08\0\0\0\xff\xff\xff\xff".to_vec();
        for _ in 0..exif.len() - 6 {
            extract_segments(&jpeg_with(0xE1, &exif));
            exif.pop();
        }
        extract_segments(&jpeg_with(0xE1, b"Exif\0\0MM\0*\xff\xff\xff\xff"));
    }

    #[test]
    fn photoshop_thumbnail_is_removed_and_iptc_is_kept() {
        let mut data = b"Photoshop 3.0\0".to_vec();
        data.extend_from_slice(b"8BIM\x04\x0c\0\0\0\0\0\x05THUMB\0");
        data.extend_from_slice(b"8BIM\x04\x04\0\0\0\0\0\x04IPTC");
        let out = extract_segments(&jpeg_with(0xED, &data));
        assert!(!out.windows(5).any(|w| w == b"THUMB"));
        assert!(out.ends_with(b"IPTC"));
    }

    #[test]
    fn xmp_is_kept_unless_it_embeds_an_image() {
        let xmp = b"http://ns.adobe.com/xap/1.0/\0<x:xmpmeta/>";
        assert!(!extract_segments(&jpeg_with(0xE1, xmp)).is_empty());
        let preview = b"http://ns.adobe.com/xap/1.0/\0<xmpGImg:image>AAAA";
        assert!(extract_segments(&jpeg_with(0xE1, preview)).is_empty());
    }
}
