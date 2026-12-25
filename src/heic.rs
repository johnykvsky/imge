//! HEIC/HEIF decoding.
//!
//! Uses `heif-convert` from libheif if it is installed at runtime, so the build
//! needs neither a new crate nor a new native library to link against.

use image::DynamicImage;
use std::path::{Path, PathBuf};

/// File extensions handled by this module.
pub const EXTENSIONS: &[&str] = &["heic", "heif"];

pub fn is_heic_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}

/// Checks the ISO BMFF `ftyp` box for a HEIC/HEIF brand.
///
/// AVIF files also carry the generic `mif1` HEIF brand, so they match too.
/// That is intended: the `image` crate is built without AVIF, and
/// `heif-convert` built with AV1 support can decode them.
pub fn is_heic_data(data: &[u8]) -> bool {
    if data.len() < 16 || &data[4..8] != b"ftyp" {
        return false;
    }
    let box_len = u32::from_be_bytes([data[0], data[1], data[2], data[3]]) as usize;
    let end = if box_len == 0 {
        data.len()
    } else {
        box_len.min(data.len())
    };
    if end < 16 {
        return false;
    }
    if is_heic_codec_brand(&data[8..12]) {
        return true;
    }
    let mut offset = 16;
    while offset + 4 <= end {
        let brand = &data[offset..offset + 4];
        if is_heic_codec_brand(brand) || is_heif_brand(brand) {
            return true;
        }
        offset += 4;
    }
    false
}

fn is_heic_codec_brand(brand: &[u8]) -> bool {
    const HEIC_BRANDS: &[&[u8; 4]] = &[
        b"heic", b"heix", b"hevc", b"hevx", b"heim", b"heis", b"hevm", b"hevs",
    ];
    HEIC_BRANDS.iter().any(|known| brand == &known[..])
}

fn is_heif_brand(brand: &[u8]) -> bool {
    brand == b"mif1" || brand == b"msf1"
}

/// A decoded, upright picture, with what the converter kept of its description.
pub struct Decoded {
    pub image: DynamicImage,
    pub icc_profile: Option<Vec<u8>>,
    /// EXIF data, starting with its TIFF header.
    pub exif: Option<Vec<u8>>,
}

/// A private folder for the converted pictures, removed with everything in it.
struct OutputDir(PathBuf);

impl OutputDir {
    fn new() -> std::io::Result<Self> {
        use std::os::unix::fs::DirBuilderExt;
        use std::sync::atomic::{AtomicU64, Ordering};

        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "imge_heic_{}_{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        // Fails if it exists, so it is certainly ours.
        std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for OutputDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Decodes a HEIC/HEIF file into an upright image.
pub fn decode(path: &Path) -> Result<Decoded, String> {
    use std::process::Command;

    let dir = OutputDir::new().map_err(|e| format!("Failed to create a temporary folder: {e}"))?;
    let out = dir.0.join("out.png");
    let output = Command::new("heif-convert").arg(path).arg(&out).output();
    match output {
        Ok(output) if output.status.success() => {
            // With several pictures in the file, they are numbered: out-1.png and so on.
            let out = if out.exists() {
                out
            } else {
                let numbered = |n: usize| dir.0.join(format!("out-{n}.png"));
                let main = numbered(main_picture(path).unwrap_or(1));
                if main.exists() { main } else { numbered(1) }
            };
            read_converted(&out).map_err(|e| format!("Failed to decode converted HEIC image: {e}"))
        }
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let detail = stderr.trim();
            Err(if detail.is_empty() {
                "heif-convert failed to decode the HEIC image".to_string()
            } else {
                format!("heif-convert failed to decode the HEIC image: {detail}")
            })
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(
            "HEIC/HEIF decoding on this platform requires 'heif-convert' (part of libheif)"
                .to_string(),
        ),
        Err(e) => Err(format!("Failed to run heif-convert: {e}")),
    }
}

fn read_converted(png: &Path) -> image::ImageResult<Decoded> {
    use image::ImageDecoder;

    let mut decoder = image::ImageReader::open(png)?.into_decoder()?;
    let icc_profile = decoder.icc_profile().ok().flatten();
    let exif = decoder.exif_metadata().ok().flatten();
    Ok(Decoded {
        image: DynamicImage::from_decoder(decoder)?,
        icc_profile,
        exif,
    })
}

/// The number of the main picture, counted from 1, according to `heif-info`, which comes
/// with `heif-convert`.
fn main_picture(path: &Path) -> Option<usize> {
    let output = std::process::Command::new("heif-info")
        .arg(path)
        .output()
        .ok()?;
    main_picture_in(&String::from_utf8_lossy(&output.stdout))
}

fn main_picture_in(info: &str) -> Option<usize> {
    info.lines()
        .filter(|line| line.starts_with("image:"))
        .position(|line| line.contains("primary"))
        .map(|index| index + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_heic_brands() {
        assert!(is_heic_data(b"\0\0\0\x18ftypheic\0\0\0\0mif1MiHE"));
        assert!(is_heic_data(b"\0\0\0\x18ftypmif1\0\0\0\0mif1heic"));
        assert!(is_heic_data(b"\0\0\0\x18ftyphevc\0\0\0\0msf1hevc"));
        assert!(!is_heic_data(b"\0\0\0\x18ftypmp42\0\0\0\0isommp42"));
        assert!(!is_heic_data(b"\x89PNG\r\n\x1a\n"));
        assert!(!is_heic_data(b"\0\0\0\x10ftypmif1\0\0\0\0"));
    }

    #[test]
    fn recognises_heic_extensions() {
        assert!(is_heic_extension(Path::new("/tmp/photo.HEIC")));
        assert!(is_heic_extension(Path::new("photo.heif")));
        assert!(!is_heic_extension(Path::new("photo.jpg")));
    }

    #[test]
    fn finds_the_main_picture() {
        let info =
            "main brand: heic\n\nimage: 9x9 (id=1)\n  bit depth: 8\nimage: 9x9 (id=2), primary\n";
        assert_eq!(main_picture_in(info), Some(2));
        assert_eq!(main_picture_in(""), None);
    }

    /// Needs libheif's programs; without them (as in CI) there is nothing to check.
    #[test]
    fn heic_keeps_its_profile_and_the_main_picture_of_several_opens() {
        use image::{ImageEncoder, codecs::png::PngEncoder};
        use std::process::Command;

        let dir = OutputDir::new().unwrap();
        let mut icc = moxcms::ColorProfile::new_display_p3().encode().unwrap();
        // heif-enc ignores profiles whose length is not a multiple of 4.
        icc.resize(icc.len().next_multiple_of(4), 0);
        let len = icc.len() as u32;
        icc[..4].copy_from_slice(&len.to_be_bytes());
        for (name, shade) in [("a.png", 40), ("b.png", 200)] {
            let mut encoder = PngEncoder::new(std::fs::File::create(dir.0.join(name)).unwrap());
            encoder.set_icc_profile(icc.clone()).unwrap();
            let image = image::RgbImage::from_pixel(64, 64, image::Rgb([shade; 3]));
            image.write_with_encoder(encoder).unwrap();
        }
        let heic = dir.0.join("two.heic");
        let made = Command::new("heif-enc")
            .args([dir.0.join("a.png"), dir.0.join("b.png")])
            .arg("-o")
            .arg(&heic)
            .output();
        if !made.is_ok_and(|output| output.status.success()) || !heic.exists() {
            eprintln!("skipped: heif-enc cannot make a HEIC file here");
            return;
        }
        let decoded = decode(&heic).unwrap();
        let shade = decoded.image.to_rgb8().get_pixel(9, 9).0[0];
        assert!(shade.abs_diff(40) < 6, "not the main picture: {shade}");
        assert_eq!(decoded.icc_profile, Some(icc));
    }
}
