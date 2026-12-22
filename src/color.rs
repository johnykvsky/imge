//! ICC color profile helpers.

use image::RgbaImage;
use moxcms::{ColorProfile, Layout, TransformOptions};

/// True if the profile describes RGB pixels (`has_color`) or grayscale ones. Attaching a
/// profile of the wrong kind, such as the CMYK one of a converted JPEG, corrupts colors.
pub fn profile_fits(icc: &[u8], has_color: bool) -> bool {
    let expected: &[u8] = if has_color { b"RGB " } else { b"GRAY" };
    icc.get(16..20) == Some(expected)
}

/// Converts pixels from the given profile to sRGB. Leaves them alone if it is unusable.
pub fn convert_to_srgb(img: &mut RgbaImage, icc: &[u8]) {
    let Ok(transform) = ColorProfile::new_from_slice(icc).and_then(|profile| {
        profile.create_transform_8bit(
            Layout::Rgba,
            &ColorProfile::new_srgb(),
            Layout::Rgba,
            TransformOptions::default(),
        )
    }) else {
        return;
    };
    let mut converted = vec![0; img.as_raw().len()];
    if transform.transform(img.as_raw(), &mut converted).is_ok() {
        img.copy_from_slice(&converted);
    }
}
