//! Decodes neighbouring images in the background so browsing feels instant.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::thread::JoinHandle;

use crate::image_engine::{LoadedImage, decode_file, file_stamp};

/// Larger images are not cached, to keep memory use in check (about 160 MB as RGBA).
const MAX_CACHED_PIXELS: u64 = 40_000_000;

enum Entry {
    Pending(JoinHandle<Option<LoadedImage>>),
    Ready(LoadedImage),
}

#[derive(Default)]
pub struct Prefetcher {
    entries: HashMap<PathBuf, Entry>,
}

fn small_enough(w: u32, h: u32) -> bool {
    u64::from(w) * u64::from(h) <= MAX_CACHED_PIXELS
}

impl Prefetcher {
    /// Starts decoding `path` unless it is already cached or on its way.
    pub fn request(&mut self, path: &Path) {
        if self.entries.contains_key(path) {
            return;
        }
        // HEIC has no cheap header read on Linux (it shells out to
        // heif-convert), so it is never preloaded; it decodes on open.
        if crate::heic::is_heic_extension(path) {
            return;
        }
        let owned = path.to_path_buf();
        let handle = std::thread::spawn(move || {
            let (w, h) = image::image_dimensions(&owned).ok()?;
            if !small_enough(w, h) {
                return None;
            }
            decode_file(&owned).ok()
        });
        self.entries
            .insert(path.to_path_buf(), Entry::Pending(handle));
    }

    /// Stores an image that is already decoded.
    pub fn insert(&mut self, path: PathBuf, loaded: LoadedImage) {
        if small_enough(loaded.image.width(), loaded.image.height()) {
            self.entries.insert(path, Entry::Ready(loaded));
        }
    }

    /// Removes and returns the image for `path`, waiting if it is still decoding.
    /// Returns None if it was never requested or the file has changed since.
    pub fn take(&mut self, path: &Path) -> Option<LoadedImage> {
        let loaded = match self.entries.remove(path)? {
            Entry::Pending(handle) => handle.join().ok().flatten()?,
            Entry::Ready(loaded) => loaded,
        };
        (loaded.stamp == file_stamp(path)).then_some(loaded)
    }

    /// Drops everything except the given paths.
    pub fn retain(&mut self, keep: &[PathBuf]) {
        self.entries.retain(|path, _| keep.contains(path));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn returns_prefetched_image_until_file_changes() {
        let path = std::env::temp_dir().join(format!("imge_prefetch_{}.png", std::process::id()));
        image::RgbaImage::new(8, 4).save(&path).unwrap();
        let mut cache = Prefetcher::default();

        cache.request(&path);
        assert_eq!(cache.take(&path).unwrap().image.width(), 8);
        assert!(cache.take(&path).is_none());

        cache.request(&path);
        let loaded = cache.take(&path).unwrap();
        cache.insert(path.clone(), loaded);
        image::RgbaImage::new(300, 200).save(&path).unwrap();
        assert!(cache.take(&path).is_none(), "stale entry must be rejected");
        std::fs::remove_file(path).unwrap();
    }
}
