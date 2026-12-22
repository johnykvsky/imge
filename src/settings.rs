//! User preferences, stored as `key=value` lines in
//! `~/.config/imge/config` (Linux) or `~/Library/Application Support/imge/config` (macOS).

use std::io;
use std::path::PathBuf;

use crate::atomic_file::write_atomic;

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// Decode the previous and next images in the background. Faster browsing, more memory.
    pub preload: bool,
    /// Last quality chosen for saving JPEGs, 1 to 100.
    pub jpeg_quality: u8,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            preload: false,
            jpeg_quality: 90,
        }
    }
}

#[cfg(target_os = "macos")]
fn config_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(
        PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("imge")
            .join("config"),
    )
}

#[cfg(not(target_os = "macos"))]
fn config_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(base.join("imge").join("config"))
}

impl Settings {
    /// Reads the config file, using defaults for anything missing or unreadable.
    pub fn load() -> Self {
        config_path()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .map(|text| Self::parse(&text))
            .unwrap_or_default()
    }

    pub fn save(&self) -> io::Result<()> {
        let path = config_path()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no home directory"))?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        write_atomic(&path, self.serialize().as_bytes())
    }

    fn parse(text: &str) -> Self {
        let mut settings = Self::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim();
            match key.trim() {
                "preload" => settings.preload = value == "true",
                "jpeg_quality" => {
                    if let Ok(quality) = value.parse::<u8>() {
                        settings.jpeg_quality = quality.clamp(1, 100);
                    }
                }
                _ => {}
            }
        }
        settings
    }

    fn serialize(&self) -> String {
        format!(
            "preload={}\njpeg_quality={}\n",
            self.preload, self.jpeg_quality
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        for preload in [true, false] {
            let settings = Settings {
                preload,
                jpeg_quality: 75,
            };
            assert_eq!(Settings::parse(&settings.serialize()), settings);
        }
    }

    #[test]
    fn falls_back_to_defaults() {
        assert_eq!(Settings::parse(""), Settings::default());
        assert_eq!(Settings::parse("garbage\nunknown=1"), Settings::default());
        assert_eq!(Settings::parse("jpeg_quality=abc").jpeg_quality, 90);
        assert_eq!(Settings::parse("jpeg_quality=0").jpeg_quality, 1);
        assert!(!Settings::default().preload);
        assert!(Settings::parse(" preload = true ").preload);
    }
}
