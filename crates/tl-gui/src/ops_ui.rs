//! Built-in Quick Ops GUI modals (`Resize`, interactive `Crop` with aspect presets &
//! rule-of-thirds guides, and `Convert` with YouTube `<= 2 MB` auto-solver) (PRD §4.4–§4.6, §5.3).

use egui::{Color32, Pos2, Rect, Stroke, Vec2, vec2};
use tl_core::domain::AssetId;
use tl_core::ops::{
    ConvertFormat, ConvertRequest, CropRequest, OutputMode, ResampleFilter, ResizePreset,
    ResizeRequest, YOUTUBE_MAX_KB,
};

use crate::state::{StudioCommand, StudioState};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickOpKind {
    Resize,
    Crop,
    Convert,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CropAspectPreset {
    Free,
    Ratio16x9,
    Ratio9x16,
    Ratio4x3,
    Ratio1x1,
}

impl CropAspectPreset {
    pub const ALL: [Self; 5] = [
        Self::Free,
        Self::Ratio16x9,
        Self::Ratio9x16,
        Self::Ratio4x3,
        Self::Ratio1x1,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Free => "Free",
            Self::Ratio16x9 => "16:9",
            Self::Ratio9x16 => "9:16",
            Self::Ratio4x3 => "4:3",
            Self::Ratio1x1 => "1:1",
        }
    }

    pub const fn ratio(self) -> Option<(u32, u32)> {
        match self {
            Self::Free => None,
            Self::Ratio16x9 => Some((16, 9)),
            Self::Ratio9x16 => Some((9, 16)),
            Self::Ratio4x3 => Some((4, 3)),
            Self::Ratio1x1 => Some((1, 1)),
        }
    }

    /// Compute a centered, canvas-clamped crop rectangle `(x, y, width, height)` for this preset.
    pub fn centered_rect(self, canvas_w: u32, canvas_h: u32) -> (u32, u32, u32, u32) {
        if canvas_w == 0 || canvas_h == 0 {
            return (0, 0, 0, 0);
        }
        let Some((rw, rh)) = self.ratio() else {
            return (0, 0, canvas_w, canvas_h);
        };
        let target_ratio = f64::from(rw) / f64::from(rh);
        let canvas_ratio = f64::from(canvas_w) / f64::from(canvas_h);
        let (w, h) = if canvas_ratio >= target_ratio {
            let h = canvas_h;
            let w = ((f64::from(h) * target_ratio).round() as u32).clamp(1, canvas_w);
            (w, h)
        } else {
            let w = canvas_w;
            let h = ((f64::from(w) / target_ratio).round() as u32).clamp(1, canvas_h);
            (w, h)
        };
        let x = (canvas_w.saturating_sub(w)) / 2;
        let y = (canvas_h.saturating_sub(h)) / 2;
        (x, y, w, h)
    }
}

#[derive(Debug, Clone)]
pub struct ResizeDraft {
    pub width: u32,
    pub height: u32,
    pub scale_percent: f32,
    pub use_scale: bool,
    pub keep_aspect: bool,
    pub filter: ResampleFilter,
    pub preset: Option<ResizePreset>,
    pub output_mode: OutputMode,
}

impl ResizeDraft {
    pub fn from_canvas(w: u32, h: u32) -> Self {
        Self {
            width: w.max(1),
            height: h.max(1),
            scale_percent: 100.0,
            use_scale: false,
            keep_aspect: true,
            filter: ResampleFilter::Lanczos3,
            preset: None,
            output_mode: OutputMode::NewStackVariant,
        }
    }

    pub fn apply_preset(&mut self, preset: ResizePreset) {
        let (w, h) = preset.dimensions();
        self.width = w;
        self.height = h;
        self.use_scale = false;
        self.preset = Some(preset);
    }

    pub fn to_request(&self) -> ResizeRequest {
        ResizeRequest {
            width: (!self.use_scale).then_some(self.width),
            height: (!self.use_scale).then_some(self.height),
            scale_percent: self.use_scale.then_some(self.scale_percent),
            preset: self.preset,
            keep_aspect: self.keep_aspect,
            filter: self.filter,
            output_mode: self.output_mode,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CropDraft {
    pub canvas_w: u32,
    pub canvas_h: u32,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub aspect: CropAspectPreset,
    pub show_rule_of_thirds: bool,
    pub output_mode: OutputMode,
}

impl CropDraft {
    pub fn from_canvas(w: u32, h: u32) -> Self {
        Self {
            canvas_w: w.max(1),
            canvas_h: h.max(1),
            x: 0,
            y: 0,
            width: w.max(1),
            height: h.max(1),
            aspect: CropAspectPreset::Free,
            show_rule_of_thirds: true,
            output_mode: OutputMode::NewStackVariant,
        }
    }

    pub fn apply_aspect(&mut self, aspect: CropAspectPreset) {
        self.aspect = aspect;
        let (x, y, w, h) = aspect.centered_rect(self.canvas_w, self.canvas_h);
        self.x = x;
        self.y = y;
        self.width = w;
        self.height = h;
    }

    pub fn to_request(&self) -> CropRequest {
        CropRequest {
            x: self.x,
            y: self.y,
            width: self.width,
            height: self.height,
            output_mode: self.output_mode,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ConvertDraft {
    pub format: ConvertFormat,
    pub quality: u8,
    pub strip_metadata: bool,
    pub fit_under_2mb: bool,
    pub custom_max_kb: Option<u32>,
    pub output_mode: OutputMode,
}

impl Default for ConvertDraft {
    fn default() -> Self {
        Self {
            format: ConvertFormat::Webp,
            quality: 85,
            strip_metadata: true,
            fit_under_2mb: false,
            custom_max_kb: None,
            output_mode: OutputMode::SiblingRendition,
        }
    }
}

impl ConvertDraft {
    pub fn to_request(&self) -> ConvertRequest {
        let max_kb = if let Some(kb) = self.custom_max_kb {
            Some(kb)
        } else if self.fit_under_2mb {
            Some(YOUTUBE_MAX_KB)
        } else {
            None
        };
        ConvertRequest {
            format: self.format,
            quality: self.quality,
            strip_metadata: self.strip_metadata,
            max_kb,
            output_mode: self.output_mode,
        }
    }
}

#[derive(Debug, Clone)]
pub struct QuickOpModal {
    pub asset_id: AssetId,
    pub asset_label: String,
    pub kind: QuickOpKind,
    pub resize: ResizeDraft,
    pub crop: CropDraft,
    pub convert: ConvertDraft,
}

impl QuickOpModal {
    pub fn new(
        asset_id: AssetId,
        asset_label: String,
        kind: QuickOpKind,
        canvas_w: u32,
        canvas_h: u32,
    ) -> Self {
        Self {
            asset_id,
            asset_label,
            kind,
            resize: ResizeDraft::from_canvas(canvas_w, canvas_h),
            crop: CropDraft::from_canvas(canvas_w, canvas_h),
            convert: ConvertDraft::default(),
        }
    }
}

/// Render the active Quick Ops modal (`Resize`, `Crop`, or `Convert`) when open.
pub fn show_quick_op_modal(
    ctx: &egui::Context,
    state: &mut StudioState,
    commands: &mut Vec<StudioCommand>,
) {
    let Some(modal) = state.quick_op_modal.as_mut() else {
        return;
    };

    let title = match modal.kind {
        QuickOpKind::Resize => format!("Resize — {}", modal.asset_label),
        QuickOpKind::Crop => format!("Crop — {}", modal.asset_label),
        QuickOpKind::Convert => format!("Convert — {}", modal.asset_label),
    };

    let mut open = true;
    let mut execute_cmd: Option<StudioCommand> = None;

    egui::Window::new(title)
        .id(egui::Id::unique("tl_quick_op_modal"))
        .open(&mut open)
        .resizable(true)
        .default_width(440.0)
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.selectable_value(&mut modal.kind, QuickOpKind::Resize, "Resize");
                ui.selectable_value(&mut modal.kind, QuickOpKind::Crop, "Crop");
                ui.selectable_value(&mut modal.kind, QuickOpKind::Convert, "Convert");
            });
            ui.separator();

            match modal.kind {
                QuickOpKind::Resize => {
                    ui.label("Creator Presets:");
                    ui.horizontal_wrapped(|ui| {
                        for preset in ResizePreset::ALL {
                            if ui.button(preset.label()).clicked() {
                                modal.resize.apply_preset(preset);
                            }
                        }
                    });
                    ui.checkbox(&mut modal.resize.use_scale, "Scale by percentage");
                    if modal.resize.use_scale {
                        ui.horizontal(|ui| {
                            ui.label("Scale (%):");
                            if ui
                                .add(
                                    egui::DragValue::new(&mut modal.resize.scale_percent)
                                        .range(1.0..=1600.0)
                                        .speed(1.0),
                                )
                                .changed()
                            {
                                modal.resize.preset = None;
                            }
                        });
                    } else {
                        ui.horizontal(|ui| {
                            ui.label("Width:");
                            if ui
                                .add(egui::DragValue::new(&mut modal.resize.width).range(1..=16384))
                                .changed()
                            {
                                modal.resize.preset = None;
                            }
                            ui.label("Height:");
                            if ui
                                .add(
                                    egui::DragValue::new(&mut modal.resize.height).range(1..=16384),
                                )
                                .changed()
                            {
                                modal.resize.preset = None;
                            }
                        });
                        ui.checkbox(&mut modal.resize.keep_aspect, "Lock aspect ratio");
                    }

                    ui.horizontal(|ui| {
                        ui.label("Filter:");
                        ui.selectable_value(
                            &mut modal.resize.filter,
                            ResampleFilter::Lanczos3,
                            "Lanczos3",
                        );
                        ui.selectable_value(
                            &mut modal.resize.filter,
                            ResampleFilter::CatmullRom,
                            "Catmull-Rom",
                        );
                    });

                    output_mode_picker(ui, "resize_out_mode", &mut modal.resize.output_mode);

                    ui.separator();
                    if ui.button("Apply Resize").clicked() {
                        execute_cmd = Some(StudioCommand::ExecuteResizeOp {
                            asset_id: modal.asset_id,
                            request: modal.resize.to_request(),
                        });
                    }
                }
                QuickOpKind::Crop => {
                    ui.label(format!(
                        "Canvas: {}×{} px",
                        modal.crop.canvas_w, modal.crop.canvas_h
                    ));
                    ui.horizontal_wrapped(|ui| {
                        for preset in CropAspectPreset::ALL {
                            if ui
                                .selectable_label(modal.crop.aspect == preset, preset.label())
                                .clicked()
                            {
                                modal.crop.apply_aspect(preset);
                            }
                        }
                    });

                    ui.horizontal(|ui| {
                        ui.label("X:");
                        ui.add(egui::DragValue::new(&mut modal.crop.x));
                        ui.label("Y:");
                        ui.add(egui::DragValue::new(&mut modal.crop.y));
                        ui.label("W:");
                        ui.add(egui::DragValue::new(&mut modal.crop.width));
                        ui.label("H:");
                        ui.add(egui::DragValue::new(&mut modal.crop.height));
                    });

                    ui.checkbox(&mut modal.crop.show_rule_of_thirds, "Rule-of-thirds guides");
                    paint_crop_preview(ui, &modal.crop);

                    output_mode_picker(ui, "crop_out_mode", &mut modal.crop.output_mode);

                    ui.separator();
                    if ui.button("Apply Crop").clicked() {
                        execute_cmd = Some(StudioCommand::ExecuteCropOp {
                            asset_id: modal.asset_id,
                            request: modal.crop.to_request(),
                        });
                    }
                }
                QuickOpKind::Convert => {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Format:");
                        for fmt in ConvertFormat::ALL {
                            ui.selectable_value(
                                &mut modal.convert.format,
                                fmt,
                                fmt.extension().to_ascii_uppercase(),
                            );
                        }
                    });

                    ui.add(egui::Slider::new(&mut modal.convert.quality, 1..=100).text("Quality"));
                    ui.checkbox(&mut modal.convert.strip_metadata, "Strip EXIF/XMP metadata");
                    ui.checkbox(
                        &mut modal.convert.fit_under_2mb,
                        "Fit under 2 MB (YouTube auto-solver)",
                    );

                    output_mode_picker(ui, "convert_out_mode", &mut modal.convert.output_mode);

                    ui.separator();
                    if ui.button("Apply Convert").clicked() {
                        execute_cmd = Some(StudioCommand::ExecuteConvertOp {
                            asset_id: modal.asset_id,
                            request: modal.convert.to_request(),
                        });
                    }
                }
            }
        });

    if let Some(cmd) = execute_cmd {
        commands.push(cmd);
    } else if !open {
        commands.push(StudioCommand::CloseQuickOp);
    }
}

fn output_mode_picker(ui: &mut egui::Ui, id: &str, mode: &mut OutputMode) {
    ui.push_id(id, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label("Output:");
            ui.selectable_value(mode, OutputMode::SiblingRendition, "Sibling Rendition");
            ui.selectable_value(mode, OutputMode::NewStackVariant, "New Stack Variant");
            ui.selectable_value(
                mode,
                OutputMode::Overwrite { use_trash: true },
                "Overwrite (Trash)",
            );
        });
    });
}

/// Paint a scaled visual canvas preview showing the active crop rectangle and
/// rule-of-thirds guide lines.
fn paint_crop_preview(ui: &mut egui::Ui, crop: &CropDraft) {
    let preview_size = vec2(360.0, 200.0);
    let (outer, _resp) = ui.allocate_exact_size(preview_size, egui::Sense::hover());
    let painter = ui.painter_at(outer);
    painter.rect_filled(outer, 4.0, Color32::from_gray(24));

    let cw = crop.canvas_w.max(1) as f32;
    let ch = crop.canvas_h.max(1) as f32;
    let scale = (outer.width() / cw).min(outer.height() / ch);
    let canvas_rect = Rect::from_center_size(outer.center(), Vec2::new(cw * scale, ch * scale));
    painter.rect_filled(canvas_rect, 2.0, Color32::from_rgb(45, 55, 72));

    let rx = (crop.x as f32 / cw).clamp(0.0, 1.0);
    let ry = (crop.y as f32 / ch).clamp(0.0, 1.0);
    let rw = (crop.width as f32 / cw).clamp(0.0, 1.0 - rx);
    let rh = (crop.height as f32 / ch).clamp(0.0, 1.0 - ry);

    let crop_rect = Rect::from_min_size(
        Pos2::new(
            canvas_rect.min.x + rx * canvas_rect.width(),
            canvas_rect.min.y + ry * canvas_rect.height(),
        ),
        Vec2::new(rw * canvas_rect.width(), rh * canvas_rect.height()),
    );

    painter.rect_stroke(
        crop_rect,
        0.0,
        Stroke::new(2.0, Color32::from_rgb(56, 189, 248)),
        egui::StrokeKind::Inside,
    );

    if crop.show_rule_of_thirds && crop_rect.width() > 6.0 && crop_rect.height() > 6.0 {
        let guide_stroke = Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 160));
        for frac in [1.0_f32 / 3.0, 2.0_f32 / 3.0] {
            let x = crop_rect.min.x + crop_rect.width() * frac;
            painter.line_segment(
                [Pos2::new(x, crop_rect.min.y), Pos2::new(x, crop_rect.max.y)],
                guide_stroke,
            );
            let y = crop_rect.min.y + crop_rect.height() * frac;
            painter.line_segment(
                [Pos2::new(crop_rect.min.x, y), Pos2::new(crop_rect.max.x, y)],
                guide_stroke,
            );
        }
    }
}
