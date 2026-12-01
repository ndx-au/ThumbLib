//! Full-Screen Lightbox Viewer: pure-math `LightboxCamera` (cursor-anchored zoom 10%–1600%,
//! crisp pixel grid >400%, MMB / LMB+RMB / `Space`+LMB pan, pan/zoom clamping),
//! quick-view shortcuts (`0`/`F`/`1`), gallery stepping (`Left`/`Right`), locked-zoom
//! stack variant stepping (`Tab` / `[` / `]`), and the `Y` YouTube safe-zone / downscale overlay.

use egui::{
    Align2, Color32, CornerRadius, FontId, Key, PointerButton, Pos2, Rect, RichText, Sense, Stroke,
    Ui, Vec2, vec2,
};
use tl_core::domain::AssetId;
use tl_core::storage::StackMemberSummary;

use crate::bridge::EngineBridge;
use crate::preview::{CachedPreview, GRID_PREVIEW_MAX_EDGE};
use crate::state::{StudioCommand, StudioState};

pub const MIN_LIGHTBOX_ZOOM: f32 = 0.10;
pub const MAX_LIGHTBOX_ZOOM: f32 = 16.0;
pub const PIXEL_GRID_ZOOM_THRESHOLD: f32 = 4.0;

/// Canonical YouTube landscape thumbnail canvas (PRD resize preset).
pub const YT_CANVAS_WIDTH: f32 = 1280.0;
pub const YT_CANVAS_HEIGHT: f32 = 720.0;

/// Desktop player timestamp badge fractions of the displayed image (bottom-right chrome).
pub const YT_TIMESTAMP_WIDTH_FRAC: f32 = 0.11;
pub const YT_TIMESTAMP_HEIGHT_FRAC: f32 = 0.065;
pub const YT_TIMESTAMP_INSET_RIGHT_FRAC: f32 = 0.012;
pub const YT_TIMESTAMP_INSET_BOTTOM_FRAC: f32 = 0.040;

/// YouTube sidebar / related-video thumbnail viewport (16:9).
pub const YT_SIDEBAR_VIEW_W: f32 = 168.0;
pub const YT_SIDEBAR_VIEW_H: f32 = 94.0;

/// YouTube mobile home-feed thumbnail viewport (16:9).
pub const YT_MOBILE_VIEW_W: f32 = 320.0;
pub const YT_MOBILE_VIEW_H: f32 = 180.0;

/// Pure-math layout for the YouTube preview overlay relative to a displayed image rect.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct YoutubeOverlayLayout {
    /// Bottom-right timestamp safe-zone mask in screen space.
    pub timestamp_safe_zone: Rect,
    /// Sidebar downscale simulator pane (screen space).
    pub sidebar_pane: Rect,
    /// UV rect `[0,1]` sampled into the sidebar pane (cover crop).
    pub sidebar_uv: Rect,
    /// Mobile downscale simulator pane (screen space).
    pub mobile_pane: Rect,
    /// UV rect `[0,1]` sampled into the mobile pane (cover crop).
    pub mobile_uv: Rect,
}

impl YoutubeOverlayLayout {
    /// Compute overlay geometry for the currently displayed image rectangle inside `viewport`.
    ///
    /// Timestamp mask tracks the image bounds at Fit / 100% / zoomed states. Sidebar and mobile
    /// simulator panes sit in the viewport chrome (bottom-left) and sample a center-cover crop of
    /// the primary rendition matching YouTube's 16:9 thumbnail framing.
    pub fn compute(viewport: Rect, image_rect: Rect) -> Self {
        let img = sanitize_rect(image_rect);
        let vp = sanitize_rect(viewport);

        let ts_w = img.width() * YT_TIMESTAMP_WIDTH_FRAC;
        let ts_h = img.height() * YT_TIMESTAMP_HEIGHT_FRAC;
        let ts_inset_x = img.width() * YT_TIMESTAMP_INSET_RIGHT_FRAC;
        let ts_inset_y = img.height() * YT_TIMESTAMP_INSET_BOTTOM_FRAC;
        let timestamp_safe_zone = Rect::from_min_size(
            Pos2::new(img.max.x - ts_inset_x - ts_w, img.max.y - ts_inset_y - ts_h),
            vec2(ts_w.max(1.0), ts_h.max(1.0)),
        );

        let pane_gap = 12.0_f32;
        let pane_margin = 16.0_f32;
        let sidebar_pane = Rect::from_min_size(
            Pos2::new(
                vp.min.x + pane_margin,
                vp.max.y - pane_margin - YT_SIDEBAR_VIEW_H,
            ),
            vec2(YT_SIDEBAR_VIEW_W, YT_SIDEBAR_VIEW_H),
        );
        let mobile_pane = Rect::from_min_size(
            Pos2::new(
                sidebar_pane.max.x + pane_gap,
                vp.max.y - pane_margin - YT_MOBILE_VIEW_H,
            ),
            vec2(YT_MOBILE_VIEW_W, YT_MOBILE_VIEW_H),
        );

        Self {
            timestamp_safe_zone,
            sidebar_pane,
            sidebar_uv: cover_uv(YT_SIDEBAR_VIEW_W, YT_SIDEBAR_VIEW_H),
            mobile_pane,
            mobile_uv: cover_uv(YT_MOBILE_VIEW_W, YT_MOBILE_VIEW_H),
        }
    }
}

/// Center-cover UV window that maps a 16:9 source canvas into a destination viewport.
fn cover_uv(dest_w: f32, dest_h: f32) -> Rect {
    let src_aspect = YT_CANVAS_WIDTH / YT_CANVAS_HEIGHT;
    let dest_aspect = if dest_h > 0.0 && dest_w.is_finite() && dest_h.is_finite() {
        dest_w / dest_h
    } else {
        src_aspect
    };
    if !dest_aspect.is_finite() || dest_aspect <= 0.0 {
        return Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
    }
    if dest_aspect > src_aspect {
        // Destination is wider: crop top/bottom.
        let visible_h = src_aspect / dest_aspect;
        let y0 = ((1.0 - visible_h) * 0.5).clamp(0.0, 1.0);
        Rect::from_min_max(
            Pos2::new(0.0, y0),
            Pos2::new(1.0, (y0 + visible_h).min(1.0)),
        )
    } else if dest_aspect < src_aspect {
        // Destination is taller: crop left/right.
        let visible_w = dest_aspect / src_aspect;
        let x0 = ((1.0 - visible_w) * 0.5).clamp(0.0, 1.0);
        Rect::from_min_max(
            Pos2::new(x0, 0.0),
            Pos2::new((x0 + visible_w).min(1.0), 1.0),
        )
    } else {
        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0))
    }
}

fn sanitize_rect(r: Rect) -> Rect {
    let min_x = if r.min.x.is_finite() { r.min.x } else { 0.0 };
    let min_y = if r.min.y.is_finite() { r.min.y } else { 0.0 };
    let max_x = if r.max.x.is_finite() {
        r.max.x.max(min_x)
    } else {
        min_x
    };
    let max_y = if r.max.y.is_finite() {
        r.max.y.max(min_y)
    } else {
        min_y
    };
    Rect::from_min_max(Pos2::new(min_x, min_y), Pos2::new(max_x, max_y))
}

/// Pure-math viewport camera for the full-screen lightbox.
#[derive(Debug, Clone, PartialEq)]
pub struct LightboxCamera {
    pub zoom: f32,
    /// Pan offset in logical screen pixels from the viewport center.
    pub pan: Vec2,
    pub fit_mode: bool,
}

impl Default for LightboxCamera {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            pan: Vec2::ZERO,
            fit_mode: true,
        }
    }
}

impl LightboxCamera {
    /// Returns `true` when zoom exceeds 400% (`4.0`) and the pixel grid should be drawn.
    pub fn shows_pixel_grid(&self) -> bool {
        self.zoom > PIXEL_GRID_ZOOM_THRESHOLD
    }

    /// Compute the screen-space rectangle where the image is drawn.
    pub fn image_rect(&self, viewport: Rect, img_size: Vec2) -> Rect {
        let zoom = sanitize_zoom(self.zoom);
        let w = if img_size.x.is_finite() && img_size.x > 0.0 {
            img_size.x * zoom
        } else {
            0.0
        };
        let h = if img_size.y.is_finite() && img_size.y > 0.0 {
            img_size.y * zoom
        } else {
            0.0
        };
        let pan = sanitize_vec2(self.pan);
        let center = viewport.center() + pan;
        Rect::from_center_size(center, vec2(w, h))
    }

    /// Map a screen-space coordinate into image texel coordinates (origin at image top-left).
    pub fn screen_to_image(&self, screen_pos: Pos2, viewport: Rect, img_size: Vec2) -> Pos2 {
        let zoom = sanitize_zoom(self.zoom);
        if !img_size.x.is_finite()
            || !img_size.y.is_finite()
            || img_size.x <= 0.0
            || img_size.y <= 0.0
        {
            return Pos2::ZERO;
        }
        let rect = self.image_rect(viewport, img_size);
        let x = (screen_pos.x - rect.min.x) / zoom;
        let y = (screen_pos.y - rect.min.y) / zoom;
        Pos2::new(
            if x.is_finite() { x } else { 0.0 },
            if y.is_finite() { y } else { 0.0 },
        )
    }

    /// Reset camera to Fit-to-Screen (`0` / `F` shortcut).
    pub fn fit_to_screen(&mut self, viewport: Rect, img_size: Vec2) {
        self.fit_mode = true;
        self.pan = Vec2::ZERO;
        let vw = viewport.width();
        let vh = viewport.height();
        if !vw.is_finite()
            || !vh.is_finite()
            || !img_size.x.is_finite()
            || !img_size.y.is_finite()
            || vw <= 0.0
            || vh <= 0.0
            || img_size.x <= 0.0
            || img_size.y <= 0.0
        {
            self.zoom = 1.0;
            return;
        }
        let padding = 0.94;
        let fit = ((vw * padding) / img_size.x).min((vh * padding) / img_size.y);
        self.zoom = sanitize_zoom(fit);
    }

    /// Set camera to 100% actual pixels (`1` shortcut).
    pub fn set_actual_pixels(&mut self) {
        self.zoom = 1.0;
        self.pan = Vec2::ZERO;
        self.fit_mode = false;
    }

    /// Apply cursor-anchored smooth wheel zoom clamped strictly to `[0.10, 16.0]`.
    /// The image texel under `cursor_pos` remains stationary across the zoom step.
    pub fn zoom_around_cursor(
        &mut self,
        wheel_delta_y: f32,
        cursor_pos: Pos2,
        viewport: Rect,
        img_size: Vec2,
    ) {
        if !wheel_delta_y.is_finite() || wheel_delta_y == 0.0 {
            return;
        }
        let clamped_delta = wheel_delta_y.clamp(-1000.0, 1000.0);
        let factor = (clamped_delta * 0.0025).exp();
        if !factor.is_finite() || factor <= 0.0 {
            return;
        }

        let old_zoom = sanitize_zoom(self.zoom);
        let new_zoom = sanitize_zoom(old_zoom * factor);
        if (new_zoom - old_zoom).abs() < f32::EPSILON {
            self.zoom = new_zoom;
            return;
        }

        let safe_cursor = if cursor_pos.x.is_finite() && cursor_pos.y.is_finite() {
            cursor_pos
        } else {
            viewport.center()
        };
        let ratio = new_zoom / old_zoom;
        let offset_from_center = safe_cursor - viewport.center();
        let old_pan = sanitize_vec2(self.pan);
        // Keep `(safe_cursor - (viewport.center + pan)) / zoom` invariant:
        // new_pan = offset_from_center - (offset_from_center - old_pan) * (new_zoom / old_zoom)
        self.pan = offset_from_center - (offset_from_center - old_pan) * ratio;
        self.zoom = new_zoom;
        self.fit_mode = false;
        self.clamp_pan(viewport, img_size);
    }

    /// Translate the viewport by `delta` logical pixels, sanitizing non-finite values and
    /// clamping so the canvas remains reachable.
    pub fn pan_by(&mut self, delta: Vec2, viewport: Rect, img_size: Vec2) {
        if !delta.x.is_finite() || !delta.y.is_finite() {
            return;
        }
        self.pan = sanitize_vec2(self.pan) + delta;
        self.fit_mode = false;
        self.clamp_pan(viewport, img_size);
    }

    /// Clamp `pan` so the image can never be dragged irrecoverably off-screen and never becomes NaN/inf.
    pub fn clamp_pan(&mut self, viewport: Rect, img_size: Vec2) {
        self.zoom = sanitize_zoom(self.zoom);
        self.pan = sanitize_vec2(self.pan);
        let vw = viewport.width().max(0.0);
        let vh = viewport.height().max(0.0);
        let iw = if img_size.x.is_finite() && img_size.x > 0.0 {
            img_size.x * self.zoom
        } else {
            0.0
        };
        let ih = if img_size.y.is_finite() && img_size.y > 0.0 {
            img_size.y * self.zoom
        } else {
            0.0
        };
        let max_x = ((iw + vw) * 0.5).max(0.0);
        let max_y = ((ih + vh) * 0.5).max(0.0);
        if max_x.is_finite() {
            self.pan.x = self.pan.x.clamp(-max_x, max_x);
        } else {
            self.pan.x = 0.0;
        }
        if max_y.is_finite() {
            self.pan.y = self.pan.y.clamp(-max_y, max_y);
        } else {
            self.pan.y = 0.0;
        }
    }
}

fn sanitize_zoom(z: f32) -> f32 {
    if z.is_finite() && z > 0.0 {
        z.clamp(MIN_LIGHTBOX_ZOOM, MAX_LIGHTBOX_ZOOM)
    } else {
        1.0
    }
}

fn sanitize_vec2(v: Vec2) -> Vec2 {
    Vec2::new(
        if v.x.is_finite() { v.x } else { 0.0 },
        if v.y.is_finite() { v.y } else { 0.0 },
    )
}

/// Active state for the full-screen lightbox viewer.
#[derive(Debug, Clone)]
pub struct LightboxState {
    pub asset_id: AssetId,
    pub camera: LightboxCamera,
    pub stack_members: Vec<StackMemberSummary>,
    pub stack_index: usize,
    pub needs_initial_fit: bool,
    /// Session-local YouTube preview overlay (`Y`); never persisted or written to sidecars.
    pub youtube_overlay: bool,
}

impl LightboxState {
    pub fn open_for(asset_id: AssetId, bridge: &EngineBridge) -> Self {
        let (stack_members, stack_index) = load_stack_members(asset_id, bridge);
        Self {
            asset_id,
            camera: LightboxCamera::default(),
            stack_members,
            stack_index,
            needs_initial_fit: true,
            youtube_overlay: false,
        }
    }

    /// Toggle the YouTube safe-zone / downscale overlay without touching zoom, pan, or stack index.
    pub fn toggle_youtube_overlay(&mut self) {
        self.youtube_overlay = !self.youtube_overlay;
    }

    /// Step to the next or previous variant inside the current Stack while **strictly preserving
    /// exact zoom scale and pan coordinates** for flicker-free A/B comparison.
    pub fn step_stack(&mut self, delta: isize) -> Option<AssetId> {
        let len = self.stack_members.len();
        if len <= 1 {
            return None;
        }
        let next = ((self.stack_index as isize + delta).rem_euclid(len as isize)) as usize;
        self.stack_index = next;
        let next_id = self.stack_members[next].asset_id;
        self.asset_id = next_id;
        // Intentionally DO NOT touch `self.camera`, overlay, or `self.needs_initial_fit`.
        Some(next_id)
    }

    /// Switch to an unrelated gallery asset (resets to Fit-to-Screen; clears overlay).
    pub fn switch_gallery_asset(&mut self, asset_id: AssetId, bridge: &EngineBridge) {
        let (stack_members, stack_index) = load_stack_members(asset_id, bridge);
        self.asset_id = asset_id;
        self.stack_members = stack_members;
        self.stack_index = stack_index;
        self.camera = LightboxCamera::default();
        self.needs_initial_fit = true;
        self.youtube_overlay = false;
    }
}

fn load_stack_members(
    asset_id: AssetId,
    bridge: &EngineBridge,
) -> (Vec<StackMemberSummary>, usize) {
    let Ok(detail) = bridge.db().get_asset_detail(asset_id, false, true) else {
        return (Vec::new(), 0);
    };
    let Some(stack) = detail.stack else {
        return (Vec::new(), 0);
    };
    let idx = stack
        .members
        .iter()
        .position(|m| m.asset_id == asset_id)
        .unwrap_or(0);
    (stack.members, idx)
}

/// Render the full-screen Lightbox overlay when `state.lightbox` is `Some`.
pub fn show_lightbox_overlay(
    ui: &mut Ui,
    state: &mut StudioState,
    bridge: &EngineBridge,
    commands: &mut Vec<StudioCommand>,
) {
    let Some(asset_id) = state.lightbox.as_ref().map(|lb| lb.asset_id) else {
        return;
    };
    let ctx = ui.ctx().clone();
    state.previews.poll_uploads(&ctx, 8);

    // Resolve primary path & metadata for the current lightbox asset.
    let (title, primary_path, variant_label) = if let Some(member) = state
        .lightbox
        .as_ref()
        .and_then(|lb| lb.stack_members.get(lb.stack_index))
        .filter(|m| m.asset_id == asset_id)
    {
        (
            member.stem.clone(),
            member.primary_path.clone(),
            member.variant_label.clone(),
        )
    } else if let Some(hit) = state.assets.iter().find(|a| a.asset_id == asset_id) {
        (
            hit.title.clone().unwrap_or_else(|| hit.stem.clone()),
            hit.primary_path.clone(),
            hit.variant_label.clone(),
        )
    } else if let Ok(detail) = bridge.db().get_asset_detail(asset_id, false, false) {
        (
            detail.title.unwrap_or(detail.stem),
            detail.primary_path,
            detail.variant_label,
        )
    } else {
        ("Missing asset".to_owned(), std::path::PathBuf::new(), None)
    };

    // Request full-resolution decode; fall back to cached grid preview while full-res loads.
    let full_ready = matches!(
        state.previews.get_or_request(&primary_path, None),
        CachedPreview::Ready { .. }
    );
    let active_preview = if full_ready {
        state.previews.get_or_request(&primary_path, None)
    } else {
        let grid_cached = state
            .previews
            .get_or_request(&primary_path, Some(GRID_PREVIEW_MAX_EDGE));
        if matches!(grid_cached, CachedPreview::Ready { .. }) {
            grid_cached
        } else {
            state.previews.get_or_request(&primary_path, None)
        }
    };

    let (tex_id, img_size, error_msg) = match active_preview {
        CachedPreview::Ready {
            texture,
            width,
            height,
        } => (
            Some(texture.id()),
            vec2(*width as f32, *height as f32),
            None,
        ),
        CachedPreview::Loading => (None, Vec2::ZERO, None),
        CachedPreview::Failed(msg) => (None, Vec2::ZERO, Some(msg.clone())),
    };

    egui::CentralPanel::default()
        .frame(egui::Frame::NONE.fill(Color32::from_rgb(14, 15, 18)))
        .show(ui, |ui| {
            let viewport = ui.available_rect_before_wrap();
            let response = ui.allocate_rect(viewport, Sense::click_and_drag());

            if let Some(lb) = state.lightbox.as_mut() {
                if lb.needs_initial_fit && img_size.x > 0.0 && img_size.y > 0.0 {
                    lb.camera.fit_to_screen(viewport, img_size);
                    lb.needs_initial_fit = false;
                }

                // Double-click exits lightbox.
                if response.double_clicked() {
                    commands.push(StudioCommand::CloseLightbox);
                }

                // Mouse wheel cursor-anchored zoom.
                let (wheel_y, pointer_pos, pan_delta, keys) = ctx.input(|i| {
                    let wheel = i.smooth_scroll_delta.y;
                    let ptr = i.pointer.hover_pos().unwrap_or_else(|| viewport.center());
                    let mmb = i.pointer.button_down(PointerButton::Middle);
                    let lmb_rmb = i.pointer.primary_down() && i.pointer.secondary_down();
                    let space_lmb = i.key_down(Key::Space) && i.pointer.primary_down();
                    let drag = if mmb || lmb_rmb || space_lmb {
                        i.pointer.delta()
                    } else {
                        Vec2::ZERO
                    };
                    let keys = (
                        i.key_pressed(Key::Escape),
                        i.key_pressed(Key::Num0) || i.key_pressed(Key::F),
                        i.key_pressed(Key::Num1),
                        i.key_pressed(Key::ArrowLeft),
                        i.key_pressed(Key::ArrowRight),
                        i.key_pressed(Key::Tab) || i.key_pressed(Key::CloseBracket),
                        i.key_pressed(Key::OpenBracket),
                    );
                    (wheel, ptr, drag, keys)
                });

                if wheel_y != 0.0 {
                    lb.camera
                        .zoom_around_cursor(wheel_y, pointer_pos, viewport, img_size);
                }
                if pan_delta != Vec2::ZERO {
                    lb.camera.pan_by(pan_delta, viewport, img_size);
                }

                let (esc, fit_key, one_key, left_key, right_key, next_stack, prev_stack) = keys;
                if esc {
                    commands.push(StudioCommand::CloseLightbox);
                } else if fit_key {
                    lb.camera.fit_to_screen(viewport, img_size);
                } else if one_key {
                    lb.camera.set_actual_pixels();
                    lb.camera.clamp_pan(viewport, img_size);
                } else if next_stack {
                    commands.push(StudioCommand::LightboxStepStack(1));
                } else if prev_stack {
                    commands.push(StudioCommand::LightboxStepStack(-1));
                } else if left_key {
                    commands.push(StudioCommand::LightboxStepGallery(-1));
                } else if right_key {
                    commands.push(StudioCommand::LightboxStepGallery(1));
                }

                // Paint image or placeholder.
                let painter = ui.painter_at(viewport);
                let img_rect = lb.camera.image_rect(viewport, img_size);
                if let Some(tid) = tex_id {
                    painter.image(
                        tid,
                        img_rect,
                        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                        Color32::WHITE,
                    );
                    if lb.camera.shows_pixel_grid() {
                        paint_pixel_grid(&painter, viewport, img_rect, img_size, lb.camera.zoom);
                    }
                    if lb.youtube_overlay && img_size.x > 0.0 && img_size.y > 0.0 {
                        let layout = YoutubeOverlayLayout::compute(viewport, img_rect);
                        paint_youtube_overlay(&painter, tid, &layout);
                    }
                } else if let Some(err) = error_msg {
                    painter.text(
                        viewport.center(),
                        Align2::CENTER_CENTER,
                        format!("Unable to display image:\n{err}"),
                        FontId::proportional(14.0),
                        Color32::from_rgb(248, 140, 140),
                    );
                } else {
                    painter.text(
                        viewport.center(),
                        Align2::CENTER_CENTER,
                        "Loading full-resolution preview...",
                        FontId::proportional(14.0),
                        Color32::from_gray(180),
                    );
                }

                // YouTube overlay status cue in HUD when enabled.
                if lb.youtube_overlay {
                    painter.text(
                        Pos2::new(viewport.min.x + 16.0, viewport.max.y - 28.0),
                        Align2::LEFT_CENTER,
                        "YouTube preview (Y) — safe-zone + sidebar/mobile downscale",
                        FontId::proportional(11.0),
                        Color32::from_rgb(255, 210, 120),
                    );
                }

                // HUD overlay pill (title, variant label, stack index, zoom %, dimensions).
                let zoom_pct = (lb.camera.zoom * 100.0).round() as u32;
                let stack_info = if lb.stack_members.len() > 1 {
                    let vlabel = variant_label
                        .as_deref()
                        .map(|v| format!(" [{v}]"))
                        .unwrap_or_default();
                    format!(
                        " | Stack {}/{}{vlabel}",
                        lb.stack_index + 1,
                        lb.stack_members.len()
                    )
                } else {
                    String::new()
                };
                let dims_info = if img_size.x > 0.0 && img_size.y > 0.0 {
                    format!(" | {}x{}", img_size.x as u32, img_size.y as u32)
                } else {
                    String::new()
                };
                let hud = format!("{title}{stack_info}{dims_info} | {zoom_pct}%");
                let hud_rect = Rect::from_min_size(
                    Pos2::new(viewport.min.x + 16.0, viewport.min.y + 12.0),
                    vec2(560.0_f32.min(viewport.width() - 32.0), 28.0),
                );
                painter.rect_filled(
                    hud_rect,
                    CornerRadius::same(6),
                    Color32::from_rgba_unmultiplied(20, 22, 28, 215),
                );
                painter.text(
                    Pos2::new(hud_rect.min.x + 10.0, hud_rect.center().y),
                    Align2::LEFT_CENTER,
                    hud,
                    FontId::proportional(12.5),
                    Color32::from_gray(240),
                );

                // Quick Ops + Close action bar in top-right corner of the lightbox.
                let resize_rect = Rect::from_min_size(
                    Pos2::new(viewport.max.x - 284.0, viewport.min.y + 12.0),
                    vec2(58.0, 26.0),
                );
                if ui
                    .put(
                        resize_rect,
                        egui::Button::new(RichText::new("Resize").small()),
                    )
                    .clicked()
                {
                    commands.push(StudioCommand::OpenQuickOp {
                        asset_id,
                        kind: crate::ops_ui::QuickOpKind::Resize,
                    });
                }
                let crop_rect = Rect::from_min_size(
                    Pos2::new(viewport.max.x - 220.0, viewport.min.y + 12.0),
                    vec2(52.0, 26.0),
                );
                if ui
                    .put(crop_rect, egui::Button::new(RichText::new("Crop").small()))
                    .clicked()
                {
                    commands.push(StudioCommand::OpenQuickOp {
                        asset_id,
                        kind: crate::ops_ui::QuickOpKind::Crop,
                    });
                }
                let convert_rect = Rect::from_min_size(
                    Pos2::new(viewport.max.x - 162.0, viewport.min.y + 12.0),
                    vec2(68.0, 26.0),
                );
                if ui
                    .put(
                        convert_rect,
                        egui::Button::new(RichText::new("Convert").small()),
                    )
                    .clicked()
                {
                    commands.push(StudioCommand::OpenQuickOp {
                        asset_id,
                        kind: crate::ops_ui::QuickOpKind::Convert,
                    });
                }

                let close_rect = Rect::from_min_size(
                    Pos2::new(viewport.max.x - 86.0, viewport.min.y + 12.0),
                    vec2(70.0, 26.0),
                );
                if ui
                    .put(
                        close_rect,
                        egui::Button::new(RichText::new("Esc Close").small()),
                    )
                    .clicked()
                {
                    commands.push(StudioCommand::CloseLightbox);
                }
            }
        });
}

fn paint_youtube_overlay(
    painter: &egui::Painter,
    texture_id: egui::TextureId,
    layout: &YoutubeOverlayLayout,
) {
    // Timestamp safe-zone mask (semi-transparent red hatch over the player chrome region).
    let ts = layout.timestamp_safe_zone;
    if ts.is_positive() {
        painter.rect_filled(
            ts,
            CornerRadius::same(3),
            Color32::from_rgba_unmultiplied(220, 40, 40, 110),
        );
        painter.rect_stroke(
            ts,
            CornerRadius::same(3),
            Stroke::new(1.5, Color32::from_rgb(255, 90, 90)),
            egui::StrokeKind::Outside,
        );
        painter.text(
            Pos2::new(ts.center().x, ts.min.y - 2.0),
            Align2::CENTER_BOTTOM,
            "YT time",
            FontId::proportional(10.0),
            Color32::from_rgb(255, 180, 180),
        );
    }

    // Sidebar + mobile downscale simulators (cover-crop UV of the primary texture).
    for (pane, uv, label) in [
        (layout.sidebar_pane, layout.sidebar_uv, "Sidebar"),
        (layout.mobile_pane, layout.mobile_uv, "Mobile"),
    ] {
        if !pane.is_positive() {
            continue;
        }
        painter.rect_filled(
            pane.expand(6.0),
            CornerRadius::same(6),
            Color32::from_rgba_unmultiplied(12, 14, 18, 230),
        );
        painter.image(texture_id, pane, uv, Color32::WHITE);
        painter.rect_stroke(
            pane,
            CornerRadius::same(2),
            Stroke::new(1.0, Color32::from_gray(180)),
            egui::StrokeKind::Outside,
        );
        painter.text(
            Pos2::new(pane.min.x, pane.min.y - 4.0),
            Align2::LEFT_BOTTOM,
            label,
            FontId::proportional(10.0),
            Color32::from_gray(210),
        );
    }
}

fn paint_pixel_grid(
    painter: &egui::Painter,
    viewport: Rect,
    img_rect: Rect,
    img_size: Vec2,
    zoom: f32,
) {
    if zoom <= PIXEL_GRID_ZOOM_THRESHOLD || img_size.x <= 0.0 || img_size.y <= 0.0 {
        return;
    }
    let visible = img_rect.intersect(viewport);
    if !visible.is_positive() {
        return;
    }
    let stroke = Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 42));
    let start_x = ((visible.min.x - img_rect.min.x) / zoom).floor().max(0.0) as i32;
    let end_x = ((visible.max.x - img_rect.min.x) / zoom)
        .ceil()
        .min(img_size.x) as i32;
    let start_y = ((visible.min.y - img_rect.min.y) / zoom).floor().max(0.0) as i32;
    let end_y = ((visible.max.y - img_rect.min.y) / zoom)
        .ceil()
        .min(img_size.y) as i32;

    // Cap drawn grid lines so huge viewports never generate unbounded geometry.
    if (end_x - start_x) <= 512 {
        for gx in start_x..=end_x {
            let x = img_rect.min.x + (gx as f32) * zoom;
            painter.line_segment(
                [Pos2::new(x, visible.min.y), Pos2::new(x, visible.max.y)],
                stroke,
            );
        }
    }
    if (end_y - start_y) <= 512 {
        for gy in start_y..=end_y {
            let y = img_rect.min.y + (gy as f32) * zoom;
            painter.line_segment(
                [Pos2::new(visible.min.x, y), Pos2::new(visible.max.x, y)],
                stroke,
            );
        }
    }
}
