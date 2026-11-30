//! Virtualized Gallery Grid: row virtualization + lookahead buffer, toggleable card overlays,
//! standard desktop multi-select, configurable modifier-key clipboard path copy, and context menu.

use std::ops::Range;
use std::path::PathBuf;

use egui::{
    Align2, Color32, CornerRadius, Key, Pos2, Rect, RichText, ScrollArea, Sense, Stroke,
    StrokeKind, Ui, Vec2, vec2,
};
use tl_core::domain::AssetId;
use tl_core::storage::AssetQueryHit;

use crate::clipboard::matches_copy_modifier;
use crate::preview::{CachedPreview, GRID_PREVIEW_MAX_EDGE, PreviewCache};
use crate::state::{StudioCommand, StudioState};

/// Default number of lookahead rows prefetched above and below the visible viewport.
pub const DEFAULT_LOOKAHEAD_ROWS: usize = 2;
/// Card horizontal/vertical gap in logical pixels.
pub const CARD_SPACING: f32 = 12.0;
/// Footer height beneath the 16:9 thumbnail preview inside each card.
pub const CARD_FOOTER_HEIGHT: f32 = 44.0;

/// Pure-math virtualized grid layout metrics.
#[derive(Debug, Clone, PartialEq)]
pub struct GridLayout {
    pub columns: usize,
    pub card_width: f32,
    pub card_height: f32,
    pub row_height: f32,
    pub total_rows: usize,
}

impl GridLayout {
    pub fn compute(available_width: f32, tile_size: u16, total_items: usize) -> Self {
        let target = f32::from(tile_size).max(120.0);
        let usable = available_width.max(target);
        let columns = (((usable + CARD_SPACING) / (target + CARD_SPACING)).floor() as usize).max(1);
        let card_width = ((usable - CARD_SPACING * (columns.saturating_sub(1) as f32))
            / columns as f32)
            .max(100.0);
        let thumb_height = (card_width * 9.0 / 16.0).round().max(64.0);
        let card_height = thumb_height + CARD_FOOTER_HEIGHT;
        let row_height = card_height + CARD_SPACING;
        let total_rows = total_items.div_ceil(columns);
        Self {
            columns,
            card_width,
            card_height,
            row_height,
            total_rows,
        }
    }

    /// Expand a visible `row_range` by `lookahead_rows` on each side, clamped to `0..total_rows`.
    pub fn prefetch_rows(&self, visible: Range<usize>, lookahead_rows: usize) -> Range<usize> {
        let start = visible.start.saturating_sub(lookahead_rows);
        let end = visible
            .end
            .saturating_add(lookahead_rows)
            .min(self.total_rows);
        start..end
    }
}

/// Render the virtualized center gallery grid into `ui`.
pub fn show_gallery_grid(ui: &mut Ui, state: &mut StudioState, commands: &mut Vec<StudioCommand>) {
    // Poll async texture uploads (bounded per frame for smooth 60+ FPS scrolling).
    let ctx = ui.ctx().clone();
    state.previews.poll_uploads(&ctx, 16);

    if state.assets.is_empty() {
        ui.centered_and_justified(|ui| {
            ui.label(RichText::new("No matching thumbnails.").weak());
        });
        return;
    }

    let layout = GridLayout::compute(
        ui.available_width(),
        state.preferences.effective_tile_size(),
        state.assets.len(),
    );
    state.last_grid_columns = layout.columns;

    // Keyboard arrow navigation when no text widget owns keyboard input.
    if !ctx.egui_wants_keyboard_input() {
        let arrow = ctx.input(|i| {
            if i.key_pressed(Key::ArrowLeft) {
                Some((-1_isize, i.modifiers.shift))
            } else if i.key_pressed(Key::ArrowRight) {
                Some((1_isize, i.modifiers.shift))
            } else if i.key_pressed(Key::ArrowUp) {
                Some((-(layout.columns as isize), i.modifiers.shift))
            } else if i.key_pressed(Key::ArrowDown) {
                Some((layout.columns as isize, i.modifiers.shift))
            } else {
                None
            }
        });
        if let Some((delta, extend)) = arrow {
            commands.push(StudioCommand::MoveSelectionBy { delta, extend });
        }
    }

    let virtualization_enabled = state.virtualization_enabled;
    let total_items = state.assets.len();

    let mut scroll = ScrollArea::vertical()
        .id_salt("tl_gallery_scroll")
        .auto_shrink([false, false]);
    if let Some(offset_y) = state.programmatic_scroll_y.take() {
        scroll = scroll.vertical_scroll_offset(offset_y);
    }

    let assets = &state.assets;
    let selected_ids = &state.selected_ids;
    let prefs = &state.preferences;
    let previews = &mut state.previews;

    if virtualization_enabled {
        scroll.show_rows(
            ui,
            layout.row_height,
            layout.total_rows,
            |ui, visible_rows| {
                let prefetch = layout.prefetch_rows(visible_rows.clone(), DEFAULT_LOOKAHEAD_ROWS);
                // Prefetch lookahead rows above/below visible rows without painting them.
                for row in prefetch {
                    if visible_rows.contains(&row) {
                        continue;
                    }
                    let start = row * layout.columns;
                    let end = (start + layout.columns).min(total_items);
                    for hit in &assets[start..end] {
                        let _ =
                            previews.get_or_request(&hit.primary_path, Some(GRID_PREVIEW_MAX_EDGE));
                    }
                }

                for row in visible_rows {
                    render_grid_row(
                        ui,
                        row,
                        &layout,
                        assets,
                        selected_ids,
                        prefs,
                        previews,
                        commands,
                        false,
                    );
                }
            },
        );
    } else {
        // Known-bad control mode (P02-S06): bypass row virtualization and synchronously decode
        // every card in the corpus so the startup/FPS benchmark catches virtualization regressions.
        scroll.show(ui, |ui| {
            for row in 0..layout.total_rows {
                render_grid_row(
                    ui,
                    row,
                    &layout,
                    assets,
                    selected_ids,
                    prefs,
                    previews,
                    commands,
                    true,
                );
            }
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn render_grid_row(
    ui: &mut Ui,
    row: usize,
    layout: &GridLayout,
    assets: &[AssetQueryHit],
    selected_ids: &std::collections::BTreeSet<AssetId>,
    prefs: &tl_core::config::UiPreferences,
    previews: &mut PreviewCache,
    commands: &mut Vec<StudioCommand>,
    sync_decode: bool,
) {
    let start = row * layout.columns;
    let end = (start + layout.columns).min(assets.len());
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = CARD_SPACING;
        for (offset, hit) in assets[start..end].iter().enumerate() {
            render_asset_card(
                ui,
                start + offset,
                hit,
                layout,
                selected_ids,
                prefs,
                previews,
                commands,
                sync_decode,
            );
        }
    });
    ui.add_space(CARD_SPACING);
}

#[allow(clippy::too_many_arguments)]
fn render_asset_card(
    ui: &mut Ui,
    index: usize,
    hit: &AssetQueryHit,
    layout: &GridLayout,
    selected_ids: &std::collections::BTreeSet<AssetId>,
    prefs: &tl_core::config::UiPreferences,
    previews: &mut PreviewCache,
    commands: &mut Vec<StudioCommand>,
    sync_decode: bool,
) {
    let selected = selected_ids.contains(&hit.asset_id);
    let card_size = vec2(layout.card_width, layout.card_height);
    let (rect, response) = ui.allocate_exact_size(card_size, Sense::click());

    let painter = ui.painter_at(rect);
    let bg = if selected {
        Color32::from_rgb(44, 62, 88)
    } else if response.hovered() {
        Color32::from_rgb(42, 44, 50)
    } else {
        Color32::from_rgb(32, 34, 38)
    };
    let border = if selected {
        Stroke::new(2.0, Color32::from_rgb(96, 165, 250))
    } else {
        Stroke::new(1.0, Color32::from_rgb(56, 60, 68))
    };
    painter.rect(rect, CornerRadius::same(6), bg, border, StrokeKind::Inside);

    // Thumbnail viewport inside the top 16:9 region of the card.
    let thumb_rect = Rect::from_min_max(
        Pos2::new(rect.min.x + 4.0, rect.min.y + 4.0),
        Pos2::new(rect.max.x - 4.0, rect.max.y - CARD_FOOTER_HEIGHT),
    );

    // Inline stack hover scrub: hovering across a stacked card previews its member index.
    let preview_path: &std::path::Path = &hit.primary_path;
    let cached = if sync_decode {
        previews.decode_sync_now(ui.ctx(), preview_path, Some(GRID_PREVIEW_MAX_EDGE))
    } else {
        previews.get_or_request(preview_path, Some(GRID_PREVIEW_MAX_EDGE))
    };

    match cached {
        CachedPreview::Ready {
            texture,
            width,
            height,
        } => {
            let fitted = fit_aspect_rect(thumb_rect, *width as f32, *height as f32);
            painter.image(
                texture.id(),
                fitted,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
        }
        CachedPreview::Loading => {
            painter.rect_filled(
                thumb_rect,
                CornerRadius::same(4),
                Color32::from_rgb(24, 26, 30),
            );
            painter.text(
                thumb_rect.center(),
                Align2::CENTER_CENTER,
                "Loading...",
                egui::FontId::proportional(11.0),
                Color32::from_gray(140),
            );
        }
        CachedPreview::Failed(_) => {
            painter.rect_filled(
                thumb_rect,
                CornerRadius::same(4),
                Color32::from_rgb(58, 28, 28),
            );
            painter.text(
                thumb_rect.center(),
                Align2::CENTER_CENTER,
                "Preview error",
                egui::FontId::proportional(11.0),
                Color32::from_rgb(240, 140, 140),
            );
        }
    }

    // Subtle toggleable overlays (PRD §4.4).
    if prefs.show_stack_badge && hit.stack_member_count > 1 {
        let badge_text = format!("Stack {}", hit.stack_member_count);
        let badge_pos = Pos2::new(thumb_rect.min.x + 6.0, thumb_rect.min.y + 6.0);
        paint_pill(
            &painter,
            badge_pos,
            &badge_text,
            Color32::from_rgb(30, 64, 175),
        );
    }

    if prefs.show_rendition_pill {
        let fmt = hit
            .primary_format
            .as_deref()
            .unwrap_or("IMG")
            .to_ascii_uppercase();
        let pill_text = if hit.rendition_count > 1 {
            format!("{fmt} +{}", hit.rendition_count - 1)
        } else {
            fmt
        };
        let pill_pos = Pos2::new(thumb_rect.max.x - 68.0, thumb_rect.min.y + 6.0);
        paint_pill(
            &painter,
            pill_pos,
            &pill_text,
            Color32::from_rgb(50, 54, 64),
        );
    }

    if prefs.show_size_warning && hit.primary_bytes > prefs.youtube_max_bytes {
        let warn_pos = Pos2::new(thumb_rect.max.x - 56.0, thumb_rect.max.y - 20.0);
        paint_pill(&painter, warn_pos, ">2 MB", Color32::from_rgb(180, 83, 9));
    }

    // Card footer: title/stem + state dot/pill.
    let label = hit.title.as_deref().unwrap_or(&hit.stem);
    let label_pos = Pos2::new(rect.min.x + 8.0, rect.max.y - CARD_FOOTER_HEIGHT + 8.0);
    painter.text(
        label_pos,
        Align2::LEFT_TOP,
        truncate_label(label, 26),
        egui::FontId::proportional(12.0),
        Color32::from_gray(235),
    );

    if prefs.show_state_pill
        && let Some(st) = hit.state.as_deref()
    {
        let state_pos = Pos2::new(rect.min.x + 8.0, rect.max.y - 18.0);
        painter.text(
            state_pos,
            Align2::LEFT_TOP,
            format!("● {st}"),
            egui::FontId::proportional(10.5),
            state_color(st),
        );
    }

    // Click & double-click handling.
    if response.double_clicked() {
        commands.push(StudioCommand::OpenLightbox(hit.asset_id));
    } else if response.clicked() {
        let mods = ui.input(|i| i.modifiers);
        if matches_copy_modifier(prefs.copy_path_modifier, mods) {
            commands.push(StudioCommand::CopyAssetPathsFromClick(hit.asset_id));
        } else if mods.shift {
            commands.push(StudioCommand::SelectRangeTo(index));
        } else if mods.ctrl || mods.command {
            commands.push(StudioCommand::ToggleSelectAsset(hit.asset_id));
        } else {
            // Plain single-click selects ONLY and NEVER touches the clipboard.
            commands.push(StudioCommand::SelectSingleAsset(hit.asset_id));
        }
    }

    // Right-click context menu (PRD §4.4).
    let asset_id = hit.asset_id;
    let primary_path = hit.primary_path.clone();
    let in_stack = hit.stack_id.is_some();
    let selected_count = selected_ids.len();
    let trash_targets: Vec<AssetId> = if selected_ids.contains(&asset_id) {
        selected_ids.iter().copied().collect()
    } else {
        vec![asset_id]
    };
    response.context_menu(|ui| {
        if ui.button("Copy Absolute Path").clicked() {
            commands.push(StudioCommand::CopySpecificPath(primary_path.clone()));
            ui.close();
        }
        if ui.button("Open Full Screen").clicked() {
            commands.push(StudioCommand::OpenLightbox(asset_id));
            ui.close();
        }
        ui.separator();
        ui.menu_button("Stack", |ui| {
            let can_group = selected_count >= 2;
            if ui
                .add_enabled(can_group, egui::Button::new("Group Selected into Stack"))
                .clicked()
            {
                commands.push(StudioCommand::GroupSelectedIntoStack);
                ui.close();
            }
            if ui
                .add_enabled(in_stack, egui::Button::new("Set as Stack Cover"))
                .clicked()
            {
                commands.push(StudioCommand::SetStackCover(asset_id));
                ui.close();
            }
            if ui
                .add_enabled(in_stack, egui::Button::new("Remove from Stack"))
                .clicked()
            {
                commands.push(StudioCommand::RemoveAssetFromStack(asset_id));
                ui.close();
            }
        });
        ui.separator();
        if ui.button("Edit in PhotoCraft / Externally").clicked() {
            commands.push(StudioCommand::EditExternally(asset_id));
            ui.close();
        }
        ui.menu_button("Quick Ops", |ui| {
            if ui.button("Resize...").clicked() {
                commands.push(StudioCommand::OpenQuickOp {
                    asset_id,
                    kind: crate::ops_ui::QuickOpKind::Resize,
                });
                ui.close();
            }
            if ui.button("Crop...").clicked() {
                commands.push(StudioCommand::OpenQuickOp {
                    asset_id,
                    kind: crate::ops_ui::QuickOpKind::Crop,
                });
                ui.close();
            }
            if ui.button("Convert...").clicked() {
                commands.push(StudioCommand::OpenQuickOp {
                    asset_id,
                    kind: crate::ops_ui::QuickOpKind::Convert,
                });
                ui.close();
            }
        });
        ui.separator();
        if ui.button("Reveal in OS File Manager").clicked() {
            commands.push(StudioCommand::RevealPath(primary_path.clone()));
            ui.close();
        }
        if ui.button("Move to Trash").clicked() {
            commands.push(StudioCommand::TrashAssets(trash_targets.clone()));
            ui.close();
        }
    });
}

fn fit_aspect_rect(bounds: Rect, img_w: f32, img_h: f32) -> Rect {
    if img_w <= 0.0 || img_h <= 0.0 || bounds.width() <= 0.0 || bounds.height() <= 0.0 {
        return bounds;
    }
    let scale = (bounds.width() / img_w).min(bounds.height() / img_h);
    let size = Vec2::new(img_w * scale, img_h * scale);
    Rect::from_center_size(bounds.center(), size)
}

fn paint_pill(painter: &egui::Painter, pos: Pos2, text: &str, bg: Color32) {
    let galley = painter.layout_no_wrap(
        text.to_owned(),
        egui::FontId::proportional(10.0),
        Color32::WHITE,
    );
    let pill_rect = Rect::from_min_size(pos, galley.size() + vec2(8.0, 4.0));
    painter.rect_filled(pill_rect, CornerRadius::same(4), bg);
    painter.galley(Pos2::new(pos.x + 4.0, pos.y + 2.0), galley, Color32::WHITE);
}

fn truncate_label(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}

fn state_color(state: &str) -> Color32 {
    match state {
        "inbox" => Color32::from_rgb(250, 204, 21),
        "wip" => Color32::from_rgb(248, 113, 113),
        "candidate" => Color32::from_rgb(74, 222, 128),
        "testing" => Color32::from_rgb(96, 165, 250),
        "published" => Color32::from_rgb(192, 132, 252),
        "archived" => Color32::from_gray(150),
        _ => Color32::from_gray(180),
    }
}

/// Helper to resolve the ordered list of absolute primary rendition paths for a selection.
pub fn resolve_selected_primary_paths(state: &StudioState) -> Vec<PathBuf> {
    state
        .assets
        .iter()
        .filter(|hit| state.selected_ids.contains(&hit.asset_id))
        .map(|hit| hit.primary_path.clone())
        .collect()
}
