//! HEIC/HEIF decoding.
//!
//! On macOS decoding uses the system ImageIO framework, so there is no extra
//! dependency. On other platforms we fall back to `heif-convert` from libheif
//! if it is installed at runtime. The Linux build gets neither a new crate nor
//! a new native library to link against.

use image::DynamicImage;
use std::path::Path;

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
/// That is intended: the `image` crate is built without AVIF, and ImageIO
/// (macOS 13+) or `heif-convert` built with AV1 support can decode them.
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

/// Decodes HEIC/HEIF bytes into an upright image. `path` is only used by the
/// external converter fallback on non-macOS platforms.
pub fn decode(data: &[u8], path: &Path) -> Result<DynamicImage, String> {
    #[cfg(target_os = "macos")]
    {
        let _ = path;
        imageio::decode(data)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = data;
        decode_with_heif_convert(path)
    }
}

// Compiled on every platform (and used on non-macOS) so the non-macOS path is
// still type-checked by `cargo check`/`clippy` on macOS.
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn decode_with_heif_convert(path: &Path) -> Result<DynamicImage, String> {
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let out = std::env::temp_dir().join(format!(
        "imge_heic_{}_{}.png",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));

    let output = Command::new("heif-convert").arg(path).arg(&out).output();
    let result = match output {
        Ok(output) if output.status.success() => {
            image::open(&out).map_err(|e| format!("Failed to decode converted HEIC image: {e}"))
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
    };

    let _ = std::fs::remove_file(&out);
    result
}

#[cfg(target_os = "macos")]
mod imageio {
    use std::ffi::c_void;
    use std::ptr;

    use image::metadata::Orientation;
    use image::{DynamicImage, RgbaImage};

    type CFTypeRef = *const c_void;
    type CFDataRef = *const c_void;
    type CFDictionaryRef = *const c_void;
    type CFNumberRef = *const c_void;
    type CFStringRef = *const c_void;
    type CGColorSpaceRef = *const c_void;
    type CGContextRef = *mut c_void;
    type CGImageRef = *const c_void;
    type CGImageSourceRef = *const c_void;

    #[repr(C)]
    struct CGPoint {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    struct CGSize {
        width: f64,
        height: f64,
    }

    #[repr(C)]
    struct CGRect {
        origin: CGPoint,
        size: CGSize,
    }

    const K_CG_IMAGE_ALPHA_PREMULTIPLIED_LAST: u32 = 1;
    const K_CGBITMAP_BYTE_ORDER_32_BIG: u32 = 4 << 12;
    const K_CF_NUMBER_SINT32_TYPE: i32 = 3;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(cf: CFTypeRef);
        fn CFDataCreate(allocator: *const c_void, bytes: *const u8, length: isize) -> CFDataRef;
        fn CFDictionaryGetValue(dict: CFDictionaryRef, key: *const c_void) -> *const c_void;
        fn CFNumberGetValue(number: CFNumberRef, the_type: i32, value_ptr: *mut c_void) -> u8;
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGColorSpaceCreateWithName(name: CFStringRef) -> CGColorSpaceRef;
        static kCGColorSpaceSRGB: CFStringRef;
        fn CGColorSpaceRelease(space: CGColorSpaceRef);
        fn CGBitmapContextCreate(
            data: *mut c_void,
            width: usize,
            height: usize,
            bits_per_component: usize,
            bytes_per_row: usize,
            space: CGColorSpaceRef,
            bitmap_info: u32,
        ) -> CGContextRef;
        fn CGContextRelease(ctx: CGContextRef);
        fn CGContextDrawImage(ctx: CGContextRef, rect: CGRect, image: CGImageRef);
        fn CGImageGetWidth(image: CGImageRef) -> usize;
        fn CGImageGetHeight(image: CGImageRef) -> usize;
        fn CGImageRelease(image: CGImageRef);
    }

    #[link(name = "ImageIO", kind = "framework")]
    unsafe extern "C" {
        fn CGImageSourceCreateWithData(
            data: CFDataRef,
            options: CFDictionaryRef,
        ) -> CGImageSourceRef;
        fn CGImageSourceCreateImageAtIndex(
            source: CGImageSourceRef,
            index: usize,
            options: CFDictionaryRef,
        ) -> CGImageRef;
        fn CGImageSourceCopyPropertiesAtIndex(
            source: CGImageSourceRef,
            index: usize,
            options: CFDictionaryRef,
        ) -> CFDictionaryRef;
        static kCGImagePropertyOrientation: CFStringRef;
    }

    /// Reads an integer property from an ImageIO properties dictionary.
    unsafe fn int_property(properties: CFDictionaryRef, key: CFStringRef) -> Option<i32> {
        let value = unsafe { CFDictionaryGetValue(properties, key) };
        if value.is_null() {
            return None;
        }
        let mut out: i32 = 0;
        let ok = unsafe {
            CFNumberGetValue(
                value as CFNumberRef,
                K_CF_NUMBER_SINT32_TYPE,
                (&mut out as *mut i32).cast::<c_void>(),
            )
        } != 0;
        ok.then_some(out)
    }

    /// Reads the EXIF orientation that ImageIO reports for the first image.
    unsafe fn orientation(source: CGImageSourceRef) -> u8 {
        let properties = unsafe { CGImageSourceCopyPropertiesAtIndex(source, 0, ptr::null()) };
        if properties.is_null() {
            return 1;
        }
        let orientation = unsafe { int_property(properties, kCGImagePropertyOrientation) };
        unsafe { CFRelease(properties) };
        orientation.map_or(1, |o| o.clamp(1, 8) as u8)
    }

    pub fn decode(data: &[u8]) -> Result<DynamicImage, String> {
        let len = isize::try_from(data.len())
            .map_err(|_| "HEIC file is too large to decode".to_string())?;
        unsafe {
            let cf_data = CFDataCreate(ptr::null(), data.as_ptr(), len);
            if cf_data.is_null() {
                return Err("Failed to allocate HEIC data".to_string());
            }
            let source = CGImageSourceCreateWithData(cf_data, ptr::null());
            CFRelease(cf_data);
            if source.is_null() {
                return Err("Unrecognized HEIC/HEIF image".to_string());
            }

            let exif_orientation = orientation(source);
            let cg_image = CGImageSourceCreateImageAtIndex(source, 0, ptr::null());
            CFRelease(source);
            if cg_image.is_null() {
                return Err("Failed to decode HEIC/HEIF image".to_string());
            }

            let width = CGImageGetWidth(cg_image);
            let height = CGImageGetHeight(cg_image);
            let Some(bytes_per_row) = width.checked_mul(4) else {
                CGImageRelease(cg_image);
                return Err("HEIC image is too large".to_string());
            };
            let Some(byte_len) = bytes_per_row.checked_mul(height) else {
                CGImageRelease(cg_image);
                return Err("HEIC image is too large".to_string());
            };
            let (Ok(u32_width), Ok(u32_height)) = (u32::try_from(width), u32::try_from(height))
            else {
                CGImageRelease(cg_image);
                return Err("HEIC image is too large".to_string());
            };

            let mut pixels = vec![0u8; byte_len];
            // Convert into sRGB (iPhone photos are usually Display P3) so the
            // pixels match what the rest of the app assumes.
            let color_space = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
            if color_space.is_null() {
                CGImageRelease(cg_image);
                return Err("Failed to create color space".to_string());
            }
            let context = CGBitmapContextCreate(
                pixels.as_mut_ptr().cast::<c_void>(),
                width,
                height,
                8,
                bytes_per_row,
                color_space,
                K_CG_IMAGE_ALPHA_PREMULTIPLIED_LAST | K_CGBITMAP_BYTE_ORDER_32_BIG,
            );
            CGColorSpaceRelease(color_space);
            if context.is_null() {
                CGImageRelease(cg_image);
                return Err("Failed to create bitmap context".to_string());
            }
            let rect = CGRect {
                origin: CGPoint { x: 0.0, y: 0.0 },
                size: CGSize {
                    width: width as f64,
                    height: height as f64,
                },
            };
            CGContextDrawImage(context, rect, cg_image);
            CGContextRelease(context);
            CGImageRelease(cg_image);

            // Bitmap contexts premultiply alpha; undo that for straight RGBA.
            for pixel in pixels.chunks_mut(4) {
                let alpha = u32::from(pixel[3]);
                if alpha != 0 && alpha != 255 {
                    for channel in &mut pixel[..3] {
                        let value = (u32::from(*channel) * 255 + alpha / 2) / alpha;
                        *channel = value.min(255) as u8;
                    }
                }
            }

            let mut image = DynamicImage::ImageRgba8(
                RgbaImage::from_raw(u32_width, u32_height, pixels)
                    .ok_or_else(|| "Invalid decoded HEIC buffer".to_string())?,
            );
            if let Some(orientation) = Orientation::from_exif(exif_orientation) {
                image.apply_orientation(orientation);
            }
            Ok(image)
        }
    }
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

    #[cfg(target_os = "macos")]
    #[test]
    fn decodes_heic_with_imageio() {
        use image::{Rgba, RgbaImage};
        use std::process::Command;

        let dir = std::env::temp_dir();
        let stem = format!("imge_heic_test_{}", std::process::id());
        let png = dir.join(format!("{stem}.png"));
        let heic = dir.join(format!("{stem}.heic"));

        let mut img = RgbaImage::from_pixel(8, 4, Rgba([0, 0, 255, 255]));
        for y in 0..4 {
            for x in 0..4 {
                img.put_pixel(x, y, Rgba([255, 0, 0, 255]));
            }
        }
        img.save(&png).unwrap();
        let converted = Command::new("sips")
            .args(["-s", "format", "heic"])
            .arg(&png)
            .arg("--out")
            .arg(&heic)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if !converted {
            let _ = std::fs::remove_file(&png);
            return;
        }

        let loaded = crate::image_engine::decode_file(&heic).unwrap();
        assert_eq!(loaded.image.width(), 8);
        assert_eq!(loaded.image.height(), 4);
        let left = loaded.image.to_rgba8().get_pixel(1, 1).0;
        let right = loaded.image.to_rgba8().get_pixel(6, 1).0;
        assert!(left[0] > 200 && left[2] < 60, "left pixel was {left:?}");
        assert!(right[2] > 200 && right[0] < 60, "right pixel was {right:?}");

        let _ = std::fs::remove_file(png);
        let _ = std::fs::remove_file(heic);
    }
}
