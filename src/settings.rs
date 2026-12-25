//! User preferences, stored as `key=value` lines in
//! `~/.config/imge/config`.

use eframe::egui::ThemePreference;
use std::io;
use std::path::PathBuf;

use crate::atomic_file::write_atomic;

pub const MIN_WINDOW: [f32; 2] = [400.0, 300.0];

/// The window as it was when imge was last closed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Window {
    /// Its size when not maximized.
    pub size: [f32; 2],
    pub maximized: bool,
}

impl Default for Window {
    fn default() -> Self {
        Self {
            size: [1024.0, 720.0],
            maximized: false,
        }
    }
}

fn parse_size(text: &str) -> Option<[f32; 2]> {
    let (width, height) = text.split_once('x')?;
    let side = |text: &str, min: f32| Some((text.trim().parse::<u16>().ok()? as f32).max(min));
    Some([side(width, MIN_WINDOW[0])?, side(height, MIN_WINDOW[1])?])
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// Decode the previous and next images in the background. Faster browsing, more memory.
    pub preload: bool,
    /// Last quality chosen for saving JPEGs, 1 to 100.
    pub jpeg_quality: u8,
    /// `System` follows the desktop.
    pub theme: ThemePreference,
    pub window: Window,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            preload: false,
            jpeg_quality: 90,
            theme: ThemePreference::System,
            window: Window::default(),
        }
    }
}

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
                "theme" => {
                    settings.theme = match value {
                        "light" => ThemePreference::Light,
                        "dark" => ThemePreference::Dark,
                        _ => ThemePreference::System,
                    }
                }
                "window" => {
                    if let Some(size) = parse_size(value) {
                        settings.window.size = size;
                    }
                }
                "maximized" => settings.window.maximized = value == "true",
                _ => {}
            }
        }
        settings
    }

    fn serialize(&self) -> String {
        let theme = match self.theme {
            ThemePreference::System => "auto",
            ThemePreference::Light => "light",
            ThemePreference::Dark => "dark",
        };
        let [width, height] = self.window.size;
        format!(
            "preload={}\njpeg_quality={}\ntheme={theme}\nwindow={width:.0}x{height:.0}\nmaximized={}\n",
            self.preload, self.jpeg_quality, self.window.maximized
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
                theme: ThemePreference::Light,
                window: Window {
                    size: [800.0, 600.0],
                    maximized: preload,
                },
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
        let window = |text| Settings::parse(text).window.size;
        assert_eq!(window("window=1x1"), MIN_WINDOW);
        assert_eq!(window("window=NaNx-5"), Window::default().size);
        assert_eq!(window("window=800"), Window::default().size);
        assert!(!Settings::default().preload);
        assert!(Settings::parse(" preload = true ").preload);
    }
}
