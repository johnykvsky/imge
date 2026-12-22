use crate::actions::Action;
use crate::image_engine::{
    EdgePolicy, JpegLosslessOp, JpegOptions, LosslessJpegConfig, ResizeFilter, check_resize,
};
use eframe::egui;
use std::path::{Path, PathBuf};

const WARNING: egui::Color32 = egui::Color32::from_rgb(255, 180, 80);

fn display_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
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
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            close_requested = true;
        } else if ctx.input(|i| i.key_pressed(egui::Key::Enter)) && self.check_size().is_ok() {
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
                        ui.colored_label(WARNING, e);
                    }
                }

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(size.is_ok(), egui::Button::new("OK"))
                        .clicked()
                    {
                        self.should_apply = Some((self.width, self.height, self.filter));
                        close_requested = true;
                    }
                    if ui.button("Cancel").clicked() {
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
}

impl QualityModal {
    pub fn open(&mut self, path: PathBuf, quality: u8, has_transparency: bool) {
        self.path = path;
        self.options = JpegOptions {
            quality,
            ..Default::default()
        };
        self.has_transparency = has_transparency;
        self.is_open = true;
        self.should_apply = None;
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        if !self.is_open {
            return;
        }

        let mut is_open = self.is_open;

        // Escape cancels, Enter saves
        let mut cancel = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let mut save = !cancel && ctx.input(|i| i.key_pressed(egui::Key::Enter));

        egui::Window::new("Export Options")
            .open(&mut is_open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.label(format!("Saving {}", display_name(&self.path)));
                ui.add_space(4.0);
                ui.label("Select JPEG compression quality:");
                ui.add(egui::Slider::new(&mut self.options.quality, 1..=100).suffix("%"));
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
                    save |= ui.button("Save").clicked();
                    cancel |= ui.button("Cancel").clicked();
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
}

impl SaveQuestionModal {
    pub fn open(&mut self, question: SaveQuestion) {
        self.question = Some(question);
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
            SaveQuestion::DropFrames(path) => (
                "Animation or Multiple Pages",
                format!(
                    "{} contains more than the one image shown here (animation frames, \
                     pages or icon sizes).\nSaving over it keeps only this image and \
                     deletes the others.",
                    display_name(path)
                ),
                "Overwrite Anyway",
            ),
        };

        // Escape cancels. Enter picks the choice that loses nothing.
        let mut cancel = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let mut save_as = !cancel && ctx.input(|i| i.key_pressed(egui::Key::Enter));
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
                    save_as |= ui.button("Save As... (Enter)").clicked();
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
}

/// What to do with unsaved changes before running the pending action.
pub enum DiscardAnswer {
    SaveFirst(Action),
    Discard(Action),
}

impl DiscardModal {
    pub fn open(&mut self, action: Action) {
        self.pending = Some(action);
    }

    pub fn is_open(&self) -> bool {
        self.pending.is_some()
    }

    /// Returns the pending action once the user has decided. Cancelling drops it.
    pub fn show(&mut self, ctx: &egui::Context) -> Option<DiscardAnswer> {
        self.pending.as_ref()?;

        // Escape cancels, Enter saves
        let mut cancel = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let mut save = !cancel && ctx.input(|i| i.key_pressed(egui::Key::Enter));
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
                    save |= ui.button("Save (Enter)").clicked();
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
}

impl ImageInfoModal {
    pub fn open(&mut self, meta: Option<crate::image_engine::ImageMetadata>) {
        self.metadata = meta;
        self.is_open = true;
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        if !self.is_open {
            return;
        }

        let mut is_open = self.is_open;
        let mut close_requested = false;

        if ctx.input(|i| i.key_pressed(egui::Key::Escape) || i.key_pressed(egui::Key::Enter)) {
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
                        egui::ScrollArea::vertical()
                            .max_height(160.0)
                            .show(ui, |ui| {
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
                    }
                } else {
                    ui.label("No image loaded.");
                }

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("OK").clicked() {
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
    /// Set when the user wants to choose an output file.
    pub pick_output: bool,
    pub should_apply: Option<LosslessJpegConfig>,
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
            pick_output: false,
            should_apply: None,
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
        self.edge_warning = false;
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
        self.open(true, false, file);
        self.op = config.op;
        self.create_backup = config.create_backup;
        self.reset_exif_orientation = config.reset_exif_orientation;
        self.save_to_new_file = config.destination_path.is_some();
        self.set_output(config.destination_path.clone());
        self.edge_warning = true;
        self.trim_partial_mcu = true;
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        if !self.is_open {
            return;
        }

        let mut is_open = self.is_open;
        let mut close_requested = false;

        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            close_requested = true;
        }

        egui::Window::new("JPG Lossless Operations (Shift+J)")
            .open(&mut is_open)
            .collapsible(false)
            .resizable(false)
            .default_width(420.0)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                if !self.is_jpeg {
                    ui.colored_label(
                        egui::Color32::from_rgb(255, 180, 80),
                        "JPG Lossless operations can only be performed on JPEG (.jpg / .jpeg) files.",
                    );
                    ui.add_space(6.0);
                    ui.label("Save current image as JPEG to enable lossless DCT transformations.");
                    ui.add_space(12.0);
                    if ui.button("Close").clicked() {
                        close_requested = true;
                    }
                    return;
                }

                if self.is_modified {
                    ui.colored_label(
                        egui::Color32::from_rgb(255, 200, 80),
                        "⚠️ The current image has unsaved edits, which will be lost.\nA lossless transform works on the file on disk.",
                    );
                    ui.add_space(6.0);
                }

                if self.edge_warning {
                    ui.colored_label(
                        WARNING,
                        "The size of this image is not a multiple of its JPEG block size, so a strip\nof up to 15 pixels at the edge cannot be moved losslessly.\nTrim it, or it will stay in the wrong place. Nothing has been changed yet.",
                    );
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
                        self.pick_output |= ui.button(format!("📁 {path_display}")).clicked();
                    }
                });
                if self.save_to_new_file && self.output_exists {
                    ui.colored_label(WARNING, "This file exists and will be replaced.");
                }

                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    let can_apply = !self.save_to_new_file || self.custom_output_path.is_some();
                    if ui
                        .add_enabled(can_apply, egui::Button::new("✔ Apply Lossless Transform"))
                        .clicked()
                        || (can_apply && ctx.input(|i| i.key_pressed(egui::Key::Enter)))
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
                            reset_exif_orientation: self.reset_exif_orientation,
                            destination_path: if self.save_to_new_file {
                                self.custom_output_path.clone()
                            } else {
                                None
                            },
                        });
                        close_requested = true;
                    }

                    if ui.button("Cancel").clicked() {
                        close_requested = true;
                    }
                });
            });

        if !is_open || close_requested {
            self.is_open = false;
        }
    }
}
