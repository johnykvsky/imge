use eframe::egui;
use fast_image_resize as fir;
use image::metadata::Orientation;
use image::{
    DynamicImage, GenericImageView, ImageDecoder, ImageFormat, ImageReader, imageops::FilterType,
};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use crate::atomic_file::write_atomic;
use crate::color;
use crate::jpeg_meta;

const MAX_HISTORY: usize = 3;

/// Largest image a resize may produce, about 1 GB as RGBA.
pub const MAX_RESIZE_PIXELS: u64 = 250_000_000;

/// Largest decoded image to open, in bytes. A tiny broken file can claim any size.
const MAX_DECODED_BYTES: u64 = 2 << 30;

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

/// Refuses sizes that would exhaust memory, which would abort the whole app.
/// `src_pixels` is the size of the source: shrinking is always allowed.
pub fn check_resize(w: u32, h: u32, src_pixels: u64) -> Result<(), String> {
    let pixels = u64::from(w) * u64::from(h);
    if pixels > MAX_RESIZE_PIXELS.max(src_pixels) {
        return Err(format!(
            "{w} × {h} px is too large (limit: {} megapixels)",
            MAX_RESIZE_PIXELS / 1_000_000
        ));
    }
    Ok(())
}

/// A resize that can run on a background thread.
pub struct ResizeJob {
    image: Arc<DynamicImage>,
    width: u32,
    height: u32,
    filter: ResizeFilter,
}

impl ResizeJob {
    pub fn run(self) -> Result<DynamicImage, String> {
        // Allocating the image itself would abort on failure, so try the size first.
        let bytes = u64::from(self.width)
            * u64::from(self.height)
            * u64::from(self.image.color().bytes_per_pixel());
        usize::try_from(bytes)
            .ok()
            .and_then(|n| Vec::<u8>::new().try_reserve_exact(n).ok())
            .ok_or_else(|| "Not enough memory to resize the image".to_string())?;
        Ok(resize_image(
            &self.image,
            self.width,
            self.height,
            self.filter,
        ))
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
    pub image: Arc<DynamicImage>,
    pub stamp: Option<FileStamp>,
    jpeg_metadata: Vec<u8>,
    icc_profile: Option<Vec<u8>>,
    /// The file holds more frames, pages or sizes than the one that was decoded.
    multi_frame: bool,
    /// What the file really is, whatever its name says. None for HEIC.
    format: Option<ImageFormat>,
    /// EXIF data of a HEIC file, cleaned for other formats.
    heic_exif: Option<Vec<u8>>,
}

/// True if saving over this file would drop animation frames, pages, icon sizes, or the
/// video of a motion photo.
fn has_multiple_frames(data: &[u8], format: ImageFormat) -> bool {
    use image::codecs::{png::PngDecoder, webp::WebPDecoder};

    match format {
        ImageFormat::Gif => gif_has_second_frame(data).unwrap_or(false),
        ImageFormat::Png => {
            PngDecoder::new(Cursor::new(data)).is_ok_and(|d| d.is_apng().unwrap_or(false))
        }
        ImageFormat::WebP => WebPDecoder::new(Cursor::new(data)).is_ok_and(|d| d.has_animation()),
        ImageFormat::Tiff => tiff_has_second_page(data).unwrap_or(false),
        ImageFormat::Jpeg => jpeg_meta::has_extras(data),
        ImageFormat::Ico => data.get(4..6).is_some_and(|n| n[0] > 1 || n[1] > 0),
        _ => false,
    }
}

/// Walks the blocks of a GIF without decoding pixels, whose claimed size may be absurd.
fn gif_has_second_frame(data: &[u8]) -> Option<bool> {
    let color_table = |flags: u8| match flags & 0x80 {
        0 => 0,
        _ => 3 << ((flags & 7) + 1),
    };
    let mut pos = 13 + color_table(*data.get(10)?);
    let mut frames = 0;
    loop {
        match *data.get(pos)? {
            // Extension: a label, then sub-blocks.
            0x21 => pos += 2,
            // Image: position and size, flags, color table, code size, then sub-blocks.
            0x2C => {
                frames += 1;
                if frames > 1 {
                    return Some(true);
                }
                pos += 11 + color_table(*data.get(pos + 9)?);
            }
            _ => return Some(false),
        }
        // Sub-blocks start with their length; an empty one ends the list.
        loop {
            let len = usize::from(*data.get(pos)?);
            pos += 1 + len;
            if len == 0 {
                break;
            }
        }
    }
}

/// Follows the link from the first TIFF page to the next one.
fn tiff_has_second_page(data: &[u8]) -> Option<bool> {
    let little_endian = data.starts_with(b"II");
    let read = |at: usize, len: usize| -> Option<usize> {
        let bytes = data.get(at..at.checked_add(len)?)?;
        let push = |acc: u64, b: &u8| (acc << 8) | u64::from(*b);
        let value = if little_endian {
            bytes.iter().rev().fold(0, push)
        } else {
            bytes.iter().fold(0, push)
        };
        usize::try_from(value).ok()
    };
    // BigTIFF (version 43) uses wider fields.
    let (first, count_len, entry_len, link_len) = match read(2, 2)? {
        43 => (read(8, 8)?, 8, 20, 8),
        _ => (read(4, 4)?, 2, 12, 4),
    };
    let entries = read(first, count_len)?.checked_mul(entry_len)?;
    let link = first.checked_add(count_len)?.checked_add(entries)?;
    Some(read(link, link_len)? != 0)
}

/// Reads and decodes an image. Safe to call from a background thread.
pub fn decode_file(path: &Path) -> Result<LoadedImage, String> {
    let fail = |e: &dyn std::fmt::Display| format!("Failed to open image: {e}");
    let stamp = file_stamp(path);
    let data = std::fs::read(path).map_err(|e| fail(&e))?;

    // Decide by content, not name: a misnamed JPEG still opens normally.
    if crate::heic::is_heic_data(&data) {
        let decoded = crate::heic::decode(path).map_err(|e| fail(&e))?;
        let heic_exif = decoded.exif.map(|mut exif| {
            jpeg_meta::remove_exif_thumbnail(&mut exif);
            // The pixels are already upright.
            patch_tiff_orientation(&mut exif);
            exif
        });
        return Ok(LoadedImage {
            image: Arc::new(decoded.image),
            stamp,
            jpeg_metadata: heic_exif
                .as_deref()
                .map(jpeg_meta::exif_segment)
                .unwrap_or_default(),
            icc_profile: decoded.icc_profile,
            multi_frame: false,
            format: None,
            heic_exif,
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
    let format = reader.format();
    let multi_frame = format.is_some_and(|format| has_multiple_frames(&data, format));
    let mut decoder = reader.into_decoder().map_err(|e| fail(&e))?;
    // `into_decoder` does not limit the size of the image itself.
    if decoder.total_bytes() > MAX_DECODED_BYTES {
        let (w, h) = decoder.dimensions();
        return Err(fail(&format!("{w} × {h} px is too large")));
    }
    let icc_profile = if format == Some(ImageFormat::Tiff) {
        // With the limits set by ImageReader, the TIFF decoder never finds the profile.
        image::codecs::tiff::TiffDecoder::new(Cursor::new(&data))
            .and_then(|mut tiff| tiff.icc_profile())
    } else {
        decoder.icc_profile()
    }
    .ok()
    .flatten();
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut image = DynamicImage::from_decoder(decoder).map_err(|e| fail(&e))?;
    image.apply_orientation(orientation);

    Ok(LoadedImage {
        image: Arc::new(image),
        stamp,
        jpeg_metadata: jpeg_meta::extract_segments(&data),
        icc_profile,
        multi_frame,
        format,
        heic_exif: None,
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

/// What to do with edge pixels that do not fill a whole JPEG block. Those cannot be
/// moved losslessly to the opposite edge.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EdgePolicy {
    /// Change nothing and report `LosslessError::PartialEdge`.
    Refuse,
    /// Cut them off (up to 15 pixels).
    Trim,
    /// Leave them where they are, as a visibly misplaced strip.
    Keep,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum LosslessError {
    PartialEdge,
    /// The file has further pictures, such as an HDR brightness map, that would no
    /// longer match.
    ExtraPictures,
    Failed(String),
}

impl std::fmt::Display for LosslessError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PartialEdge => f.write_str("the image edges do not fill whole JPEG blocks"),
            Self::ExtraPictures => f.write_str("the file holds further pictures"),
            Self::Failed(message) => f.write_str(message),
        }
    }
}

impl From<String> for LosslessError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

#[derive(Clone, Debug)]
pub struct LosslessJpegConfig {
    pub op: JpegLosslessOp,
    pub create_backup: bool,
    pub edges: EdgePolicy,
    /// Go ahead although further pictures in the file have to be left out.
    pub drop_extra_pictures: bool,
    pub reset_exif_orientation: bool,
    pub destination_path: Option<PathBuf>,
}

/// A lossless transform of a file on disk that can run on a background thread.
pub struct LosslessJob {
    src_path: PathBuf,
    config: LosslessJpegConfig,
}

impl LosslessJob {
    /// Returns the path that was written.
    pub fn run(self) -> Result<PathBuf, LosslessError> {
        let Self { src_path, config } = self;
        let src_bytes = std::fs::read(&src_path)
            .map_err(|e| format!("Failed to read source JPEG file: {e}"))?;

        if !config.drop_extra_pictures && jpeg_meta::has_listed_pictures(&src_bytes) {
            return Err(LosslessError::ExtraPictures);
        }

        // When the orientation tag is being reset, fold it into the transform so the
        // result matches what was on screen plus the requested operation.
        let mut dihedral = Dihedral::from_op(config.op);
        if config.reset_exif_orientation {
            dihedral = Dihedral::from_exif(exif_orientation(&src_bytes)).then(dihedral);
        }

        let mut transform = turbojpeg::Transform::op(dihedral.to_turbojpeg_op());
        transform.trim = config.edges == EdgePolicy::Trim;
        transform.perfect = config.edges == EdgePolicy::Refuse;
        transform.copy_none = false; // preserve EXIF, ICC profiles, and metadata

        let transformed = turbojpeg::transform(&transform, &src_bytes).map_err(|e| {
            // If only the "perfect" requirement fails, the edges are the problem.
            transform.perfect = false;
            if config.edges == EdgePolicy::Refuse
                && turbojpeg::transform(&transform, &src_bytes).is_ok()
            {
                LosslessError::PartialEdge
            } else {
                LosslessError::Failed(format!("TurboJPEG lossless transform failed: {e}"))
            }
        })?;
        let mut out_bytes = transformed.to_vec();

        if config.reset_exif_orientation {
            reset_exif_orientation(&mut out_bytes);
        }
        jpeg_meta::drop_outdated_previews(&mut out_bytes);
        // The video of a motion photo, for example. Programs find it from the end.
        out_bytes.extend_from_slice(&jpeg_meta::appended_data(&src_bytes));

        let target_path = config.destination_path.unwrap_or_else(|| src_path.clone());
        if config.create_backup && target_path == src_path {
            create_backup(&src_path)
                .map_err(|e| format!("Failed to create backup, original left untouched: {e}"))?;
        }

        write_atomic(&target_path, &out_bytes)
            .map_err(|e| format!("Failed to write transformed JPEG: {e}"))?;
        Ok(target_path)
    }
}

/// Copies `path` to `<name>.bak`, or `<name>.bak2` and so on: an existing backup may be
/// the only copy of the original, so it is never replaced.
fn create_backup(path: &Path) -> std::io::Result<PathBuf> {
    for n in 1.. {
        let mut name = path.as_os_str().to_owned();
        name.push(".bak");
        if n > 1 {
            name.push(n.to_string());
        }
        let backup = PathBuf::from(name);
        match std::fs::File::create_new(&backup) {
            Ok(_) => {
                return match std::fs::copy(path, &backup) {
                    Ok(_) => Ok(backup),
                    Err(e) => {
                        let _ = std::fs::remove_file(&backup);
                        Err(e)
                    }
                };
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

/// Choices that apply when saving as JPEG.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct JpegOptions {
    pub quality: u8,
    /// Shown through transparent pixels, which JPEG cannot store.
    pub background: [u8; 3],
}

impl Default for JpegOptions {
    fn default() -> Self {
        Self {
            quality: 90,
            background: [255; 3],
        }
    }
}

pub fn is_jpeg_path(path: &Path) -> bool {
    ImageFormat::from_path(path).is_ok_and(|format| format == ImageFormat::Jpeg)
}

/// The format that a file of this name is written in.
fn format_for(path: &Path) -> ImageFormat {
    ImageFormat::from_path(path).unwrap_or(ImageFormat::Png)
}

/// Encodes an image and writes it to disk; can run on a background thread.
pub struct SaveJob {
    image: Arc<DynamicImage>,
    path: PathBuf,
    options: JpegOptions,
    jpeg_metadata: Vec<u8>,
    icc_profile: Option<Vec<u8>>,
    heic_exif: Option<Vec<u8>>,
}

pub struct SavedFile {
    pub path: PathBuf,
    len: u64,
    stamp: Option<FileStamp>,
}

impl SaveJob {
    pub fn run(self) -> Result<SavedFile, String> {
        let data = self.encode()?;
        write_atomic(&self.path, &data).map_err(|e| format!("Failed to write file: {e}"))?;
        Ok(SavedFile {
            stamp: file_stamp(&self.path),
            path: self.path,
            len: data.len() as u64,
        })
    }

    fn encode(&self) -> Result<Vec<u8>, String> {
        use image::ImageEncoder;
        use image::codecs::{
            jpeg::JpegEncoder, png::PngEncoder, tiff::TiffEncoder, webp::WebPEncoder,
        };

        let format = format_for(&self.path);
        let img = &*self.image;
        let icc = self.icc_profile.as_deref();
        let fail = |e: image::ImageError| format!("Failed to save image: {e}");
        let mut data = Vec::new();

        match format {
            ImageFormat::Jpeg => {
                let rgb = flatten(img, self.options.background);
                let mut encoder = JpegEncoder::new_with_quality(&mut data, self.options.quality);
                if let Some(icc) = icc.filter(|icc| color::profile_fits(icc, true)) {
                    let _ = encoder.set_icc_profile(icc.to_vec());
                }
                encoder
                    .write_image(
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
            ImageFormat::Png | ImageFormat::WebP | ImageFormat::Tiff => {
                let img = compatible_with(img, format);
                let icc = icc
                    .filter(|icc| color::profile_fits(icc, img.color().has_color()))
                    .map(<[u8]>::to_vec);
                // These fail only for formats without support for them.
                macro_rules! encode {
                    ($encoder:expr) => {{
                        let mut encoder = $encoder;
                        if let Some(icc) = icc {
                            let _ = encoder.set_icc_profile(icc);
                        }
                        if let Some(exif) = &self.heic_exif {
                            let _ = encoder.set_exif_metadata(exif.clone());
                        }
                        img.write_with_encoder(encoder).map_err(fail)?;
                    }};
                }
                match format {
                    ImageFormat::Png => encode!(PngEncoder::new(&mut data)),
                    ImageFormat::WebP => encode!(WebPEncoder::new_lossless(&mut data)),
                    _ => encode!(TiffEncoder::new(Cursor::new(&mut data))),
                }
            }
            _ => {
                // These formats cannot carry a color profile, so convert the pixels.
                let mut rgba = img.to_rgba8();
                if let Some(icc) = icc.filter(|icc| color::profile_fits(icc, true)) {
                    color::convert_to_srgb(&mut rgba, icc);
                }
                DynamicImage::ImageRgba8(rgba)
                    .write_to(&mut Cursor::new(&mut data), format)
                    .map_err(fail)?;
            }
        }
        Ok(data)
    }
}

/// Converts pixel types that the encoder for `format` does not accept.
fn compatible_with(img: &DynamicImage, format: ImageFormat) -> std::borrow::Cow<'_, DynamicImage> {
    use image::ColorType;
    use std::borrow::Cow;

    match (img.color(), format) {
        (ColorType::La8, ImageFormat::Tiff) => Cow::Owned(img.to_rgba8().into()),
        (ColorType::La16, ImageFormat::Tiff) => Cow::Owned(img.to_rgba16().into()),
        (ColorType::Rgb32F, ImageFormat::Png) => Cow::Owned(img.to_rgb16().into()),
        (ColorType::Rgba32F, ImageFormat::Png) => Cow::Owned(img.to_rgba16().into()),
        _ => Cow::Borrowed(img),
    }
}

/// Removes transparency by painting the image over `background`.
fn flatten(img: &DynamicImage, background: [u8; 3]) -> image::RgbImage {
    if !img.color().has_alpha() {
        return img.to_rgb8();
    }
    let rgba = img.to_rgba8();
    let mut rgb = image::RgbImage::new(rgba.width(), rgba.height());
    for (dst, src) in rgb.pixels_mut().zip(rgba.pixels()) {
        let alpha = u32::from(src[3]);
        for c in 0..3 {
            let mixed = u32::from(src[c]) * alpha + u32::from(background[c]) * (255 - alpha);
            dst[c] = ((mixed + 127) / 255) as u8;
        }
    }
    rgb
}

#[derive(Default)]
pub struct ImageEngine {
    pub current: Option<Arc<DynamicImage>>,
    pub file_path: Option<PathBuf>,
    pub is_modified: bool,
    undo_stack: Vec<Arc<DynamicImage>>,
    redo_stack: Vec<Arc<DynamicImage>>,
    file_size: Option<u64>,
    stamp: Option<FileStamp>,
    jpeg_metadata: Vec<u8>,
    icc_profile: Option<Vec<u8>>,
    multi_frame: bool,
    /// What the file really is, whatever its name says. None for HEIC.
    format: Option<ImageFormat>,
    heic_exif: Option<Vec<u8>>,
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
                .map_or("Untitled".into(), |n| n.to_string_lossy())
                .into_owned()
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
        self.icc_profile = loaded.icc_profile;
        self.multi_frame = loaded.multi_frame;
        self.format = loaded.format;
        self.heic_exif = loaded.heic_exif;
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
            icc_profile: self.icc_profile.take(),
            multi_frame: self.multi_frame,
            format: self.format,
            heic_exif: self.heic_exif.take(),
        };
        Some((path, loaded))
    }

    pub fn load_dynamic_image(&mut self, img: DynamicImage, path: Option<PathBuf>) {
        self.is_modified = path.is_none();
        self.current = Some(Arc::new(img));
        self.file_size = path.as_deref().and_then(file_stamp).map(|(_, len)| len);
        self.format = path.as_deref().map(format_for);
        self.heic_exif = None;
        self.file_path = path;
        self.stamp = None;
        self.jpeg_metadata.clear();
        self.icc_profile = None;
        self.multi_frame = false;
        self.pristine = false;
        self.undo_stack.clear();
        self.redo_stack.clear();
    }

    /// Replaces the current image with `edit(current)`, moving the old one into history.
    fn apply_edit(&mut self, edit: impl FnOnce(&DynamicImage) -> DynamicImage) -> bool {
        let Some(new) = self.current.as_deref().map(edit) else {
            return false;
        };
        self.finish_edit(new)
    }

    /// Makes `new` the current image, moving the old one into history.
    pub fn finish_edit(&mut self, new: DynamicImage) -> bool {
        let Some(old) = self.current.replace(Arc::new(new)) else {
            return false;
        };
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
        match self.resize_job(new_w, new_h, filter).map(ResizeJob::run) {
            Some(Ok(resized)) => self.finish_edit(resized),
            _ => false,
        }
    }

    /// None if there is nothing to do or the size is not acceptable.
    pub fn resize_job(&self, width: u32, height: u32, filter: ResizeFilter) -> Option<ResizeJob> {
        let (w, h) = self.dimensions();
        if width == 0
            || height == 0
            || (w, h) == (width, height)
            || check_resize(width, height, u64::from(w) * u64::from(h)).is_err()
        {
            return None;
        }
        Some(ResizeJob {
            image: self.current.clone()?,
            width,
            height,
            filter,
        })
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
        let options = JpegOptions {
            quality,
            ..Default::default()
        };
        let saved = self.save_job(path, options)?.run()?;
        self.finish_save(saved);
        Ok(())
    }

    pub fn save_job(&self, path: &Path, options: JpegOptions) -> Result<SaveJob, String> {
        let image = self
            .current
            .clone()
            .ok_or_else(|| "No image to save".to_string())?;

        if crate::heic::is_heic_extension(path) {
            return Err(
                "Saving HEIC/HEIF is not supported; choose PNG, JPEG, WebP, GIF, BMP or TIFF."
                    .to_string(),
            );
        }
        Ok(SaveJob {
            image,
            path: path.to_path_buf(),
            options,
            jpeg_metadata: self.jpeg_metadata.clone(),
            icc_profile: self.icc_profile.clone(),
            heic_exif: self.heic_exif.clone(),
        })
    }

    pub fn finish_save(&mut self, saved: SavedFile) {
        self.format = Some(format_for(&saved.path));
        self.file_path = Some(saved.path);
        self.file_size = Some(saved.len);
        self.stamp = saved.stamp;
        self.is_modified = false;
        self.pristine = false;
        self.multi_frame = false;
    }

    /// True if the open file holds frames, pages or sizes besides the one shown.
    pub fn is_multi_frame(&self) -> bool {
        self.multi_frame
    }

    /// True if `path` is the open file and another program changed it since.
    pub fn changed_on_disk(&self, path: &Path) -> bool {
        self.stamp.is_some()
            && self.file_path.as_deref() == Some(path)
            && file_stamp(path).is_some_and(|now| Some(now) != self.stamp)
    }

    /// True if saving under the current name writes the format the file has now. Not so
    /// for HEIC, which cannot be written, and for files whose name is misleading.
    pub fn name_fits_format(&self) -> bool {
        self.file_path
            .as_deref()
            .is_some_and(|path| self.format == Some(format_for(path)))
    }

    /// The current file name, with an extension that says what the file really is.
    pub fn name_for_saving(&self) -> Option<PathBuf> {
        let name = Path::new(self.file_path.as_ref()?.file_name()?);
        if self.name_fits_format() && name.extension().is_some() {
            return Some(name.to_path_buf());
        }
        let ext = self.format.map_or("png", |f| f.extensions_str()[0]);
        if crate::heic::is_heic_extension(name) || ImageFormat::from_path(name).is_ok() {
            return Some(name.with_extension(ext));
        }
        // Not an image extension, so it is part of the name.
        let mut name = name.as_os_str().to_owned();
        name.push(".");
        name.push(ext);
        Some(name.into())
    }

    pub fn has_transparency(&self) -> bool {
        self.current.as_deref().is_some_and(|img| match img {
            DynamicImage::ImageRgba8(rgba) => rgba.pixels().any(|p| p[3] != 255),
            _ if img.color().has_alpha() => img.to_rgba8().pixels().any(|p| p[3] != 255),
            _ => false,
        })
    }

    pub fn is_jpeg_file(&self) -> bool {
        self.file_path.is_some() && self.format == Some(ImageFormat::Jpeg)
    }

    pub fn apply_lossless_jpeg_transform(
        &self,
        config: &LosslessJpegConfig,
    ) -> Result<PathBuf, LosslessError> {
        self.lossless_job(config.clone())?.run()
    }

    pub fn lossless_job(&self, config: LosslessJpegConfig) -> Result<LosslessJob, String> {
        let src_path = self
            .file_path
            .clone()
            .ok_or_else(|| "No file path associated with the current image.".to_string())?;
        if !src_path.exists() {
            return Err("Source file does not exist on disk.".to_string());
        }
        if !self.is_jpeg_file() {
            return Err("JPG Lossless operations can only be performed on JPEG files.".to_string());
        }
        Ok(LosslessJob { src_path, config })
    }

    pub fn to_egui_image(&self) -> Option<egui::ColorImage> {
        self.to_display_image(usize::MAX)
    }

    /// The image as shown on screen, scaled down if either side exceeds `max_side`
    /// (the GPU texture limit). The image being edited is not affected.
    pub fn to_display_image(&self, max_side: usize) -> Option<egui::ColorImage> {
        let img = self.current.as_deref()?;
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

    fn temp_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("imge_{}_{name}", std::process::id()))
    }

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
        let mut engine = ImageEngine::new();
        engine.load_dynamic_image(create_test_image(80, 60), None);

        for ext in ["png", "jpg", "webp", "bmp", "gif"] {
            let path = temp_path(&format!("save.{ext}"));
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
        let test_path = temp_path("lossless_input.jpg");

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
        let test_path = temp_path("engine_lossless.jpg");
        let bak_path = temp_path("engine_lossless.jpg.bak");

        let mut engine = ImageEngine::new();
        engine.load_dynamic_image(create_test_image(160, 96), None);
        engine.save(&test_path, 90).unwrap();
        assert!(engine.is_jpeg_file());

        // Test Rot90 with backup creation
        let config = LosslessJpegConfig {
            op: JpegLosslessOp::Rot90,
            create_backup: true,
            edges: EdgePolicy::Refuse,
            drop_extra_pictures: false,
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
            edges: EdgePolicy::Refuse,
            drop_extra_pictures: false,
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
        assert_eq!(shown.resolution(), [2048, 4]);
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
            edges: EdgePolicy::Refuse,
            drop_extra_pictures: false,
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

    #[test]
    fn test_resize_refuses_huge_sizes() {
        let mut engine = ImageEngine::new();
        engine.load_dynamic_image(create_test_image(10, 10), None);
        assert!(!engine.resize(100_000, 100_000, ResizeFilter::Nearest));
        assert_eq!(engine.dimensions(), (10, 10));
        assert!(check_resize(20_000, 20_000, 0).is_err());
        assert!(check_resize(20_000, 20_000, 500_000_000).is_ok());
    }

    #[test]
    fn test_every_pixel_type_saves_to_every_format() {
        let images = [
            DynamicImage::new_luma8(8, 8),
            DynamicImage::new_luma_a8(8, 8),
            DynamicImage::new_rgb8(8, 8),
            DynamicImage::new_rgba8(8, 8),
            DynamicImage::new_luma16(8, 8),
            DynamicImage::new_luma_a16(8, 8),
            DynamicImage::new_rgb16(8, 8),
            DynamicImage::new_rgba16(8, 8),
            DynamicImage::new_rgb32f(8, 8),
            DynamicImage::new_rgba32f(8, 8),
        ];
        for img in images {
            let color = img.color();
            let mut engine = ImageEngine::new();
            engine.load_dynamic_image(img, None);
            for ext in ["png", "jpg", "webp", "gif", "bmp", "tiff", "ico"] {
                let path = temp_path(&format!("matrix.{ext}"));
                engine
                    .save(&path, 90)
                    .unwrap_or_else(|e| panic!("{color:?} to {ext}: {e}"));
                assert!(decode_file(&path).is_ok(), "{color:?} to {ext}");
                std::fs::remove_file(path).unwrap();
            }
        }
    }

    #[test]
    fn test_transparency_is_flattened_onto_background() {
        let img = RgbaImage::from_pixel(1, 1, Rgba([0, 0, 0, 0])).into();
        assert_eq!(flatten(&img, [255, 255, 255]).get_pixel(0, 0).0, [255; 3]);
        assert_eq!(flatten(&img, [1, 2, 3]).get_pixel(0, 0).0, [1, 2, 3]);
        let half = RgbaImage::from_pixel(1, 1, Rgba([200, 0, 0, 128])).into();
        assert_eq!(flatten(&half, [0; 3]).get_pixel(0, 0).0, [100, 0, 0]);
        let opaque = RgbaImage::from_pixel(1, 1, Rgba([9, 8, 7, 255])).into();
        assert_eq!(flatten(&opaque, [255; 3]).get_pixel(0, 0).0, [9, 8, 7]);
    }

    #[test]
    fn test_gif_with_absurd_size_is_refused() {
        // Claims 65535 × 65535 pixels, which would take 17 GB to decode.
        let mut gif = b"GIF89a\xff\xff\xff\xff\x80\0\0\0\0\0\xff\xff\xff".to_vec();
        let frame = b"\x2c\0\0\0\0\x01\0\x01\0\0\x02\x02\x44\x01\0";
        gif.extend_from_slice(frame);
        assert_eq!(gif_has_second_frame(&gif), None, "truncated");
        gif.push(0x3b);
        assert_eq!(gif_has_second_frame(&gif), Some(false));

        let path = std::env::temp_dir().join(format!("imge_huge_{}.gif", std::process::id()));
        std::fs::write(&path, &gif).unwrap();
        assert!(decode_file(&path).is_err_and(|e| e.contains("too large")));
        std::fs::remove_file(path).unwrap();

        gif.pop();
        gif.extend_from_slice(b"\x21\xf9\x04\0\0\0\0\0");
        gif.extend_from_slice(frame);
        assert_eq!(gif_has_second_frame(&gif), Some(true));
    }

    #[test]
    fn test_detects_multiple_frames() {
        let gif = |frames: u8| {
            let mut data = Vec::new();
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut data);
            for i in 0..frames {
                let frame = RgbaImage::from_pixel(4, 4, Rgba([i * 90, 0, 0, 255]));
                encoder.encode_frame(image::Frame::new(frame)).unwrap();
            }
            drop(encoder);
            data
        };
        assert!(!has_multiple_frames(&gif(1), ImageFormat::Gif));
        assert!(has_multiple_frames(&gif(3), ImageFormat::Gif));

        let mut tiff = Vec::new();
        create_test_image(4, 4)
            .write_to(&mut Cursor::new(&mut tiff), ImageFormat::Tiff)
            .unwrap();
        assert_eq!(tiff_has_second_page(&tiff), Some(false));
        // Header, an empty first page, and a link to a second one, in both byte orders.
        assert_eq!(
            tiff_has_second_page(b"II*\0\x08\0\0\0\0\0\x20\0\0\0"),
            Some(true)
        );
        assert_eq!(
            tiff_has_second_page(b"MM\0*\0\0\0\x08\0\0\0\0\0\x20"),
            Some(true)
        );
        assert_eq!(tiff_has_second_page(b"II*\0\xff\xff\xff\xff"), None);
    }

    #[test]
    fn test_color_profile_survives_every_format_that_supports_it() {
        let icc = moxcms::ColorProfile::new_display_p3().encode().unwrap();
        let source = temp_path("p3.png");
        let mut data = Vec::new();
        let mut encoder = image::codecs::png::PngEncoder::new(&mut data);
        image::ImageEncoder::set_icc_profile(&mut encoder, icc.clone()).unwrap();
        create_test_image(8, 8).write_with_encoder(encoder).unwrap();
        std::fs::write(&source, data).unwrap();

        for ext in ["png", "jpg", "webp", "tiff"] {
            let mut engine = ImageEngine::new();
            engine.load_file(&source).unwrap();
            engine.rotate_cw();
            let path = temp_path(&format!("p3_out.{ext}"));
            engine.save(&path, 90).unwrap();
            let loaded = decode_file(&path).unwrap();
            assert_eq!(loaded.icc_profile.as_ref(), Some(&icc), "{ext}");
            std::fs::remove_file(path).unwrap();
        }

        // BMP has no room for the profile, so the pixels are converted instead:
        // Display P3 (200, 100, 50) lies outside plain sRGB (200, 100, 50).
        let mut engine = ImageEngine::new();
        engine.load_file(&source).unwrap();
        engine.current = Some(Arc::new(
            RgbaImage::from_pixel(8, 8, Rgba([200, 100, 50, 255])).into(),
        ));
        let path = temp_path("p3_out.bmp");
        engine.save(&path, 90).unwrap();
        let pixel = decode_file(&path)
            .unwrap()
            .image
            .to_rgb8()
            .get_pixel(0, 0)
            .0;
        assert!(pixel[0] > 205 && pixel[2] < 45, "not converted: {pixel:?}");
        std::fs::remove_file(path).unwrap();
        std::fs::remove_file(source).unwrap();
    }

    #[test]
    fn test_lossless_refuses_partial_edges_and_keeps_every_backup() {
        let path = temp_path("edges.jpeg");
        let mut engine = ImageEngine::new();
        engine.load_dynamic_image(create_test_image(64, 43), None);
        engine.save(&path, 90).unwrap();
        let original = std::fs::read(&path).unwrap();

        let mut config = LosslessJpegConfig {
            op: JpegLosslessOp::Rot90,
            create_backup: true,
            edges: EdgePolicy::Refuse,
            drop_extra_pictures: false,
            reset_exif_orientation: true,
            destination_path: None,
        };
        assert_eq!(
            engine.apply_lossless_jpeg_transform(&config),
            Err(LosslessError::PartialEdge)
        );
        assert_eq!(std::fs::read(&path).unwrap(), original);

        config.edges = EdgePolicy::Trim;
        engine.apply_lossless_jpeg_transform(&config).unwrap();
        engine.load_file(&path).unwrap();
        assert_eq!(engine.dimensions(), (40, 64));
        engine.apply_lossless_jpeg_transform(&config).unwrap();

        let first = temp_path("edges.jpeg.bak");
        let second = temp_path("edges.jpeg.bak2");
        assert_eq!(std::fs::read(&first).unwrap(), original);
        assert!(second.exists());
        for file in [path, first, second] {
            std::fs::remove_file(file).unwrap();
        }
    }

    const ROTATE: LosslessJpegConfig = LosslessJpegConfig {
        op: JpegLosslessOp::Rot90,
        create_backup: false,
        edges: EdgePolicy::Refuse,
        drop_extra_pictures: false,
        reset_exif_orientation: true,
        destination_path: None,
    };

    #[test]
    fn test_motion_photo_keeps_its_video_when_rotated() {
        const VIDEO: &[u8] = b"\0\0\0\x18ftypmp42 and the rest of the video";
        let path = write_oriented_jpeg("imge_motion", 64, 32, 6);
        let mut data = std::fs::read(&path).unwrap();
        data.extend_from_slice(VIDEO);
        std::fs::write(&path, data).unwrap();

        let mut engine = ImageEngine::new();
        engine.load_file(&path).unwrap();
        assert!(engine.is_multi_frame(), "saving has to ask first");
        engine.apply_lossless_jpeg_transform(&ROTATE).unwrap();
        assert!(std::fs::read(&path).unwrap().ends_with(VIDEO));
        engine.load_file(&path).unwrap();
        assert_eq!(engine.dimensions(), (64, 32));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn test_misnamed_files_get_a_fitting_name() {
        let jpeg = write_oriented_jpeg("imge_misnamed", 16, 16, 1);
        for (name, fits, expected) in [
            ("a.jpeg", true, "a.jpeg"),
            ("a.jpg_large", false, "a.jpg_large.jpg"),
            ("my.holiday", false, "my.holiday.jpg"),
            ("photo", false, "photo.jpg"),
            ("a.png", false, "a.jpg"),
        ] {
            let mut engine = ImageEngine::new();
            engine.set_loaded(Path::new("/tmp").join(name), decode_file(&jpeg).unwrap());
            assert_eq!(engine.name_fits_format(), fits, "{name}");
            assert_eq!(engine.name_for_saving(), Some(expected.into()));
            assert!(engine.is_jpeg_file());

            // As HEIC content.
            engine.format = None;
            assert!(!engine.name_fits_format());
        }
        std::fs::remove_file(jpeg).unwrap();
    }

    #[test]
    fn test_heic_exif_reaches_the_formats_that_can_hold_it() {
        let exif = exif_segment(1)[10..].to_vec();
        let mut engine = ImageEngine::new();
        engine.load_dynamic_image(create_test_image(8, 8), None);
        engine.jpeg_metadata = jpeg_meta::exif_segment(&exif);
        engine.heic_exif = Some(exif.clone());
        for ext in ["jpg", "png", "webp"] {
            let path = temp_path(&format!("heic_exif.{ext}"));
            engine.save(&path, 90).unwrap();
            let data = std::fs::read(&path).unwrap();
            assert!(data.windows(exif.len()).any(|w| w == exif), "{ext}");
            std::fs::remove_file(path).unwrap();
        }
    }
}
