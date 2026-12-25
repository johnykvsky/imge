use crate::actions::Action;
use crate::image_engine::{
    EdgePolicy, JpegLosslessOp, JpegOptions, LosslessJpegConfig, ResizeFilter, check_resize,
};
use eframe::egui;
use std::path::{Path, PathBuf};

/// Readable on the light and on the dark theme.
fn warning(ui: &mut egui::Ui, text: impl Into<String>) {
    let color = ui.visuals().warn_fg_color;
    ui.colored_label(color, text.into());
}

fn display_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// Whether Enter was pressed for the default button of a dialog. While another button
/// has the keyboard focus, Enter belongs to that one, and egui reports it as a click.
fn default_pressed(ctx: &egui::Context) -> bool {
    if !ctx.input(|i| i.key_pressed(egui::Key::Enter)) {
        return false;
    }
    // Number fields accept clicks too, but Enter there still confirms the dialog.
    let button_focused = !ctx.text_edit_focused()
        && ctx
            .memory(|m| m.focused())
            .and_then(|id| ctx.read_response(id))
            .is_some_and(|response| response.sense.senses_click());
    !button_focused
}

/// Whether Escape was pressed for the dialog. An open dropdown or color picker takes it
/// first, and egui closes that one.
fn cancel_pressed(ctx: &egui::Context) -> bool {
    ctx.input(|i| i.key_pressed(egui::Key::Escape)) && !egui::Popup::is_any_open(ctx)
}

/// Where the button is remembered that a dialog focused by itself when it opened.
fn auto_focus_id() -> egui::Id {
    egui::Id::unique("dialog_auto_focus")
}

/// Whether the focus is still where the dialog put it, not moved there by the user.
fn is_auto_focused(ctx: &egui::Context, id: egui::Id) -> bool {
    ctx.data(|d| d.get_temp::<egui::Id>(auto_focus_id())) == Some(id)
}

/// Gives a dialog that has just opened its initial focus. A new window is laid out
/// invisibly first, and cannot take the focus until it is shown.
fn focus_default(ui: &egui::Ui, button: &egui::Response, pending: &mut bool) {
    if ui.is_enabled() && std::mem::take(pending) {
        button.request_focus();
        ui.data_mut(|d| d.insert_temp(auto_focus_id(), button.id));
    }
}

/// Like `focus_default`, for the number field that is added next. Asking before the field
/// is drawn makes it select its text, so that typing replaces the number.
fn focus_next_field(ui: &egui::Ui, pending: &mut bool) {
    if ui.is_enabled() && std::mem::take(pending) {
        let id = ui.next_auto_id();
        ui.memory_mut(|m| m.request_focus(id));
    }
}

/// Space shows the next image, but also presses the focused button. Pressing it again just
/// as a dialog opens must not confirm that dialog, so it only works on buttons that the
/// user has moved to. Call this before showing a dialog.
pub fn ignore_stray_space(ctx: &egui::Context) {
    match ctx.memory(|m| m.focused()) {
        Some(id) if is_auto_focused(ctx, id) => {
            ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Space));
        }
        _ => ctx.data_mut(|d| d.remove::<egui::Id>(auto_focus_id())),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ResizeMode {
    Pixels,
    Percentage,
}

pub struct ResizeModal {
    pub is_open: bool,
    pub mode: ResizeMode,
    pub width: u32,
    pub height: u32,
    pub percentage: f64,
    pub lock_aspect: bool,
    pub orig_width: u32,
    pub orig_height: u32,
    pub filter: ResizeFilter,
    pub should_apply: Option<(u32, u32, ResizeFilter)>,
    /// The dialog has just opened and wants the keyboard focus.
    focus_pending: bool,
}

impl Default for ResizeModal {
    fn default() -> Self {
        Self {
            is_open: false,
            mode: ResizeMode::Pixels,
            width: 100,
            height: 100,
            percentage: 100.0,
            lock_aspect: true,
            orig_width: 100,
            orig_height: 100,
            filter: ResizeFilter::Lanczos3,
            should_apply: None,
            focus_pending: false,
        }
    }
}

impl ResizeModal {
    pub fn open(&mut self, orig_w: u32, orig_h: u32) {
        self.is_open = true;
        self.orig_width = orig_w;
        self.orig_height = orig_h;
        self.width = orig_w;
        self.height = orig_h;
        self.percentage = 100.0;
        self.lock_aspect = true;
        self.mode = ResizeMode::Pixels;
        self.focus_pending = true;
        self.should_apply = None;
    }

    fn check_size(&self) -> Result<(), String> {
        let original = u64::from(self.orig_width) * u64::from(self.orig_height);
        check_resize(self.width, self.height, original)
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        if !self.is_open {
            return;
        }

        let mut is_open = self.is_open;
        let mut close_requested = false;

        // Escape cancels, Enter confirms
        if cancel_pressed(ctx) {
            close_requested = true;
        } else if default_pressed(ctx) && self.check_size().is_ok() {
            self.should_apply = Some((self.width, self.height, self.filter));
            close_requested = true;
        }

        egui::Window::new("Resize Image")
            .open(&mut is_open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.mode, ResizeMode::Pixels, "Pixels");
                    ui.selectable_value(&mut self.mode, ResizeMode::Percentage, "Percentage");
                });

                ui.separator();
                ui.label(format!(
                    "Original: {} × {} px",
                    self.orig_width, self.orig_height
                ));

                let ratio = if self.orig_height > 0 {
                    self.orig_width as f64 / self.orig_height as f64
                } else {
                    1.0
                };

                match self.mode {
                    ResizeMode::Pixels => {
                        let mut w = self.width;
                        let mut h = self.height;

                        ui.horizontal(|ui| {
                            ui.label("Width:");
                            focus_next_field(ui, &mut self.focus_pending);
                            if ui
                                .add(egui::DragValue::new(&mut w).range(1..=100000).suffix(" px"))
                                .changed()
                            {
                                self.width = w;
                                if self.lock_aspect && self.orig_width > 0 {
                                    self.height = (w as f64 / ratio).round().max(1.0) as u32;
                                    self.percentage = (w as f64 / self.orig_width as f64) * 100.0;
                                }
                            }
                        });

                        ui.horizontal(|ui| {
                            ui.label("Height:");
                            if ui
                                .add(egui::DragValue::new(&mut h).range(1..=100000).suffix(" px"))
                                .changed()
                            {
                                self.height = h;
                                if self.lock_aspect && self.orig_height > 0 {
                                    self.width = (h as f64 * ratio).round().max(1.0) as u32;
                                    self.percentage = (h as f64 / self.orig_height as f64) * 100.0;
                                }
                            }
                        });
                    }
                    ResizeMode::Percentage => {
                        let mut p = self.percentage;
                        ui.horizontal(|ui| {
                            ui.label("Scale:");
                            if ui
                                .add(
                                    egui::DragValue::new(&mut p)
                                        .range(1.0..=1000.0)
                                        .speed(1.0)
                                        .suffix(" %"),
                                )
                                .changed()
                            {
                                self.percentage = p;
                                let factor = p / 100.0;
                                self.width =
                                    (self.orig_width as f64 * factor).round().max(1.0) as u32;
                                self.height =
                                    (self.orig_height as f64 * factor).round().max(1.0) as u32;
                            }
                        });
                    }
                }

                ui.checkbox(&mut self.lock_aspect, "Maintain aspect ratio");

                ui.horizontal(|ui| {
                    ui.label("Presets:");
                    for pct in [25, 50, 75, 150, 200] {
                        if ui.button(format!("{pct}%")).clicked() {
                            self.percentage = pct as f64;
                            let factor = pct as f64 / 100.0;
                            self.width = (self.orig_width as f64 * factor).round().max(1.0) as u32;
                            self.height =
                                (self.orig_height as f64 * factor).round().max(1.0) as u32;
                        }
                    }
                });

                ui.separator();
                ui.horizontal(|ui| {
                    ui.label("Filter:");
                    egui::ComboBox::from_id_salt("resample_filter")
                        .selected_text(match self.filter {
                            ResizeFilter::Lanczos3 => "Lanczos3 (High Quality)",
                            ResizeFilter::CatmullRom => "Catmull-Rom (Smooth)",
                            ResizeFilter::Triangle => "Triangle (Bilinear)",
                            ResizeFilter::Nearest => "Nearest Neighbor (Pixel Art)",
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut self.filter,
                                ResizeFilter::Lanczos3,
                                "Lanczos3 (High Quality)",
                            );
                            ui.selectable_value(
                                &mut self.filter,
                                ResizeFilter::CatmullRom,
                                "Catmull-Rom (Smooth)",
                            );
                            ui.selectable_value(
                                &mut self.filter,
                                ResizeFilter::Triangle,
                                "Triangle (Bilinear)",
                            );
                            ui.selectable_value(
                                &mut self.filter,
                                ResizeFilter::Nearest,
                                "Nearest Neighbor (Pixel Art)",
                            );
                        });
                });

                ui.add_space(8.0);
                let size = self.check_size();
                match &size {
                    Ok(()) => {
                        let bytes = f64::from(self.width) * f64::from(self.height) * 4.0;
                        ui.label(format!(
                            "New size: {} × {} px, about {:.1} MB in memory",
                            self.width,
                            self.height,
                            bytes / (1024.0 * 1024.0)
                        ));
                    }
                    Err(e) => {
                        warning(ui, e);
                    }
                }

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(size.is_ok(), egui::Button::new("OK (Enter)"))
                        .clicked()
                    {
                        self.should_apply = Some((self.width, self.height, self.filter));
                        close_requested = true;
                    }
                    if ui.button("Cancel (Esc)").clicked() {
                        close_requested = true;
                    }
                });
            });

        if !is_open || close_requested {
            self.is_open = false;
        }
    }
}

#[derive(Default)]
pub struct QualityModal {
    pub is_open: bool,
    pub options: JpegOptions,
    pub path: PathBuf,
    /// Offer a background color, since JPEG cannot store transparency.
    pub has_transparency: bool,
    pub should_apply: Option<(PathBuf, JpegOptions)>,
    /// The dialog has just opened and wants the keyboard focus.
    focus_pending: bool,
}

impl QualityModal {
    pub fn open(&mut self, path: PathBuf, quality: u8, has_transparency: bool) {
        self.path = path;
        self.options = JpegOptions {
            quality,
            ..Default::default()
        };
        self.has_transparency = has_transparency;
        self.focus_pending = true;
        self.is_open = true;
        self.should_apply = None;
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        if !self.is_open {
            return;
        }

        let mut is_open = self.is_open;

        // Escape cancels, Enter saves
        let mut cancel = cancel_pressed(ctx);
        let mut save = !cancel && default_pressed(ctx);

        egui::Window::new("Export Options")
            .open(&mut is_open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.label(format!("Saving {}", display_name(&self.path)));
                ui.add_space(4.0);
                ui.label("Select JPEG compression quality:");
                ui.horizontal(|ui| {
                    let quality = &mut self.options.quality;
                    ui.add(egui::Slider::new(quality, 1..=100).show_value(false));
                    focus_next_field(ui, &mut self.focus_pending);
                    ui.add(
                        egui::DragValue::new(quality)
                            .range(1..=100)
                            .speed(1.0)
                            .suffix("%"),
                    );
                });
                ui.label("Higher quality produces larger file sizes.");

                if self.has_transparency {
                    ui.add_space(8.0);
                    ui.label("JPEG cannot store transparency. Fill it with:");
                    ui.horizontal(|ui| {
                        ui.color_edit_button_srgb(&mut self.options.background);
                        if ui.button("White").clicked() {
                            self.options.background = [255; 3];
                        }
                        if ui.button("Black").clicked() {
                            self.options.background = [0; 3];
                        }
                    });
                }

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    save |= ui.button("Save (Enter)").clicked();
                    cancel |= ui.button("Cancel (Esc)").clicked();
                });
            });

        if save {
            self.should_apply = Some((self.path.clone(), self.options));
        }
        self.is_open = is_open && !save && !cancel;
    }
}

/// A question about a file that is about to be written.
pub enum SaveQuestion {
    /// The file exists, and the save dialog has not asked about it.
    Overwrite(PathBuf),
    /// Another program changed the file since it was opened.
    ChangedOnDisk(PathBuf),
    /// The file has frames or pages that imge would not write back.
    DropFrames(PathBuf),
}

pub enum SaveAnswer {
    Yes(SaveQuestion),
    SaveAs,
    Cancel,
}

#[derive(Default)]
pub struct SaveQuestionModal {
    question: Option<SaveQuestion>,
    /// The dialog has just opened and wants the keyboard focus.
    focus_pending: bool,
}

impl SaveQuestionModal {
    pub fn open(&mut self, question: SaveQuestion) {
        self.question = Some(question);
        self.focus_pending = true;
    }

    pub fn is_open(&self) -> bool {
        self.question.is_some()
    }

    pub fn close(&mut self) {
        self.question = None;
    }

    pub fn show(&mut self, ctx: &egui::Context) -> Option<SaveAnswer> {
        let (title, text, yes) = match self.question.as_ref()? {
            SaveQuestion::Overwrite(path) => (
                "Replace File?",
                format!("{} already exists. Replace it?", display_name(path)),
                "Replace",
            ),
            SaveQuestion::ChangedOnDisk(path) => (
                "File Changed on Disk",
                format!(
                    "Another program changed {} after it was opened here.\n\
                     Saving over it deletes those changes.",
                    display_name(path)
                ),
                "Overwrite Anyway",
            ),
            SaveQuestion::DropFrames(path) => (
                "More Than One Image",
                format!(
                    "{} contains more than the one image shown here (animation frames, \
                     pages, icon sizes, or the video of a motion photo).\nSaving over it keeps only this image and \
                     deletes the others.",
                    display_name(path)
                ),
                "Overwrite Anyway",
            ),
        };

        // Escape cancels. Enter picks the choice that loses nothing.
        let mut cancel = cancel_pressed(ctx);
        let mut save_as = !cancel && default_pressed(ctx);
        let mut confirmed = false;
        let mut is_open = true;

        egui::Window::new(title)
            .open(&mut is_open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.label(text);
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let default = ui.button("Save As... (Enter)");
                    focus_default(ui, &default, &mut self.focus_pending);
                    save_as |= default.clicked();
                    confirmed |= ui.button(yes).clicked();
                    cancel |= ui.button("Cancel (Esc)").clicked();
                });
            });

        if confirmed {
            self.question.take().map(SaveAnswer::Yes)
        } else if save_as {
            self.question = None;
            Some(SaveAnswer::SaveAs)
        } else if cancel || !is_open {
            self.question = None;
            Some(SaveAnswer::Cancel)
        } else {
            None
        }
    }
}

/// Asks before an action throws away unsaved changes.
#[derive(Default)]
pub struct DiscardModal {
    pending: Option<Action>,
    /// The dialog has just opened and wants the keyboard focus.
    focus_pending: bool,
}

/// What to do with unsaved changes before running the pending action.
pub enum DiscardAnswer {
    SaveFirst(Action),
    Discard(Action),
}

impl DiscardModal {
    pub fn open(&mut self, action: Action) {
        self.pending = Some(action);
        self.focus_pending = true;
    }

    pub fn is_open(&self) -> bool {
        self.pending.is_some()
    }

    /// Returns the pending action once the user has decided. Cancelling drops it.
    pub fn show(&mut self, ctx: &egui::Context) -> Option<DiscardAnswer> {
        self.pending.as_ref()?;

        // Escape cancels, Enter saves
        let mut cancel = cancel_pressed(ctx);
        let mut save = !cancel && default_pressed(ctx);
        let mut discard = false;
        let mut is_open = true;

        egui::Window::new("Unsaved Changes")
            .open(&mut is_open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.label("The current image has unsaved changes.");
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let default = ui.button("Save (Enter)");
                    focus_default(ui, &default, &mut self.focus_pending);
                    if is_auto_focused(ctx, default.id) {
                        // The arrows browse images. Holding one down while this opens must
                        // not move the focus on to Discard.
                        let filter = egui::EventFilter {
                            horizontal_arrows: true,
                            ..Default::default()
                        };
                        ui.memory_mut(|m| m.set_focus_lock_filter(default.id, filter));
                    }
                    save |= default.clicked();
                    discard |= ui.button("Discard").clicked();
                    cancel |= ui.button("Cancel (Esc)").clicked();
                });
            });

        if discard {
            return self.pending.take().map(DiscardAnswer::Discard);
        }
        if save {
            return self.pending.take().map(DiscardAnswer::SaveFirst);
        }
        if cancel || !is_open {
            self.pending = None;
        }
        None
    }
}

#[derive(Default)]
pub struct ImageInfoModal {
    pub is_open: bool,
    pub metadata: Option<crate::image_engine::ImageMetadata>,
    /// How far the EXIF list is scrolled down.
    #[cfg(test)]
    pub exif_scroll: f32,
    /// The dialog has just opened and wants the keyboard focus.
    focus_pending: bool,
}

impl ImageInfoModal {
    pub fn open(&mut self, meta: Option<crate::image_engine::ImageMetadata>) {
        self.metadata = meta;
        self.focus_pending = true;
        self.is_open = true;
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        if !self.is_open {
            return;
        }

        let mut is_open = self.is_open;
        let mut close_requested = false;

        if cancel_pressed(ctx) || default_pressed(ctx) {
            close_requested = true;
        }

        egui::Window::new("Image Information")
            .open(&mut is_open)
            .collapsible(false)
            .resizable(true)
            .default_width(460.0)
            .default_height(380.0)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                if let Some(ref meta) = self.metadata {
                    ui.strong("General Properties");
                    egui::Grid::new("general_info_grid")
                        .striped(true)
                        .num_columns(2)
                        .spacing([20.0, 6.0])
                        .show(ui, |ui| {
                            ui.label("File Name:");
                            ui.label(&meta.file_name);
                            ui.end_row();

                            if let Some(ref path) = meta.file_path {
                                ui.label("File Path:");
                                ui.label(path);
                                ui.end_row();
                            }

                            if let Some(bytes) = meta.file_size_bytes {
                                ui.label("File Size on Disk:");
                                let size_str = if bytes < 1024 {
                                    format!("{bytes} B")
                                } else if bytes < 1024 * 1024 {
                                    format!("{:.1} KB ({bytes} bytes)", bytes as f64 / 1024.0)
                                } else {
                                    format!(
                                        "{:.2} MB ({bytes} bytes)",
                                        bytes as f64 / (1024.0 * 1024.0)
                                    )
                                };
                                ui.label(size_str);
                                ui.end_row();
                            }

                            ui.label("Dimensions:");
                            ui.label(format!("{} × {} pixels", meta.width, meta.height));
                            ui.end_row();

                            ui.label("Aspect Ratio:");
                            ui.label(&meta.aspect_ratio_str);
                            ui.end_row();

                            ui.label("Color Type:");
                            ui.label(&meta.color_type);
                            ui.end_row();

                            ui.label("Memory Footprint:");
                            let mem_mb = meta.memory_footprint_bytes as f64 / (1024.0 * 1024.0);
                            ui.label(format!("{mem_mb:.2} MB uncompressed"));
                            ui.end_row();
                        });

                    ui.add_space(8.0);
                    ui.separator();
                    ui.strong(format!("EXIF Metadata ({})", meta.exif_tags.len()));

                    if meta.exif_tags.is_empty() {
                        ui.label("No EXIF metadata found in this image.");
                    } else {
                        let _list = egui::ScrollArea::vertical()
                            .max_height(160.0)
                            .show(ui, |ui| {
                                let scroll = ui.input(|i| {
                                    let presses = |key| i.num_presses(key) as f32;
                                    40.0 * (presses(egui::Key::ArrowUp)
                                        - presses(egui::Key::ArrowDown))
                                        + 140.0
                                            * (presses(egui::Key::PageUp)
                                                - presses(egui::Key::PageDown))
                                });
                                if scroll != 0.0 {
                                    ui.scroll_with_delta(egui::vec2(0.0, scroll));
                                }
                                egui::Grid::new("exif_info_grid")
                                    .striped(true)
                                    .num_columns(2)
                                    .spacing([15.0, 4.0])
                                    .show(ui, |ui| {
                                        for (tag, val) in &meta.exif_tags {
                                            ui.label(tag);
                                            ui.label(val);
                                            ui.end_row();
                                        }
                                    });
                            });
                        #[cfg(test)]
                        {
                            self.exif_scroll = _list.state.clamped_offset().y;
                        }
                    }
                } else {
                    ui.label("No image loaded.");
                }

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    let default = ui.button("OK (Enter)");
                    focus_default(ui, &default, &mut self.focus_pending);
                    // Up and down scroll the EXIF list instead of moving the focus.
                    let filter = egui::EventFilter {
                        vertical_arrows: true,
                        ..Default::default()
                    };
                    ui.memory_mut(|m| m.set_focus_lock_filter(default.id, filter));
                    if default.clicked() {
                        close_requested = true;
                    }
                });
            });

        if !is_open || close_requested {
            self.is_open = false;
        }
    }
}

pub struct LosslessJpegModal {
    pub is_open: bool,
    pub is_jpeg: bool,
    pub is_modified: bool,
    pub file_path: Option<PathBuf>,
    pub op: JpegLosslessOp,
    pub create_backup: bool,
    pub trim_partial_mcu: bool,
    pub reset_exif_orientation: bool,
    pub save_to_new_file: bool,
    pub custom_output_path: Option<PathBuf>,
    output_exists: bool,
    /// The last attempt found edges that cannot be transformed losslessly.
    edge_warning: bool,
    /// The last attempt found further pictures that would not match any more.
    pictures_warning: bool,
    /// Set when the user wants to choose an output file.
    pub pick_output: bool,
    pub should_apply: Option<LosslessJpegConfig>,
    /// The dialog has just opened and wants the keyboard focus.
    focus_pending: bool,
}

impl Default for LosslessJpegModal {
    fn default() -> Self {
        Self {
            is_open: false,
            is_jpeg: false,
            is_modified: false,
            file_path: None,
            op: JpegLosslessOp::Rot90,
            create_backup: false,
            trim_partial_mcu: false,
            reset_exif_orientation: true,
            save_to_new_file: false,
            custom_output_path: None,
            output_exists: false,
            edge_warning: false,
            pictures_warning: false,
            pick_output: false,
            should_apply: None,
            focus_pending: false,
        }
    }
}

impl LosslessJpegModal {
    pub fn open(&mut self, is_jpeg: bool, is_modified: bool, file_path: Option<PathBuf>) {
        self.is_open = true;
        self.is_jpeg = is_jpeg;
        self.is_modified = is_modified;
        self.file_path = file_path;
        self.should_apply = None;
        self.pick_output = false;
        self.focus_pending = true;
        self.edge_warning = false;
        self.pictures_warning = false;
        self.trim_partial_mcu = false;
        // The previous copy belongs to another image; reusing it would replace it.
        self.save_to_new_file = false;
        self.set_output(None);
    }

    pub fn set_output(&mut self, path: Option<PathBuf>) {
        self.output_exists = path.as_deref().is_some_and(Path::exists);
        self.custom_output_path = path;
    }

    /// Shows the dialog again with the refused settings, suggesting to trim.
    pub fn open_with_edge_warning(&mut self, config: &LosslessJpegConfig, file: Option<PathBuf>) {
        self.reopen(config, file);
        self.edge_warning = true;
        self.trim_partial_mcu = true;
    }

    /// Shows the dialog again, warning that further pictures will be left out.
    pub fn open_with_pictures_warning(
        &mut self,
        config: &LosslessJpegConfig,
        file: Option<PathBuf>,
    ) {
        self.reopen(config, file);
        self.pictures_warning = true;
    }

    fn reopen(&mut self, config: &LosslessJpegConfig, file: Option<PathBuf>) {
        self.open(true, false, file);
        self.op = config.op;
        self.create_backup = config.create_backup;
        self.reset_exif_orientation = config.reset_exif_orientation;
        self.save_to_new_file = config.destination_path.is_some();
        self.set_output(config.destination_path.clone());
        // Answers given earlier stay.
        self.pictures_warning = config.drop_extra_pictures;
        self.edge_warning = config.edges == EdgePolicy::Keep;
        self.trim_partial_mcu = config.edges == EdgePolicy::Trim;
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        if !self.is_open {
            return;
        }

        let mut is_open = self.is_open;
        let mut close_requested = false;

        if cancel_pressed(ctx) {
            close_requested = true;
        }
        let confirm = !close_requested && default_pressed(ctx);

        egui::Window::new("JPG Lossless Operations (Shift+J)")
            .open(&mut is_open)
            .collapsible(false)
            .resizable(false)
            .default_width(420.0)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                if !self.is_jpeg {
                    warning(ui, "JPG Lossless operations can only be performed on JPEG files.",
                    );
                    ui.add_space(6.0);
                    ui.label("Save current image as JPEG to enable lossless DCT transformations.");
                    ui.add_space(12.0);
                    let default = ui.button("Close (Enter)");
                    focus_default(ui, &default, &mut self.focus_pending);
                    if default.clicked() || confirm {
                        close_requested = true;
                    }
                    return;
                }

                if self.is_modified {
                    warning(ui, "⚠️ The current image has unsaved edits, which will be lost.\nA lossless transform works on the file on disk.",
                    );
                    ui.add_space(6.0);
                }

                if self.edge_warning {
                    warning(ui, "The size of this image is not a multiple of its JPEG block size, so a strip\nof up to 15 pixels at the edge cannot be moved losslessly.\nTrim it, or it will stay in the wrong place. Nothing has been changed yet.",
                    );
                    ui.add_space(6.0);
                }

                if self.pictures_warning {
                    warning(ui, "This file holds further pictures, such as an HDR brightness map, that cannot\nbe transformed with the main one. They will be left out of the result.\nNothing has been changed yet.");
                    ui.add_space(6.0);
                }

                ui.strong("Transformation:");
                ui.horizontal_wrapped(|ui| {
                    ui.selectable_value(&mut self.op, JpegLosslessOp::Rot90, "⟳ Rotate 90° CW");
                    ui.selectable_value(&mut self.op, JpegLosslessOp::Rot270, "⟲ Rotate 90° CCW");
                    ui.selectable_value(&mut self.op, JpegLosslessOp::Rot180, "↷ Rotate 180°");
                });
                ui.horizontal_wrapped(|ui| {
                    ui.selectable_value(&mut self.op, JpegLosslessOp::Hflip, "⇄ Flip Horizontal");
                    ui.selectable_value(&mut self.op, JpegLosslessOp::Vflip, "⇅ Flip Vertical");
                    ui.selectable_value(&mut self.op, JpegLosslessOp::Transpose, "⤢ Transpose");
                    ui.selectable_value(&mut self.op, JpegLosslessOp::Transverse, "⤡ Transverse");
                });

                ui.add_space(10.0);
                ui.separator();
                ui.strong("Options:");
                ui.checkbox(
                    &mut self.reset_exif_orientation,
                    "Reset EXIF orientation tag to 1 (Normal)",
                );
                ui.checkbox(
                    &mut self.create_backup,
                    "Create backup copy of original file (.bak)",
                );
                ui.checkbox(
                    &mut self.trim_partial_mcu,
                    "Trim edge pixels that cannot be moved losslessly (up to 15 px)",
                );

                ui.add_space(10.0);
                ui.separator();
                ui.strong("Destination:");
                ui.radio_value(&mut self.save_to_new_file, false, "Overwrite original file");
                ui.horizontal(|ui| {
                    ui.radio_value(&mut self.save_to_new_file, true, "Save transformed copy as:");
                    if self.save_to_new_file {
                        let path_display = self
                            .custom_output_path
                            .as_deref()
                            .map_or("Select path...".to_string(), display_name);
                        if ui.button(format!("📁 {path_display}")).clicked() {
                            self.pick_output = true;
                            // This dialog is hidden while the file is chosen.
                            self.focus_pending = true;
                        }
                    }
                });
                if self.save_to_new_file && self.output_exists {
                    warning(ui, "This file exists and will be replaced.");
                }

                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    let can_apply = !self.save_to_new_file || self.custom_output_path.is_some();
                    let default = ui.add_enabled(
                        can_apply,
                        egui::Button::new("✔ Apply Lossless Transform (Enter)"),
                    );
                    focus_default(ui, &default, &mut self.focus_pending);
                    if default.clicked() || (can_apply && confirm)
                    {
                        self.should_apply = Some(LosslessJpegConfig {
                            op: self.op,
                            create_backup: self.create_backup,
                            edges: if self.trim_partial_mcu {
                                EdgePolicy::Trim
                            } else if self.edge_warning {
                                EdgePolicy::Keep
                            } else {
                                EdgePolicy::Refuse
                            },
                            drop_extra_pictures: self.pictures_warning,
                            reset_exif_orientation: self.reset_exif_orientation,
                            destination_path: if self.save_to_new_file {
                                self.custom_output_path.clone()
                            } else {
                                None
                            },
                        });
                        close_requested = true;
                    }

                    if ui.button("Cancel (Esc)").clicked() {
                        close_requested = true;
                    }
                });
            });

        if !is_open || close_requested {
            self.is_open = false;
        }
    }
}
