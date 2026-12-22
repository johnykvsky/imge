#[cfg(target_os = "linux")]
use std::collections::HashMap;
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use zbus::OwnedVariant;
#[cfg(target_os = "linux")]
use zbus::export::ordered_stream::OrderedStreamExt as _;

pub struct ImageSaveFilter {
    pub label: &'static str,
    pub primary_ext: &'static str,
    pub extensions: &'static [&'static str],
}

pub const SAVE_FILTERS: &[ImageSaveFilter] = &[
    ImageSaveFilter {
        label: "PNG Image (*.png)",
        primary_ext: "png",
        extensions: &["png"],
    },
    ImageSaveFilter {
        label: "JPEG Image (*.jpg, *.jpeg)",
        primary_ext: "jpg",
        extensions: &["jpg", "jpeg"],
    },
    ImageSaveFilter {
        label: "WebP Image (*.webp)",
        primary_ext: "webp",
        extensions: &["webp"],
    },
    ImageSaveFilter {
        label: "GIF Image (*.gif)",
        primary_ext: "gif",
        extensions: &["gif"],
    },
    ImageSaveFilter {
        label: "BMP Image (*.bmp)",
        primary_ext: "bmp",
        extensions: &["bmp"],
    },
    ImageSaveFilter {
        label: "TIFF Image (*.tiff, *.tif)",
        primary_ext: "tiff",
        extensions: &["tiff", "tif"],
    },
];

pub fn generate_new_filename() -> String {
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        format!(
            "new-file-{:04}{:02}{:02}{:02}{:02}{:02}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec
        )
    }
}

pub fn get_default_filter_index(ext: Option<&str>) -> usize {
    if let Some(ext) = ext {
        let lower = ext.to_lowercase();
        for (idx, filter) in SAVE_FILTERS.iter().enumerate() {
            if filter.extensions.contains(&lower.as_str()) {
                return idx;
            }
        }
    }
    0 // Default to PNG
}

#[cfg(target_os = "linux")]
type PortalFilter = (String, Vec<(u32, String)>);

/// The chosen path and filter label, or None if the user cancelled.
#[cfg(target_os = "linux")]
type PortalSelection = Option<(PathBuf, Option<String>)>;

#[cfg(target_os = "linux")]
fn portal_save_file(
    title: &str,
    current_name: &str,
    current_folder: Option<&Path>,
    default_filter_idx: usize,
) -> Result<PortalSelection, Box<dyn std::error::Error>> {
    // zbus 6 has no blocking API: run the async calls to completion on this thread.
    zbus::block_on(portal_save_file_async(
        title,
        current_name,
        current_folder,
        default_filter_idx,
    ))
}

#[cfg(target_os = "linux")]
async fn portal_save_file_async(
    title: &str,
    current_name: &str,
    current_folder: Option<&Path>,
    default_filter_idx: usize,
) -> Result<PortalSelection, Box<dyn std::error::Error>> {
    let conn = zbus::Connection::session().await?;
    let unique_name = conn.unique_name().ok_or("No unique name on bus")?.as_str();
    let clean_unique_name = unique_name.trim_start_matches(':').replace('.', "_");

    let now_nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let token = format!("imge_save_{}", now_nanos);

    let request_path = format!(
        "/org/freedesktop/portal/desktop/request/{}/{}",
        clean_unique_name, token
    );

    let request_proxy = zbus::Proxy::new(
        &conn,
        "org.freedesktop.portal.Desktop",
        request_path.as_str(),
        "org.freedesktop.portal.Request",
    )
    .await?;
    let mut responses = request_proxy.receive_signal("Response").await?;

    let file_chooser_proxy = zbus::Proxy::new(
        &conn,
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.FileChooser",
    )
    .await?;

    let mut portal_filters: Vec<PortalFilter> = Vec::new();
    for f in SAVE_FILTERS {
        let patterns = f
            .extensions
            .iter()
            .map(|ext| (0u32, format!("*.{ext}")))
            .collect();
        portal_filters.push((f.label.to_string(), patterns));
    }

    let default_filter = portal_filters
        .get(default_filter_idx)
        .cloned()
        .unwrap_or_else(|| portal_filters[0].clone());

    let mut options: HashMap<&str, zbus::Variant> = HashMap::new();
    options.insert("handle_token", zbus::Variant::from(&token));
    options.insert("modal", zbus::Variant::from(true));
    options.insert("current_name", zbus::Variant::from(current_name));
    options.insert("filters", zbus::Variant::from(portal_filters));
    options.insert("current_filter", zbus::Variant::from(default_filter));

    if let Some(folder) = current_folder {
        let mut folder_bytes = folder.as_os_str().as_encoded_bytes().to_vec();
        folder_bytes.push(0);
        options.insert("current_folder", zbus::Variant::from(folder_bytes));
    }

    let _: zbus::OwnedObjectPath = file_chooser_proxy
        .call("SaveFile", &("", title, &options))
        .await?;

    if let Some(msg) = responses.next().await {
        let (response_code, results): (u32, HashMap<String, OwnedVariant>) =
            msg.body().deserialize()?;
        if response_code == 0
            && let Some(uris_val) = results.get("uris")
        {
            let uris: Vec<String> = uris_val.clone().try_into()?;
            if let Some(first_uri) = uris.first() {
                let parsed_url = url::Url::parse(first_uri)?;
                let path = parsed_url.to_file_path().map_err(|_| "Invalid file URI")?;

                let selected_filter: Option<String> =
                    results.get("current_filter").and_then(|cf| {
                        let filter_tuple: Result<PortalFilter, _> = cf.clone().try_into();
                        filter_tuple.ok().map(|pf| pf.0)
                    });

                return Ok(Some((path, selected_filter)));
            }
        }
    }

    Ok(None)
}

pub fn fallback_rfd_save_file(
    title: &str,
    current_name: &str,
    current_folder: Option<&Path>,
    default_filter_idx: usize,
) -> Option<PathBuf> {
    let mut dialog = rfd::FileDialog::new()
        .set_title(title)
        .set_file_name(current_name);

    if let Some(folder) = current_folder {
        dialog = dialog.set_directory(folder);
    }

    let default_filter = &SAVE_FILTERS[default_filter_idx];
    dialog = dialog.add_filter(default_filter.label, default_filter.extensions);

    for (idx, filter) in SAVE_FILTERS.iter().enumerate() {
        if idx != default_filter_idx {
            dialog = dialog.add_filter(filter.label, filter.extensions);
        }
    }

    dialog.save_file()
}

/// Extensions that name an image format. Anything else after a dot, as in
/// `my.holiday`, is part of the name.
const IMAGE_EXTS: &[&str] = &[
    "png", "jpg", "jpeg", "jpe", "jfif", "webp", "gif", "bmp", "tiff", "tif", "ico", "heic",
    "heif", "avif",
];

/// Makes the extension of `path` match the selected format.
pub fn resolve_save_path(
    path: PathBuf,
    selected_filter_label: Option<&str>,
    fallback_ext: Option<&str>,
) -> PathBuf {
    let current_ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_lowercase)
        .filter(|ext| IMAGE_EXTS.contains(&ext.as_str()));
    let filter =
        selected_filter_label.and_then(|label| SAVE_FILTERS.iter().find(|f| f.label == label));

    match (current_ext, filter) {
        (Some(ext), Some(filter)) if !filter.extensions.contains(&ext.as_str()) => {
            path.with_extension(filter.primary_ext)
        }
        (Some(_), _) => path,
        (None, filter) => {
            let ext = filter.map(|f| f.primary_ext).or(fallback_ext);
            let mut name = path.into_os_string();
            name.push(".");
            name.push(ext.unwrap_or("png"));
            PathBuf::from(name)
        }
    }
}

/// Where the user wants to save.
#[derive(Clone, Debug, PartialEq)]
pub struct SaveTarget {
    pub path: PathBuf,
    /// False if the path differs from the one picked in the dialog, which therefore
    /// has not asked about overwriting it.
    pub confirmed: bool,
}

impl SaveTarget {
    fn new(picked: PathBuf, filter_label: Option<&str>, fallback_ext: Option<&str>) -> Self {
        let path = resolve_save_path(picked.clone(), filter_label, fallback_ext);
        Self {
            confirmed: path == picked,
            path,
        }
    }
}

/// Shows the save dialog and waits for it. On Linux this may run on any thread; macOS
/// requires the main one.
pub fn prompt_save_file(
    title: &str,
    suggested_name: &str,
    starting_directory: Option<&Path>,
    current_file_ext: Option<&str>,
) -> Option<SaveTarget> {
    let default_filter_idx = get_default_filter_index(current_file_ext);
    // Only fall back to an extension we can write.
    let fallback_ext = current_file_ext.filter(|ext| {
        !["heic", "heif"]
            .iter()
            .any(|heic| ext.eq_ignore_ascii_case(heic))
    });

    #[cfg(target_os = "linux")]
    if let Ok(selection) = portal_save_file(
        title,
        suggested_name,
        starting_directory,
        default_filter_idx,
    ) {
        return selection
            .map(|(path, filter)| SaveTarget::new(path, filter.as_deref(), fallback_ext));
    }

    let path = fallback_rfd_save_file(
        title,
        suggested_name,
        starting_directory,
        default_filter_idx,
    )?;
    Some(SaveTarget::new(path, None, fallback_ext))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_generate_new_filename() {
        let name = generate_new_filename();
        assert!(name.starts_with("new-file-"));
        let suffix = &name["new-file-".len()..];
        // YYYYMMDDHHIISS = 14 digits
        assert_eq!(
            suffix.len(),
            14,
            "Timestamp suffix must be 14 digits: {suffix}"
        );
        assert!(suffix.chars().all(|c| c.is_ascii_digit()));
    }

    #[test]
    fn test_default_filter_index() {
        assert_eq!(get_default_filter_index(Some("png")), 0);
        assert_eq!(get_default_filter_index(Some("jpg")), 1);
        assert_eq!(get_default_filter_index(Some("jpeg")), 1);
        assert_eq!(get_default_filter_index(Some("webp")), 2);
        assert_eq!(get_default_filter_index(Some("gif")), 3);
        assert_eq!(get_default_filter_index(Some("bmp")), 4);
        assert_eq!(get_default_filter_index(Some("tiff")), 5);
        assert_eq!(get_default_filter_index(Some("tif")), 5);
        assert_eq!(get_default_filter_index(None), 0);
    }

    #[test]
    fn test_resolve_save_path_no_ext_selected_filter() {
        // User typed "my_file" with no extension, selected JPEG
        let p = PathBuf::from("/path/to/my_file");
        let resolved = resolve_save_path(p, Some("JPEG Image (*.jpg, *.jpeg)"), Some("webp"));
        assert_eq!(resolved, PathBuf::from("/path/to/my_file.jpg"));
    }

    #[test]
    fn test_resolve_save_path_webp_original_changed_to_jpg() {
        // User opened webp, suggested name was "photo.webp", selected JPEG filter at bottom
        let p = PathBuf::from("/path/to/photo.webp");
        let resolved = resolve_save_path(p, Some("JPEG Image (*.jpg, *.jpeg)"), Some("webp"));
        assert_eq!(resolved, PathBuf::from("/path/to/photo.jpg"));
    }

    #[test]
    fn test_unknown_extension_is_part_of_the_name() {
        let png = Some("PNG Image (*.png)");
        let resolve = |name: &str, filter| resolve_save_path(name.into(), filter, None);
        assert_eq!(
            resolve("/x/my.holiday", png),
            PathBuf::from("/x/my.holiday.png")
        );
        assert_eq!(
            resolve("/x/trip.2024", None),
            PathBuf::from("/x/trip.2024.png")
        );
        assert_eq!(resolve("/x/a.JPG", None), PathBuf::from("/x/a.JPG"));
    }

    #[test]
    fn test_changed_path_is_not_confirmed() {
        let jpeg = Some("JPEG Image (*.jpg, *.jpeg)");
        assert!(SaveTarget::new("/x/a.jpg".into(), jpeg, None).confirmed);
        assert!(!SaveTarget::new("/x/a.webp".into(), jpeg, None).confirmed);
        assert!(!SaveTarget::new("/x/a".into(), None, None).confirmed);
    }

    #[test]
    fn test_resolve_save_path_matching_ext_kept() {
        // User typed "photo.jpeg" while JPEG filter selected
        let p = PathBuf::from("/path/to/photo.jpeg");
        let resolved = resolve_save_path(p, Some("JPEG Image (*.jpg, *.jpeg)"), Some("webp"));
        assert_eq!(resolved, PathBuf::from("/path/to/photo.jpeg"));
    }

    #[test]
    fn test_resolve_save_path_fallback_no_filter() {
        // Fallback without filter: uses fallback_ext
        let p = PathBuf::from("/path/to/my_file");
        let resolved = resolve_save_path(p, None, Some("webp"));
        assert_eq!(resolved, PathBuf::from("/path/to/my_file.webp"));

        // Fallback without filter and no fallback_ext: defaults to png
        let p2 = PathBuf::from("/path/to/my_file");
        let resolved2 = resolve_save_path(p2, None, None);
        assert_eq!(resolved2, PathBuf::from("/path/to/my_file.png"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_portal_filter_owned_value_deserialization() {
        let pf: PortalFilter = (
            "JPEG Image (*.jpg, *.jpeg)".to_string(),
            vec![(0, "*.jpg".to_string())],
        );
        let val = zbus::Variant::from(pf.clone());
        let owned = val.try_to_owned().unwrap();
        let deserialized: PortalFilter = owned.try_into().unwrap();
        assert_eq!(deserialized.0, "JPEG Image (*.jpg, *.jpeg)");
        assert_eq!(deserialized.1.len(), 1);
    }
}
