use eframe::egui;
use image::{DynamicImage, RgbaImage};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use crate::actions::{self, Action, FULLSCREEN_LABEL, MOD_KEY_LABEL};
use crate::dialogs::{DiscardModal, ImageInfoModal, LosslessJpegModal, QualityModal, ResizeModal};
use crate::image_engine::{ImageEngine, JpegLosslessOp, LosslessJpegConfig, decode_file};
use crate::paths::parse_image_path;
use crate::prefetch::Prefetcher;
use crate::settings::Settings;
use crate::viewer::ImageViewer;

const SUPPORTED_EXTS: &[&str] = &[
    "png", "jpg", "jpeg", "webp", "bmp", "gif", "tiff", "tif", "ico", "heic", "heif",
];

fn is_fullscreen(ctx: &egui::Context) -> bool {
    ctx.input(|i| i.viewport().fullscreen == Some(true))
}

fn is_supported(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| SUPPORTED_EXTS.contains(&ext.to_lowercase().as_str()))
}

pub struct ImgeApp {
    pub engine: ImageEngine,
    pub viewer: ImageViewer,
    pub resize_modal: ResizeModal,
    pub quality_modal: QualityModal,
    pub info_modal: ImageInfoModal,
    pub lossless_modal: LosslessJpegModal,
    pub discard_modal: DiscardModal,

    texture: Option<egui::TextureHandle>,
    /// Set when the image changes; the upload happens during the next frame.
    texture_dirty: bool,
    prefetch: Prefetcher,
    settings: Settings,
    text_pasted: bool,
    /// Keep re-fitting the image until this time, while the window changes size.
    refit_until: Option<Instant>,
    last_title: String,
    /// Directory and modification time that `dir_files` was read from.
    dir_scanned: Option<(PathBuf, Option<SystemTime>)>,
    dir_files: Vec<PathBuf>,
    dir_index: Option<usize>,
    status_message: String,
    needs_fit: bool,
    focus_frames: u8,
    first_frame: bool,
}

impl ImgeApp {
    pub fn new(initial_path: Option<PathBuf>) -> Self {
        let mut app = Self {
            engine: ImageEngine::new(),
            viewer: ImageViewer::new(),
            resize_modal: ResizeModal::default(),
            quality_modal: QualityModal::default(),
            info_modal: ImageInfoModal::default(),
            lossless_modal: LosslessJpegModal::default(),
            discard_modal: DiscardModal::default(),
            texture: None,
            texture_dirty: false,
            prefetch: Prefetcher::default(),
            settings: Settings::load(),
            text_pasted: false,
            refit_until: None,
            last_title: String::new(),
            dir_scanned: None,
            dir_files: Vec::new(),
            dir_index: None,
            status_message: "Ready".to_string(),
            needs_fit: true,
            focus_frames: 20,
            first_frame: true,
        };

        if let Some(path) = initial_path
            && path.exists()
        {
            app.load_file(&path);
        }

        app
    }

    pub fn load_file(&mut self, path: &Path) {
        let abs_path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .map(|cwd| cwd.join(path))
                .unwrap_or_else(|_| path.to_path_buf())
        };

        let loaded = match self.prefetch.take(&abs_path) {
            Some(loaded) => Ok(loaded),
            None => decode_file(&abs_path),
        };
        match loaded {
            Ok(loaded) => {
                // Keep the image we are leaving, in case the user goes back.
                if let Some((old_path, old)) = self.engine.take_pristine() {
                    self.prefetch.insert(old_path, old);
                }
                self.engine.set_loaded(abs_path.clone(), loaded);
                self.update_directory_list(&abs_path);
                self.prefetch_neighbors();
                self.update_texture();
                self.needs_fit = true;
                let index_info = match (self.dir_index, self.dir_files.len()) {
                    (Some(idx), total) if total > 1 => format!(" [{}/{}]", idx + 1, total),
                    _ => String::new(),
                };
                self.status_message = format!("Loaded {}{}", self.engine.file_name(), index_info);
            }
            Err(e) => {
                self.status_message = format!("Error: {e}");
            }
        }
    }

    fn prefetch_neighbors(&mut self) {
        let len = self.dir_files.len();
        let neighbors: Vec<PathBuf> = match self.dir_index {
            Some(i) if self.settings.preload && len > 1 => [(i + 1) % len, (i + len - 1) % len]
                .into_iter()
                .map(|n| self.dir_files[n].clone())
                .collect(),
            _ => Vec::new(),
        };
        self.prefetch.retain(&neighbors);
        for path in &neighbors {
            self.prefetch.request(path);
        }
    }

    /// Reads the directory of `path`, reusing the previous listing if nothing changed.
    fn update_directory_list(&mut self, path: &Path) {
        let Some(parent) = path.parent() else {
            self.clear_directory_list();
            return;
        };
        let modified = std::fs::metadata(parent).and_then(|m| m.modified()).ok();
        let scanned = Some((parent.to_path_buf(), modified));

        if modified.is_none() || self.dir_scanned != scanned {
            self.clear_directory_list();
            let Ok(entries) = std::fs::read_dir(parent) else {
                return;
            };
            self.dir_files = entries
                .filter_map(|e| e.ok())
                .filter(|e| {
                    e.file_type()
                        .map(|ft| ft.is_file() || ft.is_symlink())
                        .unwrap_or(false)
                })
                .map(|e| e.path())
                .filter(|p| is_supported(p))
                .collect();
            self.dir_files
                .sort_by(|a, b| a.file_name().cmp(&b.file_name()));
            self.dir_scanned = scanned;
        }

        // Fast comparison by file name first
        self.dir_index = path.file_name().and_then(|name| {
            self.dir_files
                .iter()
                .position(|p| p.file_name() == Some(name))
        });
        // Fallback to canonical resolution only if not matched by name (e.g. symlinks)
        if self.dir_index.is_none() {
            let canon = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
            let target = canon(path);
            self.dir_index = self.dir_files.iter().position(|p| canon(p) == target);
        }
    }

    fn clear_directory_list(&mut self) {
        self.dir_files.clear();
        self.dir_index = None;
        self.dir_scanned = None;
    }

    fn update_texture(&mut self) {
        self.texture_dirty = true;
        self.viewer.clear_selection();
    }

    fn upload_texture(&mut self, ctx: &egui::Context) {
        if !std::mem::take(&mut self.texture_dirty) {
            return;
        }
        let max_side = ctx.input(|i| i.max_texture_side);
        // Mipmaps keep zoomed-out images smooth.
        let options = egui::TextureOptions {
            mipmap_mode: Some(egui::TextureFilter::Linear),
            ..egui::TextureOptions::LINEAR
        };
        self.texture = self
            .engine
            .to_display_image(max_side)
            .map(|img| ctx.load_texture("active_image", img, options));
    }

    pub fn paste_from_clipboard(&mut self) {
        let Ok(mut clipboard) = arboard::Clipboard::new() else {
            self.status_message = "Failed to access clipboard".to_string();
            return;
        };

        // 1. Try reading direct raw image bitmap from clipboard
        if let Ok(img_data) = clipboard.get_image() {
            let w = img_data.width as u32;
            let h = img_data.height as u32;
            if let Some(rgba) = RgbaImage::from_raw(w, h, img_data.bytes.into_owned()) {
                let dyn_img = DynamicImage::ImageRgba8(rgba);
                self.engine.load_dynamic_image(dyn_img, None);
                self.clear_directory_list();
                self.update_texture();
                self.needs_fit = true;
                self.status_message = "Pasted image from clipboard".to_string();
                return;
            }
        }

        // 2. Fallback: Check if clipboard text contains an image file path or file:// URL
        // (common when copying an image file from Double Commander, Dolphin, or terminal)
        if let Ok(text) = clipboard.get_text() {
            for line in text.lines() {
                let path = parse_image_path(line.trim());
                if path.is_file() && is_supported(&path) {
                    self.load_file(&path);
                    self.status_message =
                        format!("Pasted from clipboard: {}", self.engine.file_name());
                    return;
                }
            }
        }

        self.status_message = "No image or image file found in clipboard".to_string();
    }

    pub fn copy_to_clipboard(&mut self) {
        if let Some(ref img) = self.engine.current {
            let (target_rgba, status_msg) = if let Some([x, y, w, h]) = self.viewer.selection {
                let (img_w, img_h) = self.engine.dimensions();
                let clamped_w = w.min(img_w.saturating_sub(x));
                let clamped_h = h.min(img_h.saturating_sub(y));
                if clamped_w > 0 && clamped_h > 0 {
                    let cropped = img.crop_imm(x, y, clamped_w, clamped_h);
                    (
                        cropped.to_rgba8(),
                        format!(
                            "Copied selection ({} × {} px) to clipboard",
                            clamped_w, clamped_h
                        ),
                    )
                } else {
                    (img.to_rgba8(), "Copied image to clipboard".to_string())
                }
            } else {
                (img.to_rgba8(), "Copied image to clipboard".to_string())
            };

            let (w, h) = target_rgba.dimensions();
            if let Ok(mut clipboard) = arboard::Clipboard::new() {
                let img_data = arboard::ImageData {
                    width: w as usize,
                    height: h as usize,
                    bytes: std::borrow::Cow::Borrowed(target_rgba.as_raw()),
                };
                if clipboard.set_image(img_data).is_ok() {
                    self.status_message = status_msg;
                    return;
                }
            }
        }
        self.status_message = "Failed to copy image to clipboard".to_string();
    }

    pub fn save_as(&mut self) {
        if !self.engine.has_image() {
            return;
        }

        let suggested_name = match self.engine.file_path {
            Some(ref path) => {
                let path = if crate::heic::is_heic_extension(path) {
                    path.with_extension("png")
                } else {
                    path.clone()
                };
                path.file_name()
                    .and_then(|n| n.to_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(crate::save_dialog::generate_new_filename)
            }
            None => crate::save_dialog::generate_new_filename(),
        };

        let starting_dir = self.engine.file_path.as_ref().and_then(|p| p.parent());
        let current_ext = self
            .engine
            .file_path
            .as_ref()
            .and_then(|p| p.extension())
            .and_then(|e| e.to_str());

        if let Some(selected) = crate::save_dialog::prompt_save_file(
            "Save Image As",
            &suggested_name,
            starting_dir,
            current_ext,
        ) {
            self.handle_save_target(selected);
        }
    }

    fn handle_save_target(&mut self, mut path: PathBuf) {
        if path.extension().is_none() {
            let fallback_ext = self
                .engine
                .file_path
                .as_ref()
                .filter(|p| !crate::heic::is_heic_extension(p))
                .and_then(|p| p.extension())
                .and_then(|e| e.to_str())
                .unwrap_or("png");
            path.set_extension(fallback_ext);
        }

        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();

        if ext == "jpg" || ext == "jpeg" {
            self.quality_modal.open(path);
        } else {
            self.perform_save(&path, 90);
        }
    }

    pub fn save_current(&mut self) {
        let Some(path) = self.engine.file_path.clone() else {
            self.save_as();
            return;
        };
        if !self.engine.is_modified && path.exists() {
            // Re-encoding an unchanged JPEG would only lose quality.
            self.status_message = "No changes to save".to_string();
        } else if self.engine.is_heic_file() {
            // HEIC is read-only; save as one of the writable formats instead.
            self.save_as();
        } else if self.engine.is_jpeg_file() {
            // Overwriting a JPEG recompresses it, so let the user pick the quality.
            self.quality_modal.open(path);
        } else {
            self.perform_save(&path, 90);
        }
    }

    fn perform_save(&mut self, path: &Path, quality: u8) {
        match self.engine.save(path, quality) {
            Ok(()) => {
                self.update_directory_list(path);
                self.status_message = format!("Saved {}", self.engine.file_name());
            }
            Err(e) => {
                self.status_message = format!("Save Error: {e}");
            }
        }
    }

    pub fn crop_to_selection(&mut self) {
        if let Some([x, y, w, h]) = self.viewer.selection
            && self.engine.crop(x, y, w, h)
        {
            self.update_texture();
            self.needs_fit = true;
            self.status_message = format!("Cropped to {w} × {h} px");
        }
    }

    /// Loads the image `step` places away in the current directory.
    fn browse(&mut self, step: isize) {
        let len = self.dir_files.len() as isize;
        if len == 0 {
            return;
        }
        let next = match self.dir_index {
            Some(i) => (i as isize + step).rem_euclid(len),
            None => 0,
        };
        let path = self.dir_files[next as usize].clone();
        self.load_file(&path);
    }

    /// Shows the status message and refreshes the canvas after a successful edit.
    fn edited(&mut self, changed: bool, message: &str) {
        if changed {
            self.update_texture();
            self.status_message = message.to_string();
        }
    }

    /// Runs an action, first asking for confirmation if it would lose unsaved changes.
    pub fn perform(&mut self, action: Action, ctx: &egui::Context) {
        let action = match action {
            Action::Escape if self.viewer.selection.is_some() => Action::ClearSelection,
            Action::Escape if is_fullscreen(ctx) => Action::ToggleFullscreen,
            Action::Escape => Action::Quit,
            Action::Next | Action::Prev if self.dir_files.is_empty() => return,
            other => other,
        };
        if self.engine.is_modified && action.discards_image() {
            self.discard_modal.open(action);
            ctx.request_repaint();
        } else {
            self.run(action, ctx);
        }
    }

    fn run(&mut self, action: Action, ctx: &egui::Context) {
        match action {
            Action::Open => {
                if let Some(file) = rfd::FileDialog::new()
                    .add_filter("Images", SUPPORTED_EXTS)
                    .pick_file()
                {
                    self.load_file(&file);
                }
            }
            Action::Load(path) => self.load_file(&path),
            Action::Paste => self.paste_from_clipboard(),
            Action::Copy => self.copy_to_clipboard(),
            Action::Save => self.save_current(),
            Action::SaveAs => self.save_as(),
            Action::Undo => {
                let changed = self.engine.undo();
                self.edited(changed, "Undo");
            }
            Action::Redo => {
                let changed = self.engine.redo();
                self.edited(changed, "Redo");
            }
            Action::Resize => {
                if self.engine.has_image() {
                    let (w, h) = self.engine.dimensions();
                    self.resize_modal.open(w, h);
                }
            }
            Action::Crop => self.crop_to_selection(),
            Action::ClearSelection => self.viewer.clear_selection(),
            Action::RotateCw => {
                let changed = self.engine.rotate_cw();
                self.edited(changed, "Rotated 90° CW");
            }
            Action::RotateCcw => {
                let changed = self.engine.rotate_ccw();
                self.edited(changed, "Rotated 90° CCW");
            }
            Action::FlipH => {
                let changed = self.engine.flip_h();
                self.edited(changed, "Flipped horizontally");
            }
            Action::FlipV => {
                let changed = self.engine.flip_v();
                self.edited(changed, "Flipped vertically");
            }
            Action::Lossless(op) => self.apply_direct_lossless_op(op),
            Action::LosslessDialog => self.open_lossless_dialog(),
            Action::Info => {
                if self.engine.has_image() {
                    let meta = self.engine.get_metadata();
                    self.info_modal.open(meta);
                }
            }
            Action::ZoomIn => self.viewer.zoom_in(),
            Action::ZoomOut => self.viewer.zoom_out(),
            Action::Zoom100 => self.viewer.set_zoom_100(),
            Action::ZoomFit => self.needs_fit = true,
            Action::TogglePreload => self.toggle_preload(),
            Action::ToggleFullscreen => {
                let enable = !is_fullscreen(ctx);
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(enable));
                self.refit_until = Some(Instant::now() + Duration::from_millis(300));
            }
            Action::Next => self.browse(1),
            Action::Prev => self.browse(-1),
            // `perform` resolves Escape into a more specific action.
            Action::Escape => {}
            Action::Quit => std::process::exit(0),
        }
        ctx.request_repaint();
    }

    fn toggle_preload(&mut self) {
        self.settings.preload = !self.settings.preload;
        // Starts preloading, or frees the cached images.
        self.prefetch_neighbors();
        let state = if self.settings.preload { "on" } else { "off" };
        self.status_message = match self.settings.save() {
            Ok(()) => format!("Image preloading {state}"),
            Err(e) => format!("Image preloading {state} (could not save setting: {e})"),
        };
    }

    fn modal_open(&self) -> bool {
        self.resize_modal.is_open
            || self.quality_modal.is_open
            || self.info_modal.is_open
            || self.lossless_modal.is_open
            || self.discard_modal.is_open()
    }

    /// Draws the open dialogs and applies whatever they were confirmed with.
    fn show_modals(&mut self, ctx: &egui::Context) {
        self.resize_modal.show(ctx);
        if let Some((w, h, filter)) = self.resize_modal.should_apply.take()
            && self.engine.resize(w, h, filter)
        {
            self.update_texture();
            self.needs_fit = true;
            self.status_message = format!("Resized to {w} × {h} px");
        }

        self.quality_modal.show(ctx);
        if let Some((path, quality)) = self.quality_modal.should_apply.take() {
            self.perform_save(&path, quality);
        }

        self.info_modal.show(ctx);

        self.lossless_modal.show(ctx);
        if let Some(config) = self.lossless_modal.should_apply.take() {
            self.apply_lossless(&config);
        }

        if let Some(action) = self.discard_modal.show(ctx) {
            self.run(action, ctx);
        }
    }

    fn open_lossless_dialog(&mut self) {
        self.lossless_modal.open(
            self.engine.is_jpeg_file(),
            self.engine.is_modified,
            self.engine.file_path.clone(),
        );
    }

    fn apply_direct_lossless_op(&mut self, op: JpegLosslessOp) {
        if !self.engine.is_jpeg_file() {
            self.status_message = "JPG Lossless operations require a JPEG file.".to_string();
            return;
        }
        if self.engine.is_modified {
            self.open_lossless_dialog();
            self.lossless_modal.op = op;
            return;
        }
        self.apply_lossless(&LosslessJpegConfig {
            op,
            create_backup: false,
            trim_partial_mcu: false,
            reset_exif_orientation: true,
            destination_path: None,
        });
    }

    fn apply_lossless(&mut self, config: &LosslessJpegConfig) {
        let op_desc = config.op.description();
        match self.engine.apply_lossless_jpeg_transform(config) {
            Ok(target_path) => {
                self.load_file(&target_path);
                self.status_message = format!("Losslessly transformed ({op_desc})");
            }
            Err(e) => {
                self.status_message = format!("Lossless transform error: {e}");
            }
        }
    }

    fn handle_drag_and_drop(&mut self, ctx: &egui::Context) {
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        if let Some(path) = dropped
            .into_iter()
            .filter_map(|f| f.path)
            .find(|p| p.is_file())
        {
            self.perform(Action::Load(path), ctx);
        }
    }

    fn menu_bar(&self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let has_image = self.engine.has_image();
        let has_selection = self.viewer.selection.is_some();
        let has_files = !self.dir_files.is_empty();
        let copy_label = if has_selection {
            format!("Copy Selection ({MOD_KEY_LABEL}+C)")
        } else {
            format!("Copy ({MOD_KEY_LABEL}+C)")
        };

        // A menu entry that queues its action and closes the menu.
        let mut item = |ui: &mut egui::Ui, enabled: bool, label: &str, action: Action| {
            if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
                actions.push(action);
                ui.close();
            }
        };

        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("File", |ui| {
                item(
                    ui,
                    true,
                    &format!("Open... ({MOD_KEY_LABEL}+O)"),
                    Action::Open,
                );
                item(
                    ui,
                    true,
                    &format!("Paste ({MOD_KEY_LABEL}+V)"),
                    Action::Paste,
                );
                item(ui, has_image, &copy_label, Action::Copy);
                ui.separator();
                item(
                    ui,
                    has_image,
                    &format!("Save ({MOD_KEY_LABEL}+S)"),
                    Action::Save,
                );
                item(
                    ui,
                    has_image,
                    &format!("Save As... ({MOD_KEY_LABEL}+Shift+S)"),
                    Action::SaveAs,
                );
                ui.separator();
                item(ui, has_files, "Previous Image (Left)", Action::Prev);
                item(ui, has_files, "Next Image (Right)", Action::Next);
                ui.separator();
                item(
                    ui,
                    true,
                    &format!("Exit (Esc / {MOD_KEY_LABEL}+Q)"),
                    Action::Quit,
                );
            });

            ui.menu_button("Edit", |ui| {
                item(
                    ui,
                    self.engine.can_undo(),
                    &format!("Undo ({MOD_KEY_LABEL}+Z)"),
                    Action::Undo,
                );
                item(
                    ui,
                    self.engine.can_redo(),
                    &format!("Redo ({MOD_KEY_LABEL}+Y)"),
                    Action::Redo,
                );
                ui.separator();
                item(ui, has_image, &copy_label, Action::Copy);
                item(
                    ui,
                    true,
                    &format!("Paste ({MOD_KEY_LABEL}+V)"),
                    Action::Paste,
                );
                ui.separator();
                item(ui, has_selection, "Crop to Selection (Enter)", Action::Crop);
                item(
                    ui,
                    has_selection,
                    "Clear Selection (Esc)",
                    Action::ClearSelection,
                );
            });

            ui.menu_button("Image", |ui| {
                item(ui, has_image, "Image Information... (I)", Action::Info);
                ui.separator();
                item(
                    ui,
                    has_image,
                    &format!("Resize... ({MOD_KEY_LABEL}+R)"),
                    Action::Resize,
                );
                ui.separator();
                item(ui, has_image, "Rotate 90° CW (R)", Action::RotateCw);
                item(ui, has_image, "Rotate 90° CCW (L)", Action::RotateCcw);
                item(ui, has_image, "Flip Horizontal (H)", Action::FlipH);
                item(ui, has_image, "Flip Vertical (V)", Action::FlipV);
                ui.separator();
                ui.menu_button("JPG Lossless Operations", |ui| {
                    let is_jpeg = self.engine.is_jpeg_file();
                    let lossless = Action::Lossless;
                    item(
                        ui,
                        is_jpeg,
                        "⟳ Rotate 90° CW (Lossless)",
                        lossless(JpegLosslessOp::Rot90),
                    );
                    item(
                        ui,
                        is_jpeg,
                        "⟲ Rotate 90° CCW (Lossless)",
                        lossless(JpegLosslessOp::Rot270),
                    );
                    item(
                        ui,
                        is_jpeg,
                        "↷ Rotate 180° (Lossless)",
                        lossless(JpegLosslessOp::Rot180),
                    );
                    ui.separator();
                    item(
                        ui,
                        is_jpeg,
                        "⇄ Flip Horizontal (Lossless)",
                        lossless(JpegLosslessOp::Hflip),
                    );
                    item(
                        ui,
                        is_jpeg,
                        "⇅ Flip Vertical (Lossless)",
                        lossless(JpegLosslessOp::Vflip),
                    );
                    ui.separator();
                    item(
                        ui,
                        true,
                        "Lossless Options Dialog... (Shift+J)",
                        Action::LosslessDialog,
                    );
                });
            });

            ui.menu_button("View", |ui| {
                item(ui, true, "Zoom In (+)", Action::ZoomIn);
                item(ui, true, "Zoom Out (-)", Action::ZoomOut);
                item(ui, true, "100% Actual Size (1)", Action::Zoom100);
                item(ui, true, "Fit to Window (F)", Action::ZoomFit);
                item(
                    ui,
                    true,
                    &format!("Fullscreen ({FULLSCREEN_LABEL})"),
                    Action::ToggleFullscreen,
                );
                ui.separator();
                let preload_label = if self.settings.preload {
                    "Preload Adjacent Images: On"
                } else {
                    "Preload Adjacent Images: Off"
                };
                item(ui, true, preload_label, Action::TogglePreload);
            });

            ui.menu_button("Help", |ui| {
                ui.label(egui::RichText::new(format!("imge v{}", env!("CARGO_PKG_VERSION"))).strong());
                ui.label("A fast, lightweight image manipulation and viewing desktop app inspired by IrfanView.");
            });

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(egui::RichText::new(format!("v{}", env!("CARGO_PKG_VERSION"))).weak());
            });
        });
    }

    fn toolbar(&self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let has_image = self.engine.has_image();
        let mut button = |ui: &mut egui::Ui, enabled: bool, label: &str, action: Action| {
            if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
                actions.push(action);
            }
        };

        ui.horizontal(|ui| {
            button(ui, true, "📂 Open", Action::Open);
            button(ui, true, "📋 Paste", Action::Paste);
            button(ui, has_image, "💾 Save", Action::Save);
            ui.separator();
            button(ui, self.engine.can_undo(), "↩ Undo", Action::Undo);
            button(ui, self.engine.can_redo(), "↪ Redo", Action::Redo);
            ui.separator();
            button(ui, has_image, "📐 Resize", Action::Resize);
            button(ui, self.viewer.selection.is_some(), "✂ Crop", Action::Crop);
            button(ui, has_image, "⟳ Rotate", Action::RotateCw);
            button(ui, has_image, "⇄ Flip", Action::FlipH);
            ui.separator();
            button(ui, true, "1:1", Action::Zoom100);
            button(ui, true, "Fit", Action::ZoomFit);
            ui.separator();
            button(ui, has_image, "ℹ Info", Action::Info);
        });
    }

    fn update_title(&mut self, ctx: &egui::Context) {
        let version = env!("CARGO_PKG_VERSION");
        let title = if self.engine.has_image() {
            let mod_prefix = if self.engine.is_modified { "* " } else { "" };
            let (w, h) = self.engine.dimensions();
            let dir_info = match (self.dir_index, self.dir_files.len()) {
                (Some(idx), total) if total > 1 => format!(" [{}/{}]", idx + 1, total),
                _ => String::new(),
            };
            format!(
                "{mod_prefix}{}{dir_info} ({w}×{h}) - imge v{version}",
                self.engine.file_name()
            )
        } else {
            format!("imge v{version}")
        };
        // Every viewport command schedules a repaint, so only send actual changes.
        if title != self.last_title {
            self.last_title.clone_from(&title);
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
        }
    }
}

impl eframe::App for ImgeApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        #[cfg(target_os = "macos")]
        for path in crate::macos_open::take_pending() {
            self.perform(Action::Load(path), ctx);
        }

        if ctx.input(|i| i.viewport().close_requested()) {
            if self.engine.is_modified {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.perform(Action::Quit, ctx);
            } else {
                std::process::exit(0);
            }
        }

        if self.focus_frames > 0 {
            let is_focused = ctx.input(|i| i.viewport().focused == Some(true));
            if is_focused {
                self.focus_frames = 0;
            } else {
                self.focus_frames -= 1;
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                ctx.request_repaint_after(std::time::Duration::from_millis(50));
            }
        }

        // A key press goes either to the open dialog or to the shortcuts, never both.
        if self.modal_open() {
            self.show_modals(ctx);
        } else {
            let pressed = ctx.input(|i| actions::from_input(i, &mut self.text_pasted));
            for action in pressed {
                self.perform(action, ctx);
                if self.modal_open() {
                    ctx.request_repaint();
                    break;
                }
            }
        }
        self.handle_drag_and_drop(ctx);

        if std::mem::take(&mut self.viewer.crop_requested) {
            self.crop_to_selection();
        }

        // Fullscreen shows only the image.
        let fullscreen = is_fullscreen(ctx);
        if !fullscreen {
            // Top Menu & Toolbar Panel
            let mut clicked = Vec::new();
            egui::TopBottomPanel::top("top_panel").show(ctx, |ui| {
                self.menu_bar(ui, &mut clicked);
                self.toolbar(ui, &mut clicked);
            });
            for action in clicked {
                self.perform(action, ctx);
            }

            // Bottom Status Bar
            egui::TopBottomPanel::bottom("bottom_panel").show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(&self.status_message);

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if let Some(bytes) = self.engine.file_size_bytes() {
                            let size_str = if bytes < 1024 {
                                format!("{bytes} B")
                            } else if bytes < 1024 * 1024 {
                                format!("{:.1} KB", bytes as f64 / 1024.0)
                            } else {
                                format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
                            };
                            ui.label(size_str);
                            ui.separator();
                        }

                        let zoom_pct = (self.viewer.zoom * 100.0).round() as i32;
                        ui.label(format!("{zoom_pct}%"));
                        ui.separator();

                        let (w, h) = self.engine.dimensions();
                        if w > 0 && h > 0 {
                            ui.label(format!("{w} × {h} px"));
                            ui.separator();
                        }

                        if let Some([_, _, sw, sh]) = self.viewer.selection {
                            ui.label(format!("Selection: {sw} × {sh} px"));
                            ui.separator();
                        }
                    });
                });
            });
        }

        self.upload_texture(ctx);

        // Central Image Canvas
        let mut canvas = egui::CentralPanel::default();
        if fullscreen {
            canvas = canvas.frame(egui::Frame::NONE);
        }
        if self.refit_until.is_some_and(|until| Instant::now() < until) {
            self.needs_fit = true;
            ctx.request_repaint();
        }
        canvas.show(ctx, |ui| {
            let (w, h) = self.engine.dimensions();
            let tex_id = self.texture.as_ref().map(|t| t.id());

            if self.needs_fit && w > 0 && h > 0 {
                self.viewer
                    .fit_to_viewport(ui.available_rect_before_wrap(), w, h);
                self.needs_fit = false;
            }

            self.viewer.ui(ui, tex_id, w, h);
        });

        self.update_title(ctx);

        if self.first_frame {
            self.first_frame = false;
            if std::env::var("IMGE_PROFILE").is_ok() {
                eprintln!("[profile] First frame update() complete");
            }
        }
    }
}
