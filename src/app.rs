use eframe::egui;
use egui_phosphor::regular as ph;
use image::{DynamicImage, RgbaImage};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError, channel};
use std::time::{Duration, Instant, SystemTime};

use crate::actions::{self, Action, MOD_KEY_LABEL};
use crate::dialogs::{
    DiscardAnswer, DiscardModal, ImageInfoModal, LosslessJpegModal, QualityModal, ResizeModal,
    SaveAnswer, SaveQuestion, SaveQuestionModal,
};
use crate::image_engine::{
    EdgePolicy, ImageEngine, JpegLosslessOp, JpegOptions, LoadedImage, LosslessError,
    LosslessJpegConfig, SavedFile, decode_file, is_jpeg_path,
};
use crate::paths::parse_image_path;
use crate::prefetch::{Entry, Prefetcher};
use crate::save_dialog::{SaveTarget, prompt_save_file};
use crate::settings::{Settings, Window};
use crate::viewer::{CanvasStatus, ImageViewer};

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

/// Work that finishes sooner than this appears instant, without a "Loading" flicker.
const INSTANT: Duration = Duration::from_millis(30);
const MAX_QUEUED_ACTIONS: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
enum JobKind {
    /// Reads something; safe to abandon.
    Read,
    /// Computes a new version of the current image, which counts as an unsaved change.
    Edit,
    /// Writes a file; quitting has to wait.
    Write,
    /// Waits for the user in a system file dialog.
    Dialog,
}

/// Slow work running on another thread, so the window stays responsive.
struct Job {
    kind: JobKind,
    label: String,
    result: Receiver<JobResult>,
}

enum JobResult {
    Loaded {
        path: PathBuf,
        loaded: LoadedImage,
        /// Files passed over because they could not be read.
        skipped: Vec<PathBuf>,
        /// Replaces the usual "Loaded ..." message.
        message: Option<String>,
    },
    Resized(Result<DynamicImage, String>),
    Saved(Result<SavedFile, String>),
    PartialEdge(LosslessJpegConfig),
    OpenPicked(Option<PathBuf>),
    ExtraPictures(LosslessJpegConfig),
    SavePicked(Option<SaveTarget>),
    LosslessOutputPicked(Option<SaveTarget>),
    Failed(String),
}

/// Decodes the first readable file of `paths`. `cached` belongs to the first path.
fn load_first(
    paths: Vec<PathBuf>,
    mut cached: Option<Entry>,
    message: Option<String>,
) -> JobResult {
    let mut skipped = Vec::new();
    let mut first_error = None;
    for path in paths {
        let loaded = match cached.take().and_then(|entry| entry.resolve(&path)) {
            Some(loaded) => Ok(loaded),
            None => decode_file(&path),
        };
        match loaded {
            Ok(loaded) => {
                return JobResult::Loaded {
                    path,
                    loaded,
                    skipped,
                    message,
                };
            }
            Err(e) => {
                first_error.get_or_insert(e);
                skipped.push(path);
            }
        }
    }
    let error = first_error.unwrap_or_else(|| "nothing to open".to_string());
    JobResult::Failed(if skipped.len() > 1 {
        format!("No other readable image in this folder ({error})")
    } else {
        format!("Error: {error}")
    })
}

pub struct ImgeApp {
    pub engine: ImageEngine,
    pub viewer: ImageViewer,
    pub resize_modal: ResizeModal,
    pub quality_modal: QualityModal,
    pub info_modal: ImageInfoModal,
    pub lossless_modal: LosslessJpegModal,
    pub discard_modal: DiscardModal,
    pub save_question: SaveQuestionModal,

    ctx: egui::Context,
    job: Option<Job>,
    /// Actions requested while a job was running.
    queue: VecDeque<Action>,
    /// Runs once the image is saved; dropped if saving is cancelled or fails.
    after_save: Option<Action>,
    /// Save as soon as the running edit is finished.
    save_after_edit: bool,
    /// We put an image on the clipboard, which X11 clipboards lose if we just exit.
    owns_clipboard: bool,
    quitting: bool,

    texture: Option<egui::TextureHandle>,
    /// Set when the image changes; the upload happens during the next frame.
    texture_dirty: bool,
    prefetch: Prefetcher,
    settings: Settings,
    window: Window,
    /// Asked for when it is first needed.
    system_theme: Option<crate::system_theme::System>,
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
    pub fn new(initial_path: Option<PathBuf>, ctx: &egui::Context) -> Self {
        let mut fonts = egui::FontDefinitions::default();
        egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
        ctx.set_fonts(fonts);

        let settings = Settings::load();
        let mut app = Self {
            window: settings.window,
            system_theme: None,
            engine: ImageEngine::new(),
            viewer: ImageViewer::new(),
            resize_modal: ResizeModal::default(),
            quality_modal: QualityModal::default(),
            info_modal: ImageInfoModal::default(),
            lossless_modal: LosslessJpegModal::default(),
            discard_modal: DiscardModal::default(),
            save_question: SaveQuestionModal::default(),
            ctx: ctx.clone(),
            job: None,
            queue: VecDeque::new(),
            after_save: None,
            save_after_edit: false,
            owns_clipboard: false,
            quitting: false,
            texture: None,
            texture_dirty: false,
            prefetch: Prefetcher::default(),
            settings,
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

        if let Some(path) = initial_path {
            if path.exists() {
                app.load_file(&path);
            } else {
                app.status_message = format!("File not found: {}", path.display());
                eprintln!("imge: file not found: {}", path.display());
            }
        }

        app
    }

    /// Runs `work` on another thread and hands its result to `finish_job`.
    fn start_job(
        &mut self,
        kind: JobKind,
        label: impl Into<String>,
        work: impl FnOnce() -> JobResult + Send + 'static,
    ) {
        let (sender, result) = channel();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let _ = sender.send(work());
            ctx.request_repaint();
        });
        if kind != JobKind::Dialog {
            match result.recv_timeout(INSTANT) {
                Ok(result) => return self.finish_job(result),
                Err(RecvTimeoutError::Disconnected) => return self.job_crashed(),
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
        self.job = Some(Job {
            kind,
            label: label.into(),
            result,
        });
    }

    /// Picks up the result of a finished job, then runs the actions that waited for it.
    fn poll_job(&mut self, ctx: &egui::Context) {
        if let Some(job) = &self.job {
            match job.result.try_recv() {
                Ok(result) => {
                    self.job = None;
                    self.finish_job(result);
                }
                Err(TryRecvError::Disconnected) => {
                    self.job = None;
                    self.job_crashed();
                }
                Err(TryRecvError::Empty) => return,
            }
            if std::mem::take(&mut self.save_after_edit) {
                self.save_current();
            }
            ctx.request_repaint();
        }
        while self.job.is_none() && !self.modal_open() {
            let Some(action) = self.queue.pop_front() else {
                break;
            };
            self.perform(action, ctx);
        }
        if self.modal_open() {
            self.queue.clear();
        }
    }

    fn job_crashed(&mut self) {
        self.finish_job(JobResult::Failed("Error: operation failed".to_string()));
    }

    fn finish_job(&mut self, result: JobResult) {
        match result {
            JobResult::Loaded {
                path,
                loaded,
                skipped,
                message,
            } => self.show_loaded(path, loaded, &skipped, message),
            JobResult::Resized(Ok(image)) => {
                self.engine.finish_edit(image);
                let (w, h) = self.engine.dimensions();
                self.update_texture();
                self.needs_fit = true;
                self.status_message = format!("Resized to {w} × {h} px");
            }
            JobResult::Resized(Err(e)) => self.fail(format!("Resize error: {e}")),
            JobResult::Saved(Ok(saved)) => {
                let path = saved.path.clone();
                self.engine.finish_save(saved);
                self.update_directory_list(&path);
                self.status_message = format!("Saved {}", self.engine.file_name());
                if let Some(action) = self.after_save.take() {
                    // Goes first: it was requested before anything that is queued.
                    self.queue.push_front(action);
                    self.ctx.request_repaint();
                }
            }
            JobResult::Saved(Err(e)) => self.fail(format!("Save Error: {e}")),
            JobResult::PartialEdge(config) => {
                self.lossless_modal
                    .open_with_edge_warning(&config, self.engine.file_path.clone());
            }
            JobResult::ExtraPictures(config) => {
                self.lossless_modal
                    .open_with_pictures_warning(&config, self.engine.file_path.clone());
            }
            JobResult::OpenPicked(Some(path)) => self.load_file(&path),
            JobResult::SavePicked(Some(target)) => self.save_to(target),
            JobResult::LosslessOutputPicked(Some(target)) => {
                self.lossless_modal.set_output(Some(target.path));
            }
            JobResult::SavePicked(None) => self.after_save = None,
            JobResult::OpenPicked(None) | JobResult::LosslessOutputPicked(None) => {}
            JobResult::Failed(message) => self.fail(message),
        }
    }

    /// Reports a failure and drops the actions that relied on success.
    fn fail(&mut self, message: String) {
        self.status_message = message;
        self.after_save = None;
        self.save_after_edit = false;
        self.queue.retain(|action| *action == Action::Quit);
    }

    pub fn load_file(&mut self, path: &Path) {
        let abs_path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .map(|cwd| cwd.join(path))
                .unwrap_or_else(|_| path.to_path_buf())
        };
        self.load_first_of(vec![abs_path], None);
    }

    /// Loads the first of `paths` that can be read.
    fn load_first_of(&mut self, paths: Vec<PathBuf>, message: Option<String>) {
        let Some(first) = paths.first() else {
            return;
        };
        let name = first.file_name().unwrap_or_default().to_string_lossy();
        let label = format!("Loading {name}...");
        let cached = self.prefetch.take(first);
        self.start_job(JobKind::Read, label, move || {
            load_first(paths, cached, message)
        });
    }

    fn show_loaded(
        &mut self,
        path: PathBuf,
        loaded: LoadedImage,
        skipped: &[PathBuf],
        message: Option<String>,
    ) {
        // Keep the image we are leaving, in case the user goes back.
        if let Some((old_path, old)) = self.engine.take_pristine() {
            self.prefetch.insert(old_path, old);
        }
        self.engine.set_loaded(path.clone(), loaded);
        self.update_directory_list(&path);
        self.prefetch_neighbors();
        self.update_texture();
        self.needs_fit = true;

        self.status_message = message.unwrap_or_else(|| {
            let index_info = match (self.dir_index, self.dir_files.len()) {
                (Some(idx), total) if total > 1 => format!(" [{}/{}]", idx + 1, total),
                _ => String::new(),
            };
            format!("Loaded {}{}", self.engine.file_name(), index_info)
        });
        match skipped {
            [] => {}
            [one] => {
                let name = one.file_name().unwrap_or_default().to_string_lossy();
                self.status_message += &format!(" (skipped unreadable {name})");
            }
            many => {
                self.status_message += &format!(" (skipped {} unreadable files)", many.len());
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
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    let message = format!("Pasted from clipboard: {name}");
                    self.load_first_of(vec![path], Some(message));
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
                    self.owns_clipboard = true;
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

        let name = self.engine.name_for_saving();
        let current_ext = name
            .as_deref()
            .and_then(Path::extension)
            .and_then(|e| e.to_str())
            .map(str::to_string);
        let suggested_name = name
            .and_then(|name| name.to_str().map(str::to_string))
            .unwrap_or_else(crate::save_dialog::generate_new_filename);

        let starting_dir = self
            .engine
            .file_path
            .as_ref()
            .and_then(|p| p.parent())
            .map(Path::to_path_buf);

        self.start_job(JobKind::Dialog, "Choosing where to save...", move || {
            JobResult::SavePicked(prompt_save_file(
                "Save Image As",
                &suggested_name,
                starting_dir.as_deref(),
                current_ext.as_deref(),
            ))
        });
    }

    /// Saves to `target`, first asking about anything that would be lost.
    fn save_to(&mut self, target: SaveTarget) {
        let SaveTarget { path, confirmed } = target;
        if !confirmed && path.exists() {
            self.save_question.open(SaveQuestion::Overwrite(path));
        } else {
            self.save_unless_changed(path);
        }
    }

    fn save_unless_changed(&mut self, path: PathBuf) {
        if self.engine.changed_on_disk(&path) {
            self.save_question.open(SaveQuestion::ChangedOnDisk(path));
        } else {
            self.save_unless_frames_drop(path);
        }
    }

    fn save_unless_frames_drop(&mut self, path: PathBuf) {
        if self.engine.is_multi_frame() && self.engine.file_path.as_ref() == Some(&path) {
            self.save_question.open(SaveQuestion::DropFrames(path));
        } else {
            self.choose_quality_and_save(path);
        }
    }

    fn choose_quality_and_save(&mut self, path: PathBuf) {
        if is_jpeg_path(&path) {
            // Saving a JPEG recompresses it, so let the user pick the quality.
            self.quality_modal.open(
                path,
                self.settings.jpeg_quality,
                self.engine.has_transparency(),
            );
        } else {
            self.perform_save(&path, JpegOptions::default());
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
        } else if !self.engine.name_fits_format() {
            // HEIC is read-only, and a misleading name would silently change the format.
            self.status_message = "Choose a name that fits the format".to_string();
            self.save_as();
        } else {
            self.save_to(SaveTarget {
                path,
                confirmed: true,
            });
        }
    }

    fn perform_save(&mut self, path: &Path, options: JpegOptions) {
        match self.engine.save_job(path, options) {
            Ok(job) => {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                self.start_job(JobKind::Write, format!("Saving {name}..."), move || {
                    JobResult::Saved(job.run())
                });
            }
            Err(e) => self.fail(format!("Save Error: {e}")),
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

    /// Loads the image `step` places away in the current directory, passing over files
    /// that cannot be read.
    fn browse(&mut self, step: isize) {
        let len = self.dir_files.len() as isize;
        if len == 0 {
            return;
        }
        let (start, count) = match self.dir_index {
            // Going around should not end up at the current image, unless it is the only one.
            Some(i) => (i as isize + step, (len - 1).max(1)),
            None => (0, len),
        };
        let paths = (0..count)
            .map(|n| self.dir_files[(start + n * step).rem_euclid(len) as usize].clone())
            .collect();
        self.load_first_of(paths, None);
    }

    /// Applies an edit, then shows the message and refreshes the canvas if it changed anything.
    fn edit(&mut self, message: &str, edit: impl FnOnce(&mut ImageEngine) -> bool) {
        let old_size = self.engine.dimensions();
        if edit(&mut self.engine) {
            self.update_texture();
            self.needs_fit |= self.engine.dimensions() != old_size;
            self.status_message = message.to_string();
        }
    }

    /// Decides whether an action can run while a job is active, queueing it if it can wait.
    fn allowed_during_job(&mut self, action: &Action) -> bool {
        let Some(job) = &mut self.job else {
            return true;
        };
        match action {
            Action::ZoomIn
            | Action::ZoomOut
            | Action::Zoom100
            | Action::ZoomFit
            | Action::ClearSelection
            | Action::ToggleFullscreen => return true,
            Action::Quit if job.kind != JobKind::Write => return true,
            _ => {}
        }
        if job.kind == JobKind::Dialog {
            // The status bar shows the label for as long as the dialog is open.
            job.label = "Close the file dialog first".to_string();
            return false;
        }
        // A held arrow key must not pile up images to load.
        let browsing = matches!(action, Action::Next | Action::Prev);
        let room = if browsing { 1 } else { MAX_QUEUED_ACTIONS };
        if self.queue.len() < room || *action == Action::Quit {
            self.queue.push_back(action.clone());
        }
        false
    }

    fn job_is(&self, kind: JobKind) -> bool {
        self.job.as_ref().is_some_and(|job| job.kind == kind)
    }

    fn has_unsaved_changes(&self) -> bool {
        self.engine.is_modified || self.job_is(JobKind::Edit)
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
        // An open dialog refers to the current image, so nothing may change underneath it.
        if self.modal_open() || !self.allowed_during_job(&action) {
            return;
        }
        if self.job.is_none() {
            self.after_save = None;
        }
        if self.has_unsaved_changes() && action.discards_image() {
            self.discard_modal.open(action);
            ctx.request_repaint();
        } else {
            self.run(action, ctx);
        }
    }

    fn run(&mut self, action: Action, ctx: &egui::Context) {
        match action {
            Action::Open => {
                self.start_job(JobKind::Dialog, "Choosing a file...", || {
                    JobResult::OpenPicked(
                        rfd::FileDialog::new()
                            .add_filter("Images", SUPPORTED_EXTS)
                            .pick_file(),
                    )
                });
            }
            Action::Load(path) => self.load_file(&path),
            Action::Paste => self.paste_from_clipboard(),
            Action::Copy => self.copy_to_clipboard(),
            Action::Save => self.save_current(),
            Action::SaveAs => self.save_as(),
            Action::Undo => self.edit("Undo", ImageEngine::undo),
            Action::Redo => self.edit("Redo", ImageEngine::redo),
            Action::Resize => {
                if self.engine.has_image() {
                    let (w, h) = self.engine.dimensions();
                    self.resize_modal.open(w, h);
                }
            }
            Action::Crop => self.crop_to_selection(),
            Action::ClearSelection => self.viewer.clear_selection(),
            Action::RotateCw => self.edit("Rotated 90° CW", ImageEngine::rotate_cw),
            Action::RotateCcw => self.edit("Rotated 90° CCW", ImageEngine::rotate_ccw),
            Action::FlipH => self.edit("Flipped horizontally", ImageEngine::flip_h),
            Action::FlipV => self.edit("Flipped vertically", ImageEngine::flip_v),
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
            Action::SetTheme(theme) => self.choose_theme(theme, ctx),
            Action::ToggleFullscreen => {
                let enable = !is_fullscreen(ctx);
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(enable));
                self.refit_until = Some(Instant::now() + Duration::from_millis(300));
            }
            Action::Next => self.browse(1),
            Action::Prev => self.browse(-1),
            // `perform` resolves Escape into a more specific action.
            Action::Escape => {}
            Action::Quit => self.quit(ctx),
        }
        ctx.request_repaint();
    }

    fn choose_theme(&mut self, theme: egui::ThemePreference, ctx: &egui::Context) {
        self.settings.theme = theme;
        self.apply_theme(ctx);
        if let Err(e) = self.settings.save() {
            self.status_message = format!("Could not save the theme setting: {e}");
        }
    }

    fn apply_theme(&mut self, ctx: &egui::Context) {
        // On Linux, egui does not know what the desktop uses.
        let theme = if self.settings.theme == egui::ThemePreference::System {
            let system = self
                .system_theme
                .get_or_insert_with(|| crate::system_theme::System::follow(ctx));
            system.theme().unwrap_or(egui::Theme::Dark).into()
        } else {
            self.settings.theme
        };

        if ctx.options(|o| o.theme_preference) != theme {
            ctx.set_theme(theme);
        }
    }

    /// Notes the size of the window, to open with it next time.
    fn note_window(&mut self, ctx: &egui::Context) {
        let (rect, maximized, fullscreen) = ctx.input(|i| {
            let v = i.viewport();
            (v.inner_rect, v.maximized, v.fullscreen)
        });
        if fullscreen == Some(true) {
            return;
        }
        self.window.maximized = maximized.unwrap_or(false);
        // While maximized, keep the size to go back to.
        if let Some(rect) = rect
            && !self.window.maximized
        {
            self.window.size = rect.size().into();
        }
    }

    fn save_window(&self) {
        // Another imge window may have changed the other settings meanwhile.
        let mut settings = Settings::load();
        let rounded = |w: Window| (w.size.map(f32::round), w.maximized);
        if rounded(settings.window) != rounded(self.window) {
            settings.window = self.window;
            // Not worth keeping the window open for.
            let _ = settings.save();
        }
    }

    fn quit(&mut self, ctx: &egui::Context) {
        self.save_window();
        if self.owns_clipboard {
            // Shutting down properly passes the copied image to the clipboard manager.
            self.quitting = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else {
            std::process::exit(0);
        }
    }

    /// Handles a click on the window's close button.
    fn handle_close_request(&mut self, ctx: &egui::Context) {
        if self.quitting || !ctx.input(|i| i.viewport().close_requested()) {
            return;
        }
        if self.has_unsaved_changes() || self.job_is(JobKind::Write) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            // The question must be visible, and replaces any other dialog.
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            self.close_modals();
            self.perform(Action::Quit, ctx);
        } else {
            self.quit(ctx);
        }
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

    fn open_modals(&self) -> [bool; 6] {
        [
            self.resize_modal.is_open,
            self.quality_modal.is_open,
            self.info_modal.is_open,
            self.lossless_modal.is_open,
            self.discard_modal.is_open(),
            self.save_question.is_open(),
        ]
    }

    fn modal_open(&self) -> bool {
        self.open_modals().contains(&true)
    }

    fn close_modals(&mut self) {
        self.resize_modal.is_open = false;
        self.quality_modal.is_open = false;
        self.info_modal.is_open = false;
        self.lossless_modal.is_open = false;
        self.save_question.close();
        self.after_save = None;
        self.save_after_edit = false;
    }

    /// Draws the open dialog and applies whatever it was confirmed with. Only one is
    /// handled per frame, so a key press cannot also confirm the dialog that follows.
    fn show_modals(&mut self, ctx: &egui::Context) {
        crate::dialogs::ignore_stray_space(ctx);
        let open_before = self.open_modals();
        if self.discard_modal.is_open() {
            match self.discard_modal.show(ctx) {
                Some(DiscardAnswer::Discard(action)) => self.run(action, ctx),
                Some(DiscardAnswer::SaveFirst(action)) => {
                    self.after_save = Some(action);
                    if self.job_is(JobKind::Edit) {
                        self.save_after_edit = true;
                    } else {
                        self.save_current();
                    }
                }
                None => {}
            }
        } else if self.job.is_some() {
            // A file dialog opened from one of our dialogs has to finish first.
        } else if self.save_question.is_open() {
            match self.save_question.show(ctx) {
                Some(SaveAnswer::Yes(SaveQuestion::Overwrite(path))) => {
                    self.save_to(SaveTarget {
                        path,
                        confirmed: true,
                    });
                }
                Some(SaveAnswer::Yes(SaveQuestion::ChangedOnDisk(path))) => {
                    self.save_unless_frames_drop(path);
                }
                Some(SaveAnswer::Yes(SaveQuestion::DropFrames(path))) => {
                    self.choose_quality_and_save(path);
                }
                Some(SaveAnswer::SaveAs) => self.save_as(),
                Some(SaveAnswer::Cancel) => self.after_save = None,
                None => {}
            }
        } else if self.quality_modal.is_open {
            self.quality_modal.show(ctx);
            if let Some((path, options)) = self.quality_modal.should_apply.take() {
                self.remember_quality(options.quality);
                self.perform_save(&path, options);
            } else if !self.quality_modal.is_open {
                self.after_save = None;
            }
        } else if self.resize_modal.is_open {
            self.resize_modal.show(ctx);
            if let Some((w, h, filter)) = self.resize_modal.should_apply.take()
                && let Some(job) = self.engine.resize_job(w, h, filter)
            {
                self.start_job(JobKind::Edit, "Resizing...", move || {
                    JobResult::Resized(job.run())
                });
            }
        } else if self.info_modal.is_open {
            self.info_modal.show(ctx);
        } else if self.lossless_modal.is_open {
            self.lossless_modal.show(ctx);
            if let Some(config) = self.lossless_modal.should_apply.take() {
                self.apply_lossless(config);
            } else if std::mem::take(&mut self.lossless_modal.pick_output) {
                self.pick_lossless_output();
            }
        }
        if self.open_modals() != open_before {
            // Draw the dialog that follows, if any.
            ctx.request_repaint();
        }
    }

    fn remember_quality(&mut self, quality: u8) {
        if self.settings.jpeg_quality != quality {
            self.settings.jpeg_quality = quality;
            // Not worth an error message: the image itself is still saved.
            let _ = self.settings.save();
        }
    }

    fn pick_lossless_output(&mut self) {
        let source = self.engine.file_path.clone().unwrap_or_default();
        let name = source
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        self.start_job(JobKind::Dialog, "Choosing where to save...", move || {
            let target = prompt_save_file(
                "Save Transformed Copy As",
                &name,
                source.parent(),
                Some("jpg"),
            );
            JobResult::LosslessOutputPicked(target.map(|mut target| {
                if !is_jpeg_path(&target.path) {
                    target.path.set_extension("jpg");
                }
                target
            }))
        });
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
        self.apply_lossless(LosslessJpegConfig {
            op,
            create_backup: false,
            edges: EdgePolicy::Refuse,
            drop_extra_pictures: false,
            reset_exif_orientation: true,
            destination_path: None,
        });
    }

    fn apply_lossless(&mut self, config: LosslessJpegConfig) {
        let job = match self.engine.lossless_job(config.clone()) {
            Ok(job) => job,
            Err(e) => return self.fail(format!("Lossless transform error: {e}")),
        };
        self.start_job(JobKind::Write, "Transforming...", move || {
            let message = format!("Losslessly transformed ({})", config.op.description());
            match job.run() {
                Ok(path) => load_first(vec![path], None, Some(message)),
                Err(LosslessError::PartialEdge) => JobResult::PartialEdge(config),
                Err(LosslessError::ExtraPictures) => JobResult::ExtraPictures(config),
                Err(e) => JobResult::Failed(format!("Lossless transform error: {e}")),
            }
        });
    }

    fn handle_drag_and_drop(&mut self, ctx: &egui::Context) {
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        if let Some(file) = dropped.iter().find(|f| f.path().is_file()) {
            if self.modal_open() {
                self.status_message = "Close the open dialog first".to_string();
            } else {
                self.perform(Action::Load(file.path().to_path_buf()), ctx);
            }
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
                        "Rotate 180° (Lossless)",
                        lossless(JpegLosslessOp::Rot180),
                    );
                    ui.separator();
                    item(
                        ui,
                        is_jpeg,
                        "⬌ Flip Horizontal (Lossless)",
                        lossless(JpegLosslessOp::Hflip),
                    );
                    item(
                        ui,
                        is_jpeg,
                        "⬍ Flip Vertical (Lossless)",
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
                    "Fullscreen (F11)",
                    Action::ToggleFullscreen,
                );
                ui.separator();
                let preload_label = if self.settings.preload {
                    "Preload Adjacent Images: On"
                } else {
                    "Preload Adjacent Images: Off"
                };
                item(ui, true, preload_label, Action::TogglePreload);
                ui.separator();
                ui.menu_button("Theme", |ui| {
                    for (name, theme) in [
                        ("Auto (as the desktop)", egui::ThemePreference::System),
                        ("Light", egui::ThemePreference::Light),
                        ("Dark", egui::ThemePreference::Dark),
                    ] {
                        let mark = if self.settings.theme == theme { "✔" } else { "    " };
                        item(ui, true, &format!("{mark} {name}"), Action::SetTheme(theme));
                    }
                });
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
        let mut button = |ui: &mut egui::Ui, enabled, face: egui::RichText, name, key, action| {
            let tip = format!("{name}   ({key})");
            let button = egui::Button::new(face).frame_when_inactive(false);
            let response = ui
                .add_enabled(enabled, button)
                .on_hover_text(&tip)
                .on_disabled_hover_text(&tip);
            if response.clicked() {
                actions.push(action);
            }
        };
        let icon = |glyph: &str| egui::RichText::new(glyph).size(18.0);
        let ctrl = |key: &str| format!("{MOD_KEY_LABEL}+{key}");
        let plain = |key: &str| key.to_string();
        let (can_undo, can_redo) = (self.engine.can_undo(), self.engine.can_redo());
        let can_crop = self.viewer.selection.is_some();

        ui.horizontal(|ui| {
            // The padding is part of the button's background under the mouse, so it replaces
            // most of the gap.
            ui.spacing_mut().button_padding = egui::vec2(4.0, 3.0);
            ui.spacing_mut().item_spacing.x = 2.0;

            button(
                ui,
                true,
                icon(ph::FOLDER_OPEN),
                "Open",
                ctrl("O"),
                Action::Open,
            );
            button(
                ui,
                true,
                icon(ph::CLIPBOARD_TEXT),
                "Paste",
                ctrl("V"),
                Action::Paste,
            );
            button(
                ui,
                has_image,
                icon(ph::FLOPPY_DISK),
                "Save",
                ctrl("S"),
                Action::Save,
            );
            ui.separator();
            button(
                ui,
                can_undo,
                icon(ph::ARROW_U_UP_LEFT),
                "Undo",
                ctrl("Z"),
                Action::Undo,
            );
            button(
                ui,
                can_redo,
                icon(ph::ARROW_U_UP_RIGHT),
                "Redo",
                ctrl("Y"),
                Action::Redo,
            );
            ui.separator();
            button(
                ui,
                has_image,
                icon(ph::RESIZE),
                "Resize",
                ctrl("R"),
                Action::Resize,
            );
            button(
                ui,
                can_crop,
                icon(ph::CROP),
                "Crop",
                plain("Enter"),
                Action::Crop,
            );
            button(
                ui,
                has_image,
                icon(ph::ARROW_CLOCKWISE),
                "Rotate",
                plain("R"),
                Action::RotateCw,
            );
            button(
                ui,
                has_image,
                icon(ph::FLIP_HORIZONTAL),
                "Flip",
                plain("H"),
                Action::FlipH,
            );
            ui.separator();
            // No icon says this as clearly.
            button(
                ui,
                true,
                "1:1".into(),
                "Actual size",
                plain("1"),
                Action::Zoom100,
            );
            button(
                ui,
                true,
                icon(ph::CORNERS_OUT),
                "Fit to window",
                plain("F"),
                Action::ZoomFit,
            );
            ui.separator();
            button(
                ui,
                has_image,
                icon(ph::INFO),
                "Info",
                plain("I"),
                Action::Info,
            );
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
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.apply_theme(ctx);
        self.poll_job(ctx);
        self.handle_close_request(ctx);
    }

    fn ui(&mut self, root: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = &root.ctx().clone();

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
            self.perform(Action::Crop, ctx);
        }

        // Fullscreen shows only the image.
        let fullscreen = is_fullscreen(ctx);
        if !fullscreen {
            // Top Menu & Toolbar Panel
            let mut clicked = Vec::new();
            let modal_open = self.modal_open();
            egui::Panel::top("top_panel").show(root, |ui| {
                if modal_open {
                    ui.disable();
                }
                self.menu_bar(ui, &mut clicked);
                self.toolbar(ui, &mut clicked);
            });
            for action in clicked {
                self.perform(action, ctx);
            }

            // Bottom Status Bar
            egui::Panel::bottom("bottom_panel").show(root, |ui| {
                ui.horizontal(|ui| {
                    if let Some(job) = &self.job {
                        if job.kind != JobKind::Dialog {
                            ui.spinner();
                        }
                        ui.label(&job.label);
                    } else {
                        ui.label(&self.status_message);
                    }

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
        let status = if self.modal_open() {
            CanvasStatus::Blocked
        } else if self.job_is(JobKind::Read) {
            CanvasStatus::Loading
        } else {
            CanvasStatus::Ready
        };
        canvas.show(root, |ui| {
            let (w, h) = self.engine.dimensions();
            let tex_id = self.texture.as_ref().map(|t| t.id());

            if self.needs_fit && w > 0 && h > 0 {
                self.viewer
                    .fit_to_viewport(ui.available_rect_before_wrap(), w, h);
                self.needs_fit = false;
            }

            self.viewer.ui(ui, tex_id, w, h, status);
        });

        self.update_title(ctx);
        self.note_window(ctx);

        if self.first_frame {
            self.first_frame = false;
            if std::env::var("IMGE_PROFILE").is_ok() {
                eprintln!("[profile] First frame update() complete");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};

    /// A directory that is removed when the test ends.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("imge_app_{}_{name}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn image(&self, name: &str, width: u32) -> PathBuf {
            let path = self.0.join(name);
            let image = RgbaImage::from_pixel(width, 10, Rgba([9, 9, 9, 255]));
            DynamicImage::ImageRgba8(image)
                .to_rgb8()
                .save(&path)
                .unwrap();
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn app() -> (ImgeApp, egui::Context) {
        let ctx = egui::Context::default();
        (ImgeApp::new(None, &ctx), ctx)
    }

    /// Waits for running jobs and queued actions.
    fn settle(app: &mut ImgeApp, ctx: &egui::Context) {
        while app.job.is_some() || (!app.queue.is_empty() && !app.modal_open()) {
            app.poll_job(ctx);
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn act(app: &mut ImgeApp, ctx: &egui::Context, action: Action) {
        app.perform(action, ctx);
        settle(app, ctx);
    }

    /// Runs one frame of the dialogs with a key pressed.
    fn press(app: &mut ImgeApp, ctx: &egui::Context, key: egui::Key) {
        send(
            app,
            ctx,
            egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            },
        );
    }

    fn send(app: &mut ImgeApp, ctx: &egui::Context, event: egui::Event) {
        let input = egui::RawInput {
            events: vec![event],
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| app.show_modals(&ui.ctx().clone()));
        // Nothing is painted here, and egui insists on that being deliberate.
        output.textures_delta.clear();
        settle(app, ctx);
    }

    /// Moves the keyboard focus on, and returns the position of the focused widget.
    fn tab(app: &mut ImgeApp, ctx: &egui::Context) -> Option<egui::Pos2> {
        press(app, ctx, egui::Key::Tab);
        press(app, ctx, egui::Key::F1); // draws the new focus
        let id = ctx.memory(|m| m.focused())?;
        ctx.read_response(id).map(|response| response.rect.min)
    }

    #[test]
    fn browsing_skips_unreadable_files() {
        let dir = TempDir::new("browse");
        let a = dir.image("a.png", 10);
        std::fs::write(dir.0.join("b.png"), b"junk").unwrap();
        dir.image("c.png", 30);
        let (mut app, ctx) = app();
        app.load_file(&a);
        settle(&mut app, &ctx);

        act(&mut app, &ctx, Action::Next);
        assert_eq!(app.engine.file_name(), "c.png");
        assert!(app.status_message.contains("skipped unreadable b.png"));
        act(&mut app, &ctx, Action::Prev);
        assert_eq!(app.engine.file_name(), "a.png");

        // Nothing else to show: stay, and say so.
        std::fs::write(dir.0.join("c.png"), b"junk").unwrap();
        act(&mut app, &ctx, Action::Next);
        assert_eq!(app.engine.file_name(), "a.png");
        assert!(app.status_message.contains("No other readable image"));
    }

    #[test]
    fn fonts_have_all_icons() {
        let (_app, ctx) = app();
        let toolbar = [
            ph::FOLDER_OPEN,
            ph::CLIPBOARD_TEXT,
            ph::FLOPPY_DISK,
            ph::ARROW_U_UP_LEFT,
            ph::ARROW_U_UP_RIGHT,
            ph::RESIZE,
            ph::CROP,
            ph::ARROW_CLOCKWISE,
            ph::FLIP_HORIZONTAL,
            ph::CORNERS_OUT,
            ph::INFO,
        ];
        let icons = toolbar.concat() + "⟳⟲⬌⬍📁✔⚠";
        let mut missing = String::new();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let font = egui::FontId::proportional(14.0);
            missing = icons
                .chars()
                .filter(|&c| !ui.ctx().fonts_mut(|f| f.has_glyph(&font, c)))
                .collect();
        });
        output.textures_delta.clear();
        assert_eq!(missing, "");
    }

    #[test]
    fn missing_file_is_reported() {
        let app = ImgeApp::new(Some("/nonexistent/x.png".into()), &egui::Context::default());
        assert_eq!(app.status_message, "File not found: /nonexistent/x.png");
    }

    #[test]
    fn open_dialog_blocks_other_actions() {
        let dir = TempDir::new("modal");
        let a = dir.image("a.jpg", 10);
        let b = dir.image("b.jpg", 20);
        let (mut app, ctx) = app();
        app.load_file(&a);
        settle(&mut app, &ctx);
        act(&mut app, &ctx, Action::FlipH);
        act(&mut app, &ctx, Action::Save);
        assert!(app.quality_modal.is_open);

        act(&mut app, &ctx, Action::Load(b));
        act(&mut app, &ctx, Action::RotateCw);
        assert_eq!(app.engine.file_path.as_ref(), Some(&a));
        assert_eq!(app.engine.dimensions(), (10, 10));

        press(&mut app, &ctx, egui::Key::Enter);
        assert!(!app.modal_open());
        assert!(!app.engine.is_modified);
    }

    #[test]
    fn unconfirmed_overwrite_asks_first() {
        let dir = TempDir::new("overwrite");
        let a = dir.image("a.png", 10);
        let existing = dir.image("b.png", 20);
        let before = std::fs::read(&existing).unwrap();
        let (mut app, ctx) = app();
        app.load_file(&a);
        settle(&mut app, &ctx);

        let target = |confirmed| SaveTarget {
            path: existing.clone(),
            confirmed,
        };
        app.save_to(target(false));
        settle(&mut app, &ctx);
        assert!(app.save_question.is_open());
        press(&mut app, &ctx, egui::Key::Escape);
        assert!(!app.modal_open());
        assert_eq!(std::fs::read(&existing).unwrap(), before);

        app.save_to(target(true));
        settle(&mut app, &ctx);
        assert_ne!(std::fs::read(&existing).unwrap(), before);
    }

    #[test]
    fn saving_over_an_animation_asks_first() {
        let dir = TempDir::new("animation");
        let path = dir.0.join("a.gif");
        let mut encoder =
            image::codecs::gif::GifEncoder::new(std::fs::File::create(&path).unwrap());
        for shade in [0, 200] {
            let frame = RgbaImage::from_pixel(8, 8, Rgba([shade, shade, shade, 255]));
            encoder.encode_frame(image::Frame::new(frame)).unwrap();
        }
        drop(encoder);
        let before = std::fs::read(&path).unwrap();

        let (mut app, ctx) = app();
        app.load_file(&path);
        settle(&mut app, &ctx);
        act(&mut app, &ctx, Action::FlipH);
        act(&mut app, &ctx, Action::Save);
        assert!(app.save_question.is_open());
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn saving_from_the_unsaved_changes_dialog_continues_the_action() {
        let dir = TempDir::new("discard");
        let a = dir.image("a.png", 10);
        let b = dir.image("b.png", 20);
        let (mut app, ctx) = app();
        app.load_file(&a);
        settle(&mut app, &ctx);
        act(&mut app, &ctx, Action::Crop); // no selection: nothing happens
        assert!(!app.engine.is_modified);
        act(&mut app, &ctx, Action::RotateCw);

        act(&mut app, &ctx, Action::Next);
        assert!(app.discard_modal.is_open());
        press(&mut app, &ctx, egui::Key::Escape);
        assert_eq!(app.engine.file_path.as_ref(), Some(&a));

        act(&mut app, &ctx, Action::Load(b.clone()));
        press(&mut app, &ctx, egui::Key::Enter);
        assert_eq!(app.engine.file_path.as_ref(), Some(&b));
        assert_eq!(image::image_dimensions(&a).unwrap(), (10, 10));
    }

    #[test]
    fn cancelled_save_keeps_the_image() {
        let dir = TempDir::new("cancel");
        let a = dir.image("a.jpg", 10);
        let b = dir.image("b.jpg", 20);
        let (mut app, ctx) = app();
        app.load_file(&a);
        settle(&mut app, &ctx);
        act(&mut app, &ctx, Action::FlipV);
        act(&mut app, &ctx, Action::Load(b));
        press(&mut app, &ctx, egui::Key::Enter); // save first
        assert!(app.quality_modal.is_open, "Enter must not confirm both");
        press(&mut app, &ctx, egui::Key::Escape);
        assert_eq!(app.engine.file_path.as_ref(), Some(&a));
        assert!(app.engine.is_modified);
        assert!(app.after_save.is_none());
    }

    #[test]
    fn rotating_and_undoing_refit_the_view() {
        let dir = TempDir::new("refit");
        let a = dir.image("a.png", 40);
        let (mut app, ctx) = app();
        app.load_file(&a);
        settle(&mut app, &ctx);
        for (action, refits) in [
            (Action::FlipH, false),
            (Action::RotateCw, true),
            (Action::Undo, true),
        ] {
            app.needs_fit = false;
            act(&mut app, &ctx, action);
            assert_eq!(app.needs_fit, refits);
        }
    }

    #[test]
    fn partial_edges_open_the_lossless_dialog() {
        let dir = TempDir::new("lossless");
        let a = dir.image("a.jpg", 43); // 43 × 10 does not fill whole blocks
        let before = std::fs::read(&a).unwrap();
        let (mut app, ctx) = app();
        app.load_file(&a);
        settle(&mut app, &ctx);
        act(&mut app, &ctx, Action::Lossless(JpegLosslessOp::Rot90));
        assert!(app.lossless_modal.is_open);
        assert!(app.lossless_modal.trim_partial_mcu);
        assert_eq!(std::fs::read(&a).unwrap(), before);
    }

    #[test]
    fn enter_closes_the_lossless_dialog_for_other_formats() {
        let dir = TempDir::new("lossless_png");
        let a = dir.image("a.png", 10);
        let (mut app, ctx) = app();
        app.load_file(&a);
        settle(&mut app, &ctx);
        act(&mut app, &ctx, Action::LosslessDialog);
        assert!(app.lossless_modal.is_open);
        press(&mut app, &ctx, egui::Key::Enter);
        assert!(!app.modal_open());
    }

    #[test]
    fn enter_presses_the_focused_button() {
        let dir = TempDir::new("focus");
        let a = dir.image("a.jpg", 16);
        let before = std::fs::read(&a).unwrap();
        let (mut app, ctx) = app();
        app.load_file(&a);
        settle(&mut app, &ctx);
        act(&mut app, &ctx, Action::RotateCw);
        act(&mut app, &ctx, Action::Quit);
        assert!(app.discard_modal.is_open());
        // Cancel is the rightmost button of the bottom row.
        let mut positions = Vec::new();
        for _ in 0..12 {
            positions.extend(tab(&mut app, &ctx));
        }
        let cancel = positions
            .into_iter()
            .max_by(|a, b| (a.y, a.x).partial_cmp(&(b.y, b.x)).unwrap())
            .unwrap();
        assert!((0..12).any(|_| tab(&mut app, &ctx) == Some(cancel)));
        press(&mut app, &ctx, egui::Key::Enter);
        assert!(
            !app.modal_open(),
            "neither saving nor asking for the quality"
        );
        assert!(app.engine.is_modified);
        assert!(!app.quitting);
        assert_eq!(std::fs::read(&a).unwrap(), before);
    }

    #[test]
    fn enter_in_a_number_field_confirms_the_resize() {
        let dir = TempDir::new("field");
        let a = dir.image("a.png", 10);
        let (mut app, ctx) = app();
        app.load_file(&a);
        settle(&mut app, &ctx);
        app.resize_modal.open(10, 10);
        app.resize_modal.width = 5;
        assert!((0..20).any(|_| {
            tab(&mut app, &ctx);
            ctx.text_edit_focused()
        }));
        press(&mut app, &ctx, egui::Key::Enter);
        assert!(!app.modal_open());
        assert!(app.engine.is_modified);
    }

    /// Draws a dialog that has just opened, until it has settled.
    fn draw(app: &mut ImgeApp, ctx: &egui::Context) {
        for _ in 0..3 {
            press(app, ctx, egui::Key::F1);
        }
    }

    #[test]
    fn dialogs_open_with_the_focus_set() {
        let dir = TempDir::new("initial");
        let a = dir.image("a.jpg", 16);
        type Open = fn(&mut ImgeApp, PathBuf);
        let opened: [(&str, bool, Open); 7] = [
            ("resize", true, |app, _| app.resize_modal.open(16, 10)),
            ("quality", true, |app, a| {
                app.quality_modal.open(a, 90, true)
            }),
            ("question", false, |app, a| {
                app.save_question.open(SaveQuestion::Overwrite(a));
            }),
            ("discard", false, |app, _| {
                app.discard_modal.open(Action::Next)
            }),
            ("info", false, |app, _| {
                app.info_modal.open(app.engine.get_metadata());
            }),
            ("lossless", false, |app, a| {
                app.lossless_modal.open(true, false, Some(a));
            }),
            ("not a jpeg", false, |app, a| {
                app.lossless_modal.open(false, false, Some(a));
            }),
        ];
        for (name, is_field, open) in opened {
            let (mut app, ctx) = app();
            app.load_file(&a);
            settle(&mut app, &ctx);
            open(&mut app, a.clone());
            draw(&mut app, &ctx);
            assert!(ctx.memory(|m| m.focused()).is_some(), "{name}");
            assert_eq!(ctx.text_edit_focused(), is_field, "{name}");
            // Neither a stray Space nor Escape may confirm anything.
            press(&mut app, &ctx, egui::Key::Space);
            assert!(app.modal_open(), "{name}");
            press(&mut app, &ctx, egui::Key::Escape);
            assert!(!app.modal_open(), "{name}");
        }
    }

    #[test]
    fn typing_replaces_the_focused_number() {
        let (mut app, ctx) = app();
        app.resize_modal.open(160, 100);
        draw(&mut app, &ctx);
        send(&mut app, &ctx, egui::Event::Text("80".into()));
        assert_eq!((app.resize_modal.width, app.resize_modal.height), (80, 50));

        app.resize_modal.is_open = false;
        app.quality_modal.open(PathBuf::from("a.jpg"), 90, false);
        draw(&mut app, &ctx);
        send(&mut app, &ctx, egui::Event::Text("75".into()));
        assert_eq!(app.quality_modal.options.quality, 75);
        press(&mut app, &ctx, egui::Key::ArrowDown);
        assert_eq!(app.quality_modal.options.quality, 74);
    }

    #[test]
    fn browsing_keys_do_not_answer_the_unsaved_changes_dialog() {
        let (mut app, ctx) = app();
        app.discard_modal.open(Action::Next);
        draw(&mut app, &ctx);
        let focused = ctx.memory(|m| m.focused());
        for _ in 0..3 {
            press(&mut app, &ctx, egui::Key::ArrowRight);
            press(&mut app, &ctx, egui::Key::Space);
        }
        assert!(app.discard_modal.is_open());
        assert_eq!(ctx.memory(|m| m.focused()), focused);
        // Space still works on a button the user has moved to: here Discard.
        tab(&mut app, &ctx);
        press(&mut app, &ctx, egui::Key::Space);
        assert!(!app.discard_modal.is_open());
    }

    #[test]
    fn escape_closes_an_open_dropdown_first() {
        let (mut app, ctx) = app();
        app.resize_modal.open(160, 100);
        draw(&mut app, &ctx);
        for _ in 0..20 {
            tab(&mut app, &ctx);
            // Space does nothing to a number, and opens the dropdown.
            if !ctx.text_edit_focused() {
                press(&mut app, &ctx, egui::Key::Space);
            }
            if egui::Popup::is_any_open(&ctx) || !app.modal_open() {
                break;
            }
        }
        assert!(egui::Popup::is_any_open(&ctx));
        press(&mut app, &ctx, egui::Key::Escape);
        assert!(app.resize_modal.is_open);
        press(&mut app, &ctx, egui::Key::F1);
        assert!(!egui::Popup::is_any_open(&ctx));
        press(&mut app, &ctx, egui::Key::Escape);
        assert!(!app.modal_open());
    }

    #[test]
    fn arrows_scroll_the_exif_list() {
        let dir = TempDir::new("exif");
        let a = dir.image("a.png", 10);
        let (mut app, ctx) = app();
        app.load_file(&a);
        settle(&mut app, &ctx);
        let mut meta = app.engine.get_metadata().unwrap();
        meta.exif_tags = (0..60).map(|i| (format!("Tag {i}"), "x".into())).collect();
        app.info_modal.open(Some(meta));
        draw(&mut app, &ctx);
        let focused = ctx.memory(|m| m.focused());
        let offset_after = |app: &mut ImgeApp, key| {
            press(app, &ctx, key);
            for _ in 0..60 {
                press(app, &ctx, egui::Key::F1); // the scrolling is animated
            }
            app.info_modal.exif_scroll
        };
        let down = offset_after(&mut app, egui::Key::ArrowDown);
        assert!(down > 0.0);
        let page = offset_after(&mut app, egui::Key::PageDown);
        assert!(page > down);
        assert!(offset_after(&mut app, egui::Key::PageUp) < page);
        assert_eq!(ctx.memory(|m| m.focused()), focused);
    }

    #[test]
    fn quitting_during_a_resize_saves_the_resized_image() {
        let dir = TempDir::new("quit_resize");
        let a = dir.image("a.png", 10);
        let (mut app, ctx) = app();
        app.load_file(&a);
        settle(&mut app, &ctx);
        app.owns_clipboard = true; // makes quitting close the window, not end the process
        app.start_job(JobKind::Edit, "Resizing...", || {
            std::thread::sleep(Duration::from_millis(150));
            JobResult::Resized(Ok(DynamicImage::new_rgb8(4, 2)))
        });
        app.perform(Action::Quit, &ctx);
        assert!(app.discard_modal.is_open(), "the resize is not saved yet");
        assert!(app.job.is_some());
        press(&mut app, &ctx, egui::Key::Enter);
        assert_eq!(image::image_dimensions(&a).unwrap(), (4, 2));
        assert!(app.quitting);
    }

    #[test]
    fn zooming_while_saving_keeps_the_pending_action() {
        let (mut app, ctx) = app();
        app.start_job(JobKind::Write, "Saving...", || {
            std::thread::sleep(Duration::from_millis(100));
            JobResult::Failed(String::new())
        });
        app.after_save = Some(Action::Next);
        app.perform(Action::ZoomIn, &ctx);
        assert_eq!(app.after_save, Some(Action::Next));
        settle(&mut app, &ctx);
        assert_eq!(app.after_save, None);
    }

    #[test]
    fn crashed_job_is_reported() {
        let (mut app, ctx) = app();
        app.start_job(JobKind::Read, "Working...", || {
            panic!("expected in this test")
        });
        settle(&mut app, &ctx);
        assert_eq!(app.status_message, "Error: operation failed");
    }

    #[test]
    fn open_file_dialog_is_mentioned_only_while_open() {
        let (mut app, ctx) = app();
        app.start_job(JobKind::Dialog, "Choosing a file...", || {
            std::thread::sleep(Duration::from_millis(100));
            JobResult::OpenPicked(None)
        });
        let before = app.status_message.clone();
        app.perform(Action::Paste, &ctx);
        assert_eq!(
            app.job.as_ref().unwrap().label,
            "Close the file dialog first"
        );
        settle(&mut app, &ctx);
        assert_eq!(app.status_message, before);
    }

    #[test]
    fn actions_wait_for_a_running_job() {
        let (mut app, ctx) = app();
        let slow = |kind| {
            move |app: &mut ImgeApp| {
                app.start_job(kind, "Working...", || {
                    std::thread::sleep(Duration::from_millis(150));
                    JobResult::Resized(Ok(DynamicImage::new_rgb8(4, 2)))
                });
            }
        };
        app.engine
            .load_dynamic_image(DynamicImage::new_rgb8(8, 4), None);
        slow(JobKind::Read)(&mut app);
        app.perform(Action::RotateCw, &ctx);
        assert_eq!(app.engine.dimensions(), (8, 4), "must wait");
        settle(&mut app, &ctx);
        assert_eq!(app.engine.dimensions(), (2, 4));

        // Quitting must not interrupt a write.
        slow(JobKind::Write)(&mut app);
        app.perform(Action::Quit, &ctx);
        assert_eq!(app.queue, [Action::Quit]);
        app.queue.clear();
        settle(&mut app, &ctx);
    }

    #[test]
    fn a_file_changed_by_another_program_is_not_replaced_silently() {
        let dir = TempDir::new("changed");
        let a = dir.image("a.png", 10);
        let (mut app, ctx) = app();
        app.load_file(&a);
        settle(&mut app, &ctx);
        act(&mut app, &ctx, Action::FlipH);
        dir.image("a.png", 300);
        let theirs = std::fs::read(&a).unwrap();

        act(&mut app, &ctx, Action::Save);
        assert!(app.save_question.is_open());
        press(&mut app, &ctx, egui::Key::Escape);
        assert_eq!(std::fs::read(&a).unwrap(), theirs);

        app.save_unless_frames_drop(a.clone()); // "Overwrite Anyway"
        settle(&mut app, &ctx);
        assert_eq!(image::image_dimensions(&a).unwrap(), (10, 10));

        // Our own save is no change by another program.
        act(&mut app, &ctx, Action::FlipH);
        act(&mut app, &ctx, Action::Save);
        assert!(!app.modal_open());
        assert!(!app.engine.is_modified);
    }

    #[test]
    fn further_pictures_are_mentioned_before_a_lossless_transform() {
        let dir = TempDir::new("pictures");
        let a = dir.image("a.jpg", 43);
        let (mut app, ctx) = app();
        app.load_file(&a);
        settle(&mut app, &ctx);
        let config = LosslessJpegConfig {
            op: JpegLosslessOp::Hflip,
            create_backup: true,
            edges: EdgePolicy::Refuse,
            drop_extra_pictures: false,
            reset_exif_orientation: true,
            destination_path: None,
        };
        app.finish_job(JobResult::ExtraPictures(config));
        assert!(app.lossless_modal.is_open);
        press(&mut app, &ctx, egui::Key::Enter);
        // The edges are the next question, which must not forget the first answer.
        assert!(app.lossless_modal.is_open && app.lossless_modal.trim_partial_mcu);
        press(&mut app, &ctx, egui::Key::Enter);
        assert!(!app.modal_open(), "{}", app.status_message);
        assert!(dir.0.join("a.jpg.bak").exists());
    }

    #[test]
    fn the_chosen_theme_is_applied() {
        let (mut app, ctx) = app();
        for theme in [egui::Theme::Light, egui::Theme::Dark] {
            app.settings.theme = theme.into();
            app.apply_theme(&ctx);
            assert_eq!(ctx.theme(), theme);
        }
    }

    #[test]
    fn the_window_size_is_noted_but_not_the_maximized_one() {
        let (mut app, ctx) = app();
        let mut show = |size: [f32; 2], maximized, fullscreen| {
            let mut input = egui::RawInput::default();
            let v = input.viewports.entry(egui::ViewportId::ROOT).or_default();
            v.inner_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size.into()));
            v.maximized = Some(maximized);
            v.fullscreen = Some(fullscreen);
            let mut output = ctx.run_ui(input, |ui| app.note_window(&ui.ctx().clone()));
            output.textures_delta.clear();
            app.window
        };
        let size = [800.0, 600.0];
        let normal = Window {
            size,
            maximized: false,
        };
        assert_eq!(show(size, false, false), normal);
        assert_eq!(show([1920.0, 1080.0], false, true), normal);
        let maximized = Window {
            size,
            maximized: true,
        };
        assert_eq!(show([1920.0, 1050.0], true, false), maximized);
    }
}
