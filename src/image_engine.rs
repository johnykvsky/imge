use eframe::egui;
use fast_image_resize as fir;
use image::metadata::Orientation;
use image::{
    DynamicImage, GenericImageView, ImageDecoder, ImageFormat, ImageReader, imageops::FilterType,
};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::atomic_file::write_atomic;
use crate::jpeg_meta;

const MAX_HISTORY: usize = 3;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ResizeFilter {
    Lanczos3,
    CatmullRom,
    Triangle,
    Nearest,
}

impl ResizeFilter {
    pub fn to_image_filter(self) -> FilterType {
        match self {
            ResizeFilter::Lanczos3 => FilterType::Lanczos3,
            ResizeFilter::CatmullRom => FilterType::CatmullRom,
            ResizeFilter::Triangle => FilterType::Triangle,
            ResizeFilter::Nearest => FilterType::Nearest,
        }
    }

    fn to_resize_alg(self) -> fir::ResizeAlg {
        let convolution = fir::ResizeAlg::Convolution;
        match self {
            ResizeFilter::Lanczos3 => convolution(fir::FilterType::Lanczos3),
            ResizeFilter::CatmullRom => convolution(fir::FilterType::CatmullRom),
            ResizeFilter::Triangle => convolution(fir::FilterType::Bilinear),
            ResizeFilter::Nearest => fir::ResizeAlg::Nearest,
        }
    }
}

/// SIMD resize, falling back to image-rs for pixel types it does not support.
pub fn resize_image(src: &DynamicImage, w: u32, h: u32, filter: ResizeFilter) -> DynamicImage {
    let mut dst = DynamicImage::new(w, h, src.color());
    let options = fir::ResizeOptions::new().resize_alg(filter.to_resize_alg());
    match fir::Resizer::new().resize(src, &mut dst, &options) {
        Ok(()) => dst,
        Err(_) => src.resize_exact(w, h, filter.to_image_filter()),
    }
}

/// Identifies a file version, to detect changes made on disk.
pub type FileStamp = (Option<SystemTime>, u64);

pub fn file_stamp(path: &Path) -> Option<FileStamp> {
    std::fs::metadata(path)
        .ok()
        .map(|m| (m.modified().ok(), m.len()))
}

/// A decoded file, upright according to its EXIF orientation.
pub struct LoadedImage {
    pub image: DynamicImage,
    pub stamp: Option<FileStamp>,
    jpeg_metadata: Vec<u8>,
}

/// Reads and decodes an image. Safe to call from a background thread.
pub fn decode_file(path: &Path) -> Result<LoadedImage, String> {
    let fail = |e: &dyn std::fmt::Display| format!("Failed to open image: {e}");
    let stamp = file_stamp(path);
    let data = std::fs::read(path).map_err(|e| fail(&e))?;

    // Decide by content, not name: a misnamed JPEG still opens normally.
    if crate::heic::is_heic_data(&data) {
        let image = crate::heic::decode(&data, path).map_err(|e| fail(&e))?;
        return Ok(LoadedImage {
            image,
            stamp,
            jpeg_metadata: Vec::new(),
        });
    }

    let mut reader = ImageReader::new(Cursor::new(&data))
        .with_guessed_format()
        .map_err(|e| fail(&e))?;
    if reader.format().is_none()
        && let Ok(format) = ImageFormat::from_path(path)
    {
        reader.set_format(format);
    }
    let mut decoder = reader.into_decoder().map_err(|e| fail(&e))?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut image = DynamicImage::from_decoder(decoder).map_err(|e| fail(&e))?;
    image.apply_orientation(orientation);

    Ok(LoadedImage {
        image,
        stamp,
        jpeg_metadata: jpeg_meta::extract_segments(&data),
    })
}

/// A rotation/flip, expressed as an optional horizontal flip followed by
/// `turns` clockwise quarter turns.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Dihedral {
    flip: bool,
    turns: u8,
}

impl Dihedral {
    fn new(flip: bool, turns: u8) -> Self {
        Self {
            flip,
            turns: turns % 4,
        }
    }

    /// The transform that displays an image with this EXIF orientation upright.
    fn from_exif(orientation: u8) -> Self {
        match orientation {
            2 => Self::new(true, 0),
            3 => Self::new(false, 2),
            4 => Self::new(true, 2),
            5 => Self::new(true, 3),
            6 => Self::new(false, 1),
            7 => Self::new(true, 1),
            8 => Self::new(false, 3),
            _ => Self::new(false, 0),
        }
    }

    fn from_op(op: JpegLosslessOp) -> Self {
        Self::from_exif(match op {
            JpegLosslessOp::Hflip => 2,
            JpegLosslessOp::Rot180 => 3,
            JpegLosslessOp::Vflip => 4,
            JpegLosslessOp::Transpose => 5,
            JpegLosslessOp::Rot90 => 6,
            JpegLosslessOp::Transverse => 7,
            JpegLosslessOp::Rot270 => 8,
        })
    }

    fn then(self, next: Self) -> Self {
        let turns = if next.flip {
            4 - self.turns
        } else {
            self.turns
        };
        Self::new(self.flip ^ next.flip, next.turns + turns)
    }

    fn to_turbojpeg_op(self) -> turbojpeg::TransformOp {
        use turbojpeg::TransformOp as Op;
        match (self.flip, self.turns) {
            (false, 0) => Op::None,
            (false, 1) => Op::Rot90,
            (false, 2) => Op::Rot180,
            (false, _) => Op::Rot270,
            (true, 0) => Op::Hflip,
            (true, 1) => Op::Transverse,
            (true, 2) => Op::Vflip,
            (true, _) => Op::Transpose,
        }
    }
}

fn exif_orientation(jpeg: &[u8]) -> u8 {
    ImageReader::with_format(Cursor::new(jpeg), ImageFormat::Jpeg)
        .into_decoder()
        .ok()
        .and_then(|mut d| d.orientation().ok())
        .map_or(1, |o| o.to_exif())
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum JpegLosslessOp {
    Rot90,
    Rot180,
    Rot270,
    Hflip,
    Vflip,
    Transpose,
    Transverse,
}

impl JpegLosslessOp {
    pub fn description(&self) -> &'static str {
        match self {
            JpegLosslessOp::Rot90 => "Rotate 90° CW",
            JpegLosslessOp::Rot180 => "Rotate 180°",
            JpegLosslessOp::Rot270 => "Rotate 90° CCW",
            JpegLosslessOp::Hflip => "Flip Horizontal",
            JpegLosslessOp::Vflip => "Flip Vertical",
            JpegLosslessOp::Transpose => "Transpose",
            JpegLosslessOp::Transverse => "Transverse",
        }
    }
}

#[derive(Clone, Debug)]
pub struct LosslessJpegConfig {
    pub op: JpegLosslessOp,
    pub create_backup: bool,
    pub trim_partial_mcu: bool,
    pub reset_exif_orientation: bool,
    pub destination_path: Option<PathBuf>,
}

#[derive(Default)]
pub struct ImageEngine {
    pub current: Option<DynamicImage>,
    pub file_path: Option<PathBuf>,
    pub is_modified: bool,
    undo_stack: Vec<DynamicImage>,
    redo_stack: Vec<DynamicImage>,
    file_size: Option<u64>,
    stamp: Option<FileStamp>,
    jpeg_metadata: Vec<u8>,
    /// True while `current` is exactly what decoding `file_path` produced.
    pristine: bool,
}

impl ImageEngine {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn has_image(&self) -> bool {
        self.current.is_some()
    }

    pub fn dimensions(&self) -> (u32, u32) {
        self.current
            .as_ref()
            .map(|img| img.dimensions())
            .unwrap_or((0, 0))
    }

    pub fn file_name(&self) -> String {
        if let Some(ref path) = self.file_path {
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("Untitled")
                .to_string()
        } else if self.has_image() {
            "Untitled (Clipboard)".to_string()
        } else {
            "No Image".to_string()
        }
    }

    pub fn file_size_bytes(&self) -> Option<u64> {
        self.file_size
    }

    pub fn load_file(&mut self, path: &Path) -> Result<(), String> {
        let loaded = decode_file(path)?;
        self.set_loaded(path.to_path_buf(), loaded);
        Ok(())
    }

    pub fn set_loaded(&mut self, path: PathBuf, loaded: LoadedImage) {
        self.file_size = loaded.stamp.map(|(_, len)| len);
        self.stamp = loaded.stamp;
        self.jpeg_metadata = loaded.jpeg_metadata;
        self.current = Some(loaded.image);
        self.file_path = Some(path);
        self.is_modified = false;
        self.pristine = true;
        self.undo_stack.clear();
        self.redo_stack.clear();
    }

    /// Hands back the current image if it still matches its file, so it can be cached.
    /// The engine is left without an image.
    pub fn take_pristine(&mut self) -> Option<(PathBuf, LoadedImage)> {
        if !self.pristine {
            return None;
        }
        let path = self.file_path.clone()?;
        let image = self.current.take()?;
        self.pristine = false;
        let loaded = LoadedImage {
            image,
            stamp: self.stamp,
            jpeg_metadata: std::mem::take(&mut self.jpeg_metadata),
        };
        Some((path, loaded))
    }

    pub fn load_dynamic_image(&mut self, img: DynamicImage, path: Option<PathBuf>) {
        self.is_modified = path.is_none();
        self.current = Some(img);
        self.file_size = path.as_deref().and_then(file_stamp).map(|(_, len)| len);
        self.file_path = path;
        self.stamp = None;
        self.jpeg_metadata.clear();
        self.pristine = false;
        self.undo_stack.clear();
        self.redo_stack.clear();
    }

    /// Replaces the current image with `edit(current)`, moving the old one into history.
    fn apply_edit(&mut self, edit: impl FnOnce(&DynamicImage) -> DynamicImage) -> bool {
        let Some(old) = self.current.take() else {
            return false;
        };
        self.current = Some(edit(&old));
        self.undo_stack.push(old);
        if self.undo_stack.len() > MAX_HISTORY {
            self.undo_stack.remove(0);
        }
        self.redo_stack.clear();
        self.is_modified = true;
        self.pristine = false;
        true
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn undo(&mut self) -> bool {
        if let Some(prev) = self.undo_stack.pop() {
            if let Some(current) = self.current.take() {
                self.redo_stack.push(current);
            }
            self.current = Some(prev);
            self.is_modified = true;
            self.pristine = false;
            true
        } else {
            false
        }
    }

    pub fn redo(&mut self) -> bool {
        if let Some(next) = self.redo_stack.pop() {
            if let Some(current) = self.current.take() {
                self.undo_stack.push(current);
            }
            self.current = Some(next);
            self.is_modified = true;
            self.pristine = false;
            true
        } else {
            false
        }
    }

    pub fn resize(&mut self, new_w: u32, new_h: u32, filter: ResizeFilter) -> bool {
        if new_w == 0 || new_h == 0 || self.dimensions() == (new_w, new_h) {
            return false;
        }
        self.apply_edit(|img| resize_image(img, new_w, new_h, filter))
    }

    pub fn crop(&mut self, x: u32, y: u32, w: u32, h: u32) -> bool {
        let (img_w, img_h) = self.dimensions();
        if w == 0 || h == 0 || x >= img_w || y >= img_h {
            return false;
        }
        let clamped_w = w.min(img_w - x);
        let clamped_h = h.min(img_h - y);
        self.apply_edit(|img| img.crop_imm(x, y, clamped_w, clamped_h))
    }

    pub fn rotate_cw(&mut self) -> bool {
        self.apply_edit(DynamicImage::rotate90)
    }

    pub fn rotate_ccw(&mut self) -> bool {
        self.apply_edit(DynamicImage::rotate270)
    }

    pub fn flip_h(&mut self) -> bool {
        self.apply_edit(DynamicImage::fliph)
    }

    pub fn flip_v(&mut self) -> bool {
        self.apply_edit(DynamicImage::flipv)
    }

    /// Encodes the image and atomically replaces `path`. JPEG output keeps the
    /// metadata of the JPEG it was loaded from.
    pub fn save(&mut self, path: &Path, quality: u8) -> Result<(), String> {
        let current = self
            .current
            .as_ref()
            .ok_or_else(|| "No image to save".to_string())?;

        if crate::heic::is_heic_extension(path) {
            return Err(
                "Saving HEIC/HEIF is not supported; choose PNG, JPEG, WebP, GIF, BMP or TIFF."
                    .to_string(),
            );
        }

        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("png")
            .to_lowercase();

        let format = ImageFormat::from_extension(&ext).unwrap_or(ImageFormat::Png);
        let mut data = Vec::new();

        match format {
            ImageFormat::Jpeg => {
                let rgb = current.to_rgb8();
                image::codecs::jpeg::JpegEncoder::new_with_quality(&mut data, quality)
                    .encode(
                        &rgb,
                        rgb.width(),
                        rgb.height(),
                        image::ExtendedColorType::Rgb8,
                    )
                    .map_err(|e| format!("Failed to encode JPEG: {e}"))?;
                jpeg_meta::insert_segments(&mut data, &self.jpeg_metadata);
                // The pixels are already upright.
                reset_exif_orientation(&mut data);
            }
            _ => {
                current
                    .write_to(&mut Cursor::new(&mut data), format)
                    .map_err(|e| format!("Failed to save image: {e}"))?;
            }
        }

        write_atomic(path, &data).map_err(|e| format!("Failed to write file: {e}"))?;

        self.file_path = Some(path.to_path_buf());
        self.file_size = Some(data.len() as u64);
        self.is_modified = false;
        self.pristine = false;
        Ok(())
    }

    pub fn is_jpeg_file(&self) -> bool {
        if let Some(ref path) = self.file_path
            && let Some(ext) = path.extension().and_then(|e| e.to_str())
        {
            let lower = ext.to_lowercase();
            return lower == "jpg" || lower == "jpeg";
        }
        false
    }

    pub fn is_heic_file(&self) -> bool {
        self.file_path
            .as_deref()
            .is_some_and(crate::heic::is_heic_extension)
    }

    pub fn apply_lossless_jpeg_transform(
        &mut self,
        config: &LosslessJpegConfig,
    ) -> Result<PathBuf, String> {
        let src_path = self
            .file_path
            .as_ref()
            .ok_or_else(|| "No file path associated with the current image.".to_string())?;

        if !src_path.exists() {
            return Err("Source file does not exist on disk.".to_string());
        }

        if !self.is_jpeg_file() {
            return Err(
                "JPG Lossless operations can only be performed on JPEG (.jpg / .jpeg) files."
                    .to_string(),
            );
        }

        let src_bytes =
            std::fs::read(src_path).map_err(|e| format!("Failed to read source JPEG file: {e}"))?;

        // When the orientation tag is being reset, fold it into the transform so the
        // result matches what was on screen plus the requested operation.
        let mut dihedral = Dihedral::from_op(config.op);
        if config.reset_exif_orientation {
            dihedral = Dihedral::from_exif(exif_orientation(&src_bytes)).then(dihedral);
        }

        let mut transform = turbojpeg::Transform::op(dihedral.to_turbojpeg_op());
        transform.trim = config.trim_partial_mcu;
        transform.copy_none = false; // preserve EXIF, ICC profiles, and metadata

        let transformed = turbojpeg::transform(&transform, &src_bytes)
            .map_err(|e| format!("TurboJPEG lossless transform failed: {e}"))?;

        let mut out_bytes = transformed.to_vec();

        if config.reset_exif_orientation {
            reset_exif_orientation(&mut out_bytes);
        }

        let target_path = config
            .destination_path
            .clone()
            .unwrap_or_else(|| src_path.clone());

        // Create .bak backup if requested and saving in place
        if config.create_backup && target_path == *src_path {
            let bak_path = src_path.with_extension("jpg.bak");
            std::fs::copy(src_path, &bak_path)
                .map_err(|e| format!("Failed to create backup, original left untouched: {e}"))?;
        }

        write_atomic(&target_path, &out_bytes)
            .map_err(|e| format!("Failed to write transformed JPEG: {e}"))?;

        Ok(target_path)
    }

    pub fn to_egui_image(&self) -> Option<egui::ColorImage> {
        self.to_display_image(usize::MAX)
    }

    /// The image as shown on screen, scaled down if either side exceeds `max_side`
    /// (the GPU texture limit). The image being edited is not affected.
    pub fn to_display_image(&self, max_side: usize) -> Option<egui::ColorImage> {
        let img = self.current.as_ref()?;
        let (w, h) = img.dimensions();
        let longest = w.max(h) as usize;

        let scaled;
        let img = if longest > max_side {
            let scale = max_side as f64 / longest as f64;
            let fit = |side: u32| ((side as f64 * scale) as u32).clamp(1, max_side as u32);
            scaled = resize_image(img, fit(w), fit(h), ResizeFilter::Triangle);
            &scaled
        } else {
            img
        };

        let size = [img.width() as usize, img.height() as usize];
        Some(match img {
            DynamicImage::ImageRgba8(rgba) => {
                egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw())
            }
            _ => egui::ColorImage::from_rgba_unmultiplied(size, img.to_rgba8().as_raw()),
        })
    }

    pub fn get_metadata(&self) -> Option<ImageMetadata> {
        let current = self.current.as_ref()?;
        let (w, h) = current.dimensions();
        let color_type = match current.color() {
            image::ColorType::Rgb8 => "RGB (24 bpp)".to_string(),
            image::ColorType::Rgba8 => "RGBA with Alpha (32 bpp)".to_string(),
            image::ColorType::L8 => "Grayscale (8 bpp)".to_string(),
            image::ColorType::La8 => "Grayscale with Alpha (16 bpp)".to_string(),
            image::ColorType::Rgb16 => "RGB 16-bit (48 bpp)".to_string(),
            image::ColorType::Rgba16 => "RGBA 16-bit (64 bpp)".to_string(),
            other => format!("{other:?}"),
        };

        fn gcd(mut a: u32, mut b: u32) -> u32 {
            while b != 0 {
                let t = b;
                b = a % b;
                a = t;
            }
            a
        }

        let aspect_ratio_str = if h > 0 {
            let g = gcd(w, h);
            if g > 0 && w / g <= 32 && h / g <= 32 {
                format!("{}:{} ({:.2}:1)", w / g, h / g, w as f64 / h as f64)
            } else {
                format!("{:.2}:1", w as f64 / h as f64)
            }
        } else {
            "N/A".to_string()
        };

        let memory_footprint_bytes = (w as u64) * (h as u64) * 4;

        let mut exif_tags = Vec::new();
        if let Some(ref path) = self.file_path
            && let Ok(file) = std::fs::File::open(path)
        {
            let mut bufreader = std::io::BufReader::new(file);
            let exifreader = exif::Reader::new();
            if let Ok(exif_data) = exifreader.read_from_container(&mut bufreader) {
                for f in exif_data.fields() {
                    exif_tags.push((f.tag.to_string(), f.display_value().to_string()));
                }
            }
        }

        Some(ImageMetadata {
            file_name: self.file_name(),
            file_path: self
                .file_path
                .as_ref()
                .map(|p| p.to_string_lossy().to_string()),
            file_size_bytes: self.file_size_bytes(),
            width: w,
            height: h,
            aspect_ratio_str,
            color_type,
            memory_footprint_bytes,
            exif_tags,
        })
    }
}

#[derive(Clone, Debug, Default)]
pub struct ImageMetadata {
    pub file_name: String,
    pub file_path: Option<String>,
    pub file_size_bytes: Option<u64>,
    pub width: u32,
    pub height: u32,
    pub aspect_ratio_str: String,
    pub color_type: String,
    pub memory_footprint_bytes: u64,
    pub exif_tags: Vec<(String, String)>,
}

/// In-place reset of EXIF Orientation tag to 1 (Normal / top-left) in raw JPEG byte buffer.
/// Returns true if an orientation tag was found and patched, false otherwise.
pub fn reset_exif_orientation(data: &mut [u8]) -> bool {
    let len = data.len();
    if len < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return false;
    }

    let mut pos = 2;
    while pos + 4 <= len {
        if data[pos] != 0xFF {
            break;
        }
        let marker = data[pos + 1];
        if marker == 0xDA || marker == 0xD9 {
            // SOS (Start of Scan) or EOI (End of Image)
            break;
        }
        let seg_len = u16::from_be_bytes([data[pos + 2], data[pos + 3]]) as usize;
        if seg_len < 2 || pos + 2 + seg_len > len {
            break;
        }

        if marker == 0xE1 {
            // APP1 marker
            let app1_data = &mut data[pos + 4..pos + 2 + seg_len];
            if app1_data.len() >= 14 && &app1_data[..6] == b"Exif\0\0" {
                let tiff = &mut app1_data[6..];
                return patch_tiff_orientation(tiff);
            }
        }

        pos += 2 + seg_len;
    }
    false
}

fn patch_tiff_orientation(tiff: &mut [u8]) -> bool {
    if tiff.len() < 8 {
        return false;
    }
    let is_le = if &tiff[0..2] == b"II" && tiff[2..4] == [0x2A, 0x00] {
        true
    } else if &tiff[0..2] == b"MM" && tiff[2..4] == [0x00, 0x2A] {
        false
    } else {
        return false;
    };

    let ifd0_offset = if is_le {
        u32::from_le_bytes([tiff[4], tiff[5], tiff[6], tiff[7]]) as usize
    } else {
        u32::from_be_bytes([tiff[4], tiff[5], tiff[6], tiff[7]]) as usize
    };

    if ifd0_offset + 2 > tiff.len() {
        return false;
    }

    let num_entries = if is_le {
        u16::from_le_bytes([tiff[ifd0_offset], tiff[ifd0_offset + 1]]) as usize
    } else {
        u16::from_be_bytes([tiff[ifd0_offset], tiff[ifd0_offset + 1]]) as usize
    };

    let mut entry_pos = ifd0_offset + 2;
    for _ in 0..num_entries {
        if entry_pos + 12 > tiff.len() {
            break;
        }
        let tag = if is_le {
            u16::from_le_bytes([tiff[entry_pos], tiff[entry_pos + 1]])
        } else {
            u16::from_be_bytes([tiff[entry_pos], tiff[entry_pos + 1]])
        };

        if tag == 0x0112 {
            // Orientation tag (type SHORT = 3, count = 1)
            if is_le {
                tiff[entry_pos + 8] = 1;
                tiff[entry_pos + 9] = 0;
            } else {
                tiff[entry_pos + 8] = 0;
                tiff[entry_pos + 9] = 1;
            }
            return true;
        }
        entry_pos += 12;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};

    fn create_test_image(w: u32, h: u32) -> DynamicImage {
        let mut img = RgbaImage::new(w, h);
        for x in 0..w {
            for y in 0..h {
                img.put_pixel(x, y, Rgba([255, 0, 0, 255]));
            }
        }
        DynamicImage::ImageRgba8(img)
    }

    #[test]
    fn test_initial_state() {
        let mut engine = ImageEngine::new();
        assert!(!engine.has_image());
        assert_eq!(engine.dimensions(), (0, 0));

        engine.load_dynamic_image(create_test_image(200, 100), None);
        assert!(engine.has_image());
        assert_eq!(engine.dimensions(), (200, 100));
        assert!(engine.is_modified);
        assert!(!engine.can_undo());
        assert!(!engine.can_redo());
    }

    #[test]
    fn test_resize_and_undo_redo() {
        let mut engine = ImageEngine::new();
        engine.load_dynamic_image(create_test_image(200, 100), None);

        assert!(engine.resize(400, 300, ResizeFilter::Lanczos3));
        assert_eq!(engine.dimensions(), (400, 300));
        assert!(engine.can_undo());

        // Undo
        assert!(engine.undo());
        assert_eq!(engine.dimensions(), (200, 100));
        assert!(engine.can_redo());

        // Redo
        assert!(engine.redo());
        assert_eq!(engine.dimensions(), (400, 300));
    }

    #[test]
    fn test_crop() {
        let mut engine = ImageEngine::new();
        engine.load_dynamic_image(create_test_image(200, 100), None);

        assert!(engine.crop(50, 20, 100, 60));
        assert_eq!(engine.dimensions(), (100, 60));
    }

    #[test]
    fn test_rotate_and_flip() {
        let mut engine = ImageEngine::new();
        engine.load_dynamic_image(create_test_image(200, 100), None);

        assert!(engine.rotate_cw());
        assert_eq!(engine.dimensions(), (100, 200));

        assert!(engine.rotate_ccw());
        assert_eq!(engine.dimensions(), (200, 100));

        assert!(engine.flip_h());
        assert!(engine.flip_v());
        assert_eq!(engine.dimensions(), (200, 100));
    }

    #[test]
    fn test_save_and_reload() {
        let temp_dir = std::env::temp_dir();
        let mut engine = ImageEngine::new();
        engine.load_dynamic_image(create_test_image(80, 60), None);

        for ext in ["png", "jpg", "webp", "bmp", "gif"] {
            let path = temp_dir.join(format!("imge_test_out.{ext}"));
            let res = engine.save(&path, 90);
            assert!(res.is_ok(), "Failed saving {ext}: {:?}", res);
            assert!(path.exists());

            let mut reloaded = ImageEngine::new();
            assert!(reloaded.load_file(&path).is_ok());
            assert_eq!(reloaded.dimensions(), (80, 60));
            let _ = std::fs::remove_file(path);
        }
    }

    #[test]
    fn test_metadata() {
        let mut engine = ImageEngine::new();
        assert!(engine.get_metadata().is_none());

        engine.load_dynamic_image(create_test_image(1920, 1080), None);
        let meta = engine.get_metadata().expect("Metadata should exist");
        assert_eq!(meta.width, 1920);
        assert_eq!(meta.height, 1080);
        assert_eq!(meta.aspect_ratio_str, "16:9 (1.78:1)");
        assert_eq!(meta.color_type, "RGBA with Alpha (32 bpp)");
        assert_eq!(meta.file_name, "Untitled (Clipboard)");
        assert_eq!(meta.file_path, None);
        assert!(meta.memory_footprint_bytes > 0);
    }

    #[test]
    fn test_turbojpeg_lossless_transform() {
        let temp_dir = std::env::temp_dir();
        let test_path = temp_dir.join("test_lossless_input.jpg");

        // Create an 85x43 test JPEG (non-multiple of 16)
        let mut engine = ImageEngine::new();
        engine.load_dynamic_image(create_test_image(85, 43), None);
        engine.save(&test_path, 90).unwrap();

        let src_bytes = std::fs::read(&test_path).unwrap();
        let mut transform = turbojpeg::Transform::op(turbojpeg::TransformOp::Rot90);
        transform.trim = false;
        let transformed = turbojpeg::transform(&transform, &src_bytes).unwrap();

        let out_img = image::load_from_memory_with_format(&transformed, ImageFormat::Jpeg).unwrap();
        println!(
            "Transformed non-multiple dimensions: {:?}",
            out_img.dimensions()
        );

        let _ = std::fs::remove_file(test_path);
    }

    #[test]
    fn test_engine_lossless_jpeg_transform() {
        let temp_dir = std::env::temp_dir();
        let test_path = temp_dir.join("test_engine_lossless.jpg");
        let bak_path = temp_dir.join("test_engine_lossless.jpg.bak");

        let mut engine = ImageEngine::new();
        engine.load_dynamic_image(create_test_image(160, 96), None);
        engine.save(&test_path, 90).unwrap();
        assert!(engine.is_jpeg_file());

        // Test Rot90 with backup creation
        let config = LosslessJpegConfig {
            op: JpegLosslessOp::Rot90,
            create_backup: true,
            trim_partial_mcu: false,
            reset_exif_orientation: true,
            destination_path: None,
        };

        let result = engine.apply_lossless_jpeg_transform(&config);
        assert!(result.is_ok());
        assert!(bak_path.exists());

        // Reload to check dimensions
        assert!(engine.load_file(&test_path).is_ok());
        assert_eq!(engine.dimensions(), (96, 160));

        // Test Rot180
        let config_180 = LosslessJpegConfig {
            op: JpegLosslessOp::Rot180,
            create_backup: false,
            trim_partial_mcu: false,
            reset_exif_orientation: true,
            destination_path: None,
        };
        assert!(engine.apply_lossless_jpeg_transform(&config_180).is_ok());
        assert!(engine.load_file(&test_path).is_ok());
        assert_eq!(engine.dimensions(), (96, 160));

        let _ = std::fs::remove_file(&test_path);
        let _ = std::fs::remove_file(&bak_path);
    }

    #[test]
    fn test_display_image_respects_texture_limit() {
        let mut engine = ImageEngine::new();
        engine.load_dynamic_image(create_test_image(5000, 10), None);
        let shown = engine.to_display_image(2048).unwrap();
        assert_eq!(shown.size, [2048, 4]);
        assert_eq!(engine.dimensions(), (5000, 10));
    }

    /// Minimal EXIF APP1 segment holding only an orientation tag.
    fn exif_segment(orientation: u8) -> Vec<u8> {
        let mut seg = vec![0xFF, 0xE1, 0x00, 0x22];
        seg.extend_from_slice(b"Exif\0\0II*\0\x08\0\0\0\x01\0");
        seg.extend_from_slice(&[0x12, 0x01, 3, 0, 1, 0, 0, 0, orientation, 0, 0, 0]);
        seg.extend_from_slice(&[0, 0, 0, 0]);
        seg
    }

    fn write_oriented_jpeg(name: &str, w: u32, h: u32, orientation: u8) -> PathBuf {
        let path = std::env::temp_dir().join(format!("{name}_{}.jpg", std::process::id()));
        let mut engine = ImageEngine::new();
        engine.load_dynamic_image(create_test_image(w, h), None);
        engine.save(&path, 90).unwrap();
        let mut data = std::fs::read(&path).unwrap();
        jpeg_meta::insert_segments(&mut data, &exif_segment(orientation));
        std::fs::write(&path, data).unwrap();
        path
    }

    #[test]
    fn test_exif_orientation_applied_and_kept_metadata_on_save() {
        let path = write_oriented_jpeg("imge_orient", 64, 32, 6);

        let mut engine = ImageEngine::new();
        engine.load_file(&path).unwrap();
        assert_eq!(engine.dimensions(), (32, 64));

        engine.save(&path, 90).unwrap();
        let data = std::fs::read(&path).unwrap();
        assert!(
            !jpeg_meta::extract_segments(&data).is_empty(),
            "EXIF lost on save"
        );
        assert_eq!(exif_orientation(&data), 1);
        engine.load_file(&path).unwrap();
        assert_eq!(engine.dimensions(), (32, 64), "must not rotate twice");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn test_lossless_rotate_respects_orientation() {
        // Stored 64x32, displayed 32x64. Rotating what is displayed gives 64x32.
        let path = write_oriented_jpeg("imge_orient_lossless", 64, 32, 6);
        let mut engine = ImageEngine::new();
        engine.load_file(&path).unwrap();

        let config = LosslessJpegConfig {
            op: JpegLosslessOp::Rot90,
            create_backup: false,
            trim_partial_mcu: false,
            reset_exif_orientation: true,
            destination_path: None,
        };
        engine.apply_lossless_jpeg_transform(&config).unwrap();
        engine.load_file(&path).unwrap();
        assert_eq!(engine.dimensions(), (64, 32));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn test_dihedral_composition_matches_pixels() {
        let img = DynamicImage::ImageRgba8(RgbaImage::from_fn(3, 2, |x, y| {
            Rgba([x as u8, y as u8, 0, 255])
        }));
        let apply = |img: &DynamicImage, d: Dihedral| {
            let mut out = if d.flip { img.fliph() } else { img.clone() };
            for _ in 0..d.turns {
                out = out.rotate90();
            }
            out
        };
        for a in 1..=8 {
            let mut expected = img.clone();
            expected.apply_orientation(Orientation::from_exif(a).unwrap());
            assert_eq!(
                apply(&img, Dihedral::from_exif(a)),
                expected,
                "orientation {a}"
            );

            for b in 1..=8 {
                let (a, b) = (Dihedral::from_exif(a), Dihedral::from_exif(b));
                assert_eq!(apply(&img, a.then(b)), apply(&apply(&img, a), b));
            }
        }
    }
}
