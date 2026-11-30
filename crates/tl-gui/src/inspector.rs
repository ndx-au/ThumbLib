//! Collapsible RHS Inspector Panel: single-asset and multi-select (`Mixed`) batch editing,
//! renditions + primary star, typed taxonomy chips, stack reorder/label/cover + clickable remix
//! lineage, chronological editable agent/creator notes, and user-defined typed custom fields.

use std::collections::{BTreeMap, BTreeSet};

use egui::{Color32, RichText, ScrollArea, Ui};
use tl_core::domain::{
    AssetId, CustomFieldDef, CustomFieldType, CustomFieldValue, NoteId, TagNamespace,
};
use tl_core::storage::AssetDetail;

use crate::bridge::EngineBridge;
use crate::state::{StudioCommand, StudioState};

pub const DEFAULT_STATES: &[&str] = &[
    "inbox",
    "wip",
    "candidate",
    "testing",
    "published",
    "archived",
];

/// Represents a field value aggregated across 1 or more selected assets.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum InspectorFieldState<T> {
    #[default]
    Unset,
    Uniform(T),
    Mixed,
}

/// Pure-data snapshot powering the RHS Inspector Panel for single or multi-selection.
#[derive(Debug, Clone, Default)]
pub struct InspectorSnapshot {
    pub selected_ids: Vec<AssetId>,
    pub primary_detail: Option<AssetDetail>,
    pub parent_lineage: Option<(AssetId, String)>,
    pub derived_lineage: Vec<(AssetId, String)>,
    pub state: InspectorFieldState<String>,
    pub common_collections: Vec<String>,
    pub partial_collections: Vec<String>,
    pub common_user_tags: Vec<String>,
    pub partial_user_tags: Vec<String>,
    pub custom_field_defs: Vec<CustomFieldDef>,
    pub custom_field_values: BTreeMap<String, InspectorFieldState<CustomFieldValue>>,
}

/// Pure-data draft inputs held by the RHS Inspector UI while the user types.
#[derive(Debug, Clone)]
pub struct InspectorDrafts {
    pub new_collection: String,
    pub new_user_tag: String,
    pub new_note_author: String,
    pub new_note_body: String,
    pub editing_note_id: Option<NoteId>,
    pub editing_note_body: String,
    pub variant_labels: BTreeMap<AssetId, String>,
    pub field_inputs: BTreeMap<String, String>,
    pub add_field_open: bool,
    pub new_field_key: String,
    pub new_field_label: String,
    pub new_field_type: CustomFieldType,
    pub new_field_options: String,
}

impl Default for InspectorDrafts {
    fn default() -> Self {
        Self {
            new_collection: String::new(),
            new_user_tag: String::new(),
            new_note_author: String::new(),
            new_note_body: String::new(),
            editing_note_id: None,
            editing_note_body: String::new(),
            variant_labels: BTreeMap::new(),
            field_inputs: BTreeMap::new(),
            add_field_open: false,
            new_field_key: String::new(),
            new_field_label: String::new(),
            new_field_type: CustomFieldType::Text,
            new_field_options: String::new(),
        }
    }
}

impl InspectorDrafts {
    pub fn sync_from_snapshot(&mut self, snap: &InspectorSnapshot) {
        self.field_inputs.clear();
        for def in &snap.custom_field_defs {
            let text = match snap.custom_field_values.get(&def.key) {
                Some(InspectorFieldState::Uniform(val)) => format_field_value(val),
                _ => String::new(),
            };
            self.field_inputs.insert(def.key.clone(), text);
        }
        self.variant_labels.clear();
        if let Some(stack) = snap.primary_detail.as_ref().and_then(|d| d.stack.as_ref()) {
            for m in &stack.members {
                self.variant_labels
                    .insert(m.asset_id, m.variant_label.clone().unwrap_or_default());
            }
        }
    }
}

/// Build an [`InspectorSnapshot`] across `selected_ids` from `bridge`.
pub fn build_inspector_snapshot(
    bridge: &EngineBridge,
    selected_ids: &[AssetId],
) -> Result<InspectorSnapshot, String> {
    let custom_field_defs = bridge
        .db()
        .list_custom_field_defs()
        .map_err(|e| e.to_string())?;
    if selected_ids.is_empty() {
        return Ok(InspectorSnapshot {
            custom_field_defs,
            ..InspectorSnapshot::default()
        });
    }

    let mut details = Vec::with_capacity(selected_ids.len());
    let single = selected_ids.len() == 1;
    for &id in selected_ids {
        let d = bridge
            .db()
            .get_asset_detail(id, single, single)
            .map_err(|e| e.to_string())?;
        details.push(d);
    }

    // Aggregate State across selection.
    let mut state_agg: Option<Option<&str>> = None;
    let mut state_mixed = false;
    for d in &details {
        let s = d.state.as_deref();
        match state_agg {
            None => state_agg = Some(s),
            Some(prev) if prev != s => state_mixed = true,
            _ => {}
        }
    }
    let state = if state_mixed {
        InspectorFieldState::Mixed
    } else {
        match state_agg.flatten() {
            Some(s) => InspectorFieldState::Uniform(s.to_owned()),
            None => InspectorFieldState::Unset,
        }
    };

    // Aggregate Collections & User Tags into common vs partial (Mixed).
    let (common_collections, partial_collections) =
        partition_tags(&details, |d| &d.tags.collection);
    let (common_user_tags, partial_user_tags) = partition_tags(&details, |d| &d.tags.user);

    // Aggregate Custom Field values across selection.
    let mut custom_field_values = BTreeMap::new();
    for def in &custom_field_defs {
        let mut agg: Option<Option<&CustomFieldValue>> = None;
        let mut mixed = false;
        for d in &details {
            let val = d.custom_fields.get(&def.key);
            match agg {
                None => agg = Some(val),
                Some(prev) if prev != val => mixed = true,
                _ => {}
            }
        }
        let field_state = if mixed {
            InspectorFieldState::Mixed
        } else {
            match agg.flatten() {
                Some(v) => InspectorFieldState::Uniform(v.clone()),
                None => InspectorFieldState::Unset,
            }
        };
        custom_field_values.insert(def.key.clone(), field_state);
    }

    let (primary_detail, parent_lineage, derived_lineage) = if single {
        let detail = details.into_iter().next();
        let parent_lineage = detail.as_ref().and_then(|d| {
            let pid = d.parent_asset_id?;
            let pdetail = bridge.db().get_asset_detail(pid, false, false).ok()?;
            Some((pid, pdetail.stem))
        });
        let derived_lineage = detail
            .as_ref()
            .and_then(|d| bridge.db().list_derived_assets(d.asset_id).ok())
            .unwrap_or_default();
        (detail, parent_lineage, derived_lineage)
    } else {
        (None, None, Vec::new())
    };

    Ok(InspectorSnapshot {
        selected_ids: selected_ids.to_vec(),
        primary_detail,
        parent_lineage,
        derived_lineage,
        state,
        common_collections,
        partial_collections,
        common_user_tags,
        partial_user_tags,
        custom_field_defs,
        custom_field_values,
    })
}

fn partition_tags<F>(details: &[AssetDetail], extract: F) -> (Vec<String>, Vec<String>)
where
    F: Fn(&AssetDetail) -> &Vec<String>,
{
    let mut all: BTreeSet<String> = BTreeSet::new();
    for d in details {
        for tag in extract(d) {
            all.insert(tag.clone());
        }
    }
    let mut common = Vec::new();
    let mut partial = Vec::new();
    for tag in all {
        if details.iter().all(|d| extract(d).contains(&tag)) {
            common.push(tag);
        } else {
            partial.push(tag);
        }
    }
    (common, partial)
}

/// Strictly parse and validate a raw text input against a [`CustomFieldDef`] before persistence.
pub fn parse_and_validate_custom_field_input(
    def: &CustomFieldDef,
    raw: &str,
) -> Result<CustomFieldValue, String> {
    let trimmed = raw.trim();
    match def.field_type {
        CustomFieldType::Text | CustomFieldType::MultilineText => {
            Ok(CustomFieldValue::Text(raw.to_owned()))
        }
        CustomFieldType::Number => {
            let n: f64 = trimmed.parse().map_err(|_| {
                format!(
                    "Field {:?} requires a valid number (got {:?})",
                    def.label, raw
                )
            })?;
            if !n.is_finite() {
                return Err(format!("Field {:?} must be a finite number", def.label));
            }
            let num = if n.fract() == 0.0 && n >= i64::MIN as f64 && n <= i64::MAX as f64 {
                serde_json::Number::from(n as i64)
            } else {
                serde_json::Number::from_f64(n)
                    .ok_or_else(|| format!("Field {:?} number out of range", def.label))?
            };
            Ok(CustomFieldValue::Number(num))
        }
        CustomFieldType::Boolean => match trimmed.to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" => Ok(CustomFieldValue::Boolean(true)),
            "false" | "0" | "no" => Ok(CustomFieldValue::Boolean(false)),
            _ => Err(format!(
                "Field {:?} requires a boolean (true/false), got {:?}",
                def.label, raw
            )),
        },
        CustomFieldType::SingleSelect => {
            if !def.options.iter().any(|opt| opt == trimmed) {
                return Err(format!(
                    "Field {:?} expects one of {:?}, got {:?}",
                    def.label, def.options, trimmed
                ));
            }
            Ok(CustomFieldValue::Text(trimmed.to_owned()))
        }
        CustomFieldType::Date => {
            if !is_valid_iso_date(trimmed) {
                return Err(format!(
                    "Field {:?} requires YYYY-MM-DD date format, got {:?}",
                    def.label, raw
                ));
            }
            Ok(CustomFieldValue::Text(trimmed.to_owned()))
        }
        CustomFieldType::Url => {
            let valid = (trimmed.starts_with("http://") || trimmed.starts_with("https://"))
                && trimmed.len() > 10
                && !trimmed.contains(char::is_whitespace);
            if !valid {
                return Err(format!(
                    "Field {:?} requires a valid http(s):// URL, got {:?}",
                    def.label, raw
                ));
            }
            Ok(CustomFieldValue::Text(trimmed.to_owned()))
        }
    }
}

fn is_valid_iso_date(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    if parts.len() != 3 || parts[0].len() != 4 || parts[1].len() != 2 || parts[2].len() != 2 {
        return false;
    }
    let Ok(year) = parts[0].parse::<u32>() else {
        return false;
    };
    let Ok(month) = parts[1].parse::<u32>() else {
        return false;
    };
    let Ok(day) = parts[2].parse::<u32>() else {
        return false;
    };
    (1900..=2999).contains(&year) && (1..=12).contains(&month) && (1..=31).contains(&day)
}

pub fn format_field_value(val: &CustomFieldValue) -> String {
    match val {
        CustomFieldValue::Text(s) => s.clone(),
        CustomFieldValue::Number(n) => n.to_string(),
        CustomFieldValue::Boolean(b) => b.to_string(),
    }
}

/// Render the collapsible RHS Inspector Panel contents.
pub fn show_inspector_contents(
    ui: &mut Ui,
    state: &mut StudioState,
    commands: &mut Vec<StudioCommand>,
) {
    ui.heading("Inspector");
    ui.separator();

    let count = state.inspector_snapshot.selected_ids.len();
    if count == 0 {
        ui.label(RichText::new("Select an asset to inspect metadata.").weak());
        return;
    }

    if count > 1 {
        ui.label(
            RichText::new(format!("Batch editing {count} selected assets"))
                .strong()
                .color(Color32::from_rgb(96, 165, 250)),
        );
        ui.separator();
    } else if let Some(&asset_id) = state.inspector_snapshot.selected_ids.first() {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Quick Ops:").strong());
            if ui.button("Resize").clicked() {
                commands.push(StudioCommand::OpenQuickOp {
                    asset_id,
                    kind: crate::ops_ui::QuickOpKind::Resize,
                });
            }
            if ui.button("Crop").clicked() {
                commands.push(StudioCommand::OpenQuickOp {
                    asset_id,
                    kind: crate::ops_ui::QuickOpKind::Crop,
                });
            }
            if ui.button("Convert").clicked() {
                commands.push(StudioCommand::OpenQuickOp {
                    asset_id,
                    kind: crate::ops_ui::QuickOpKind::Convert,
                });
            }
            if ui.button("Edit Externally").clicked() {
                commands.push(StudioCommand::EditExternally(asset_id));
            }
        });
        ui.separator();
    }

    ScrollArea::vertical()
        .id_salt("tl_inspector_scroll")
        .show(ui, |ui| {
            // Section 1: Asset Summary & Renditions (single selection).
            if let Some(detail) = state.inspector_snapshot.primary_detail.clone() {
                show_summary_and_renditions(ui, &detail, commands);
                ui.separator();
            }

            // Section 2: Typed Taxonomy Editor (single + multi-select Mixed).
            show_taxonomy_editor(ui, state, commands);
            ui.separator();

            // Section 3: Stack & Remix Lineage (single selection).
            if let Some(detail) = state.inspector_snapshot.primary_detail.clone() {
                show_stack_and_lineage(ui, &detail, state, commands);
                ui.separator();
            }

            // Section 4: Agent & Creator Notes (single selection).
            if let Some(detail) = state.inspector_snapshot.primary_detail.clone() {
                show_notes_section(ui, &detail, state, commands);
                ui.separator();
            }

            // Section 5: User-Defined Custom Fields (single + batch Mixed).
            show_custom_fields_section(ui, state, commands);
        });
}

fn show_summary_and_renditions(
    ui: &mut Ui,
    detail: &AssetDetail,
    commands: &mut Vec<StudioCommand>,
) {
    ui.label(RichText::new("ASSET SUMMARY").small().strong());
    ui.label(RichText::new(detail.title.as_deref().unwrap_or(&detail.stem)).strong());
    ui.label(
        RichText::new(detail.primary_path.to_string_lossy().as_ref())
            .small()
            .weak(),
    );

    if let Some(primary) = detail
        .renditions
        .iter()
        .find(|r| r.is_primary)
        .or_else(|| detail.renditions.first())
    {
        let dims = match (primary.width, primary.height) {
            (Some(w), Some(h)) => {
                let ratio = w.get() as f32 / h.get() as f32;
                format!("{}x{} ({ratio:.2}:1)", w.get(), h.get())
            }
            _ => "Unknown dims".to_owned(),
        };
        let kb = primary.bytes as f64 / 1000.0;
        ui.label(RichText::new(format!("{dims} | {kb:.1} KB")).small());
    }

    ui.add_space(4.0);
    ui.label(
        RichText::new(format!("Renditions ({})", detail.renditions.len()))
            .small()
            .strong(),
    );
    for ren in &detail.renditions {
        ui.horizontal(|ui| {
            let star = if ren.is_primary { "★" } else { "☆" };
            if ui.small_button(star).clicked() && !ren.is_primary {
                commands.push(StudioCommand::InspectorSetPrimaryRendition {
                    asset_id: detail.asset_id,
                    filename: ren.filename.as_str().to_owned(),
                });
            }
            ui.label(format!("{} ({:?})", ren.filename.as_str(), ren.format));
        });
    }
}

fn show_taxonomy_editor(ui: &mut Ui, state: &mut StudioState, commands: &mut Vec<StudioCommand>) {
    ui.label(RichText::new("TAXONOMY").small().strong());

    // State dropdown with Mixed indicator.
    let state_label = match &state.inspector_snapshot.state {
        InspectorFieldState::Uniform(s) => s.clone(),
        InspectorFieldState::Mixed => "Mixed".to_owned(),
        InspectorFieldState::Unset => "(Unassigned)".to_owned(),
    };
    ui.horizontal(|ui| {
        ui.label("State:");
        egui::ComboBox::from_id_salt("tl_inspector_state")
            .selected_text(state_label)
            .show_ui(ui, |ui| {
                if ui.selectable_label(false, "(Unassigned)").clicked() {
                    commands.push(StudioCommand::InspectorBatchSetState(None));
                }
                for &st in DEFAULT_STATES {
                    if ui.selectable_label(false, st).clicked() {
                        commands.push(StudioCommand::InspectorBatchSetState(Some(st.to_owned())));
                    }
                }
            });
    });

    // Collections chips + add input.
    ui.label(RichText::new("Collections").small());
    let common_cols = state.inspector_snapshot.common_collections.clone();
    let partial_cols = state.inspector_snapshot.partial_collections.clone();
    ui.horizontal_wrapped(|ui| {
        for col in common_cols {
            if ui.small_button(format!("#{col} ×")).clicked() {
                commands.push(StudioCommand::InspectorBatchRemoveTag {
                    namespace: TagNamespace::Collection,
                    name: col,
                });
            }
        }
        for col in partial_cols {
            if ui.small_button(format!("#{col} (Mixed) ×")).clicked() {
                commands.push(StudioCommand::InspectorBatchRemoveTag {
                    namespace: TagNamespace::Collection,
                    name: col,
                });
            }
        }
    });
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut state.inspector_drafts.new_collection)
                .hint_text("Add collection...")
                .desired_width(140.0),
        );
        if ui.small_button("+").clicked() {
            let name = state.inspector_drafts.new_collection.trim().to_owned();
            if !name.is_empty() {
                state.inspector_drafts.new_collection.clear();
                commands.push(StudioCommand::InspectorBatchAddTag {
                    namespace: TagNamespace::Collection,
                    name,
                });
            }
        }
    });

    // User Tags chips + add input.
    ui.label(RichText::new("User Tags").small());
    let common_tags = state.inspector_snapshot.common_user_tags.clone();
    let partial_tags = state.inspector_snapshot.partial_user_tags.clone();
    ui.horizontal_wrapped(|ui| {
        for tag in common_tags {
            if ui.small_button(format!("{tag} ×")).clicked() {
                commands.push(StudioCommand::InspectorBatchRemoveTag {
                    namespace: TagNamespace::User,
                    name: tag,
                });
            }
        }
        for tag in partial_tags {
            if ui.small_button(format!("{tag} (Mixed) ×")).clicked() {
                commands.push(StudioCommand::InspectorBatchRemoveTag {
                    namespace: TagNamespace::User,
                    name: tag,
                });
            }
        }
    });
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut state.inspector_drafts.new_user_tag)
                .hint_text("Add tag...")
                .desired_width(140.0),
        );
        if ui.small_button("+").clicked() {
            let name = state.inspector_drafts.new_user_tag.trim().to_owned();
            if !name.is_empty() {
                state.inspector_drafts.new_user_tag.clear();
                commands.push(StudioCommand::InspectorBatchAddTag {
                    namespace: TagNamespace::User,
                    name,
                });
            }
        }
    });
}

fn show_stack_and_lineage(
    ui: &mut Ui,
    detail: &AssetDetail,
    state: &mut StudioState,
    commands: &mut Vec<StudioCommand>,
) {
    if let Some(stack) = &detail.stack {
        ui.label(
            RichText::new(format!("STACK: {} ({})", stack.title, stack.members.len()))
                .small()
                .strong(),
        );
        for (idx, member) in stack.members.iter().enumerate() {
            let is_cover = stack.cover_asset_id == Some(member.asset_id);
            ui.horizontal(|ui| {
                let cover_icon = if is_cover { "★" } else { "☆" };
                if ui.small_button(cover_icon).clicked() && !is_cover {
                    commands.push(StudioCommand::SetStackCover(member.asset_id));
                }
                if ui
                    .add_enabled(idx > 0, egui::Button::new("↑").small())
                    .clicked()
                {
                    commands.push(StudioCommand::InspectorReorderStackMember {
                        asset_id: member.asset_id,
                        delta: -1,
                    });
                }
                if ui
                    .add_enabled(
                        idx + 1 < stack.members.len(),
                        egui::Button::new("↓").small(),
                    )
                    .clicked()
                {
                    commands.push(StudioCommand::InspectorReorderStackMember {
                        asset_id: member.asset_id,
                        delta: 1,
                    });
                }
                let draft = state
                    .inspector_drafts
                    .variant_labels
                    .entry(member.asset_id)
                    .or_insert_with(|| member.variant_label.clone().unwrap_or_default());
                let resp = ui.add(
                    egui::TextEdit::singleline(draft)
                        .hint_text(&member.stem)
                        .desired_width(110.0),
                );
                if resp.lost_focus() {
                    commands.push(StudioCommand::InspectorSetVariantLabel {
                        asset_id: member.asset_id,
                        label: draft.clone(),
                    });
                }
            });
        }
    }

    // Clickable remix lineage (parent + derived descendants).
    if let Some((parent_id, parent_stem)) = state.inspector_snapshot.parent_lineage.clone() {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Derived from:").small().weak());
            if ui.link(&parent_stem).clicked() {
                commands.push(StudioCommand::SelectSingleAsset(parent_id));
            }
        });
    }
    if !state.inspector_snapshot.derived_lineage.is_empty() {
        ui.label(RichText::new("Remixes / Descendants:").small().weak());
        let children = state.inspector_snapshot.derived_lineage.clone();
        for (child_id, child_stem) in children {
            if ui.link(&child_stem).clicked() {
                commands.push(StudioCommand::SelectSingleAsset(child_id));
            }
        }
    }
}

fn show_notes_section(
    ui: &mut Ui,
    detail: &AssetDetail,
    state: &mut StudioState,
    commands: &mut Vec<StudioCommand>,
) {
    ui.label(RichText::new("AGENT & CREATOR NOTES").small().strong());
    let notes = detail.agent_notes.as_deref().unwrap_or(&[]);
    if notes.is_empty() {
        ui.label(RichText::new("No notes yet.").weak().small());
    } else {
        for note in notes {
            let is_editing = state.inspector_drafts.editing_note_id == Some(note.id);
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&note.author).small().strong());
                    ui.label(
                        RichText::new(note.created_at.format("%Y-%m-%d %H:%M").to_string())
                            .small()
                            .weak(),
                    );
                });
                if is_editing {
                    ui.text_edit_multiline(&mut state.inspector_drafts.editing_note_body);
                    ui.horizontal(|ui| {
                        if ui.small_button("Save").clicked() {
                            let body = state.inspector_drafts.editing_note_body.clone();
                            state.inspector_drafts.editing_note_id = None;
                            commands.push(StudioCommand::InspectorEditNote {
                                asset_id: detail.asset_id,
                                note_id: note.id,
                                new_body: body,
                            });
                        }
                        if ui.small_button("Cancel").clicked() {
                            state.inspector_drafts.editing_note_id = None;
                        }
                    });
                } else {
                    ui.label(&note.body);
                    if ui.small_button("Edit").clicked() {
                        state.inspector_drafts.editing_note_id = Some(note.id);
                        state.inspector_drafts.editing_note_body = note.body.clone();
                    }
                }
            });
        }
    }

    ui.add_space(4.0);
    ui.add(
        egui::TextEdit::multiline(&mut state.inspector_drafts.new_note_body)
            .desired_rows(2)
            .hint_text("Leave a note for creator or next agent run..."),
    );
    if ui.small_button("Add Note").clicked() {
        let body = state.inspector_drafts.new_note_body.trim().to_owned();
        if !body.is_empty() {
            let author = if state.inspector_drafts.new_note_author.trim().is_empty() {
                "user".to_owned()
            } else {
                state.inspector_drafts.new_note_author.trim().to_owned()
            };
            state.inspector_drafts.new_note_body.clear();
            commands.push(StudioCommand::InspectorAddNote {
                asset_id: detail.asset_id,
                author,
                body,
            });
        }
    }
}

fn show_custom_fields_section(
    ui: &mut Ui,
    state: &mut StudioState,
    commands: &mut Vec<StudioCommand>,
) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("CUSTOM FIELDS").small().strong());
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.small_button("+ Add Field").clicked() {
                state.inspector_drafts.add_field_open = !state.inspector_drafts.add_field_open;
            }
        });
    });

    if state.inspector_drafts.add_field_open {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.add(
                egui::TextEdit::singleline(&mut state.inspector_drafts.new_field_key)
                    .hint_text("key (e.g. ctr_percent)"),
            );
            ui.add(
                egui::TextEdit::singleline(&mut state.inspector_drafts.new_field_label)
                    .hint_text("Label (e.g. CTR %)"),
            );
            let mut ft = state.inspector_drafts.new_field_type;
            egui::ComboBox::from_id_salt("tl_new_field_type")
                .selected_text(format!("{ft:?}"))
                .show_ui(ui, |ui| {
                    for opt in [
                        CustomFieldType::Text,
                        CustomFieldType::MultilineText,
                        CustomFieldType::Number,
                        CustomFieldType::Boolean,
                        CustomFieldType::SingleSelect,
                        CustomFieldType::Date,
                        CustomFieldType::Url,
                    ] {
                        ui.selectable_value(&mut ft, opt, format!("{opt:?}"));
                    }
                });
            state.inspector_drafts.new_field_type = ft;
            if ft == CustomFieldType::SingleSelect {
                ui.add(
                    egui::TextEdit::singleline(&mut state.inspector_drafts.new_field_options)
                        .hint_text("Options (comma-separated)"),
                );
            }
            if ui.small_button("Create Field").clicked() {
                let key = state.inspector_drafts.new_field_key.trim().to_owned();
                let label = if state.inspector_drafts.new_field_label.trim().is_empty() {
                    key.clone()
                } else {
                    state.inspector_drafts.new_field_label.trim().to_owned()
                };
                let options: Vec<String> = state
                    .inspector_drafts
                    .new_field_options
                    .split(',')
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .collect();
                if !key.is_empty() {
                    commands.push(StudioCommand::InspectorDefineCustomField(CustomFieldDef {
                        key,
                        label,
                        field_type: ft,
                        options,
                        sort_order: state.inspector_snapshot.custom_field_defs.len() as i32,
                    }));
                    state.inspector_drafts.new_field_key.clear();
                    state.inspector_drafts.new_field_label.clear();
                    state.inspector_drafts.new_field_options.clear();
                    state.inspector_drafts.add_field_open = false;
                }
            }
        });
    }

    let defs = state.inspector_snapshot.custom_field_defs.clone();
    for def in defs {
        let field_state = state
            .inspector_snapshot
            .custom_field_values
            .get(&def.key)
            .cloned()
            .unwrap_or(InspectorFieldState::Unset);
        let is_mixed = matches!(field_state, InspectorFieldState::Mixed);
        ui.horizontal(|ui| {
            ui.label(RichText::new(&def.label).small().strong());
            if is_mixed {
                ui.label(RichText::new("(Mixed)").small().weak());
            }
        });

        match def.field_type {
            CustomFieldType::Boolean => {
                let mut val = matches!(
                    field_state,
                    InspectorFieldState::Uniform(CustomFieldValue::Boolean(true))
                );
                if ui.checkbox(&mut val, "").changed() {
                    commands.push(StudioCommand::InspectorBatchSetCustomField {
                        key: def.key.clone(),
                        raw_value: val.to_string(),
                    });
                }
            }
            CustomFieldType::SingleSelect => {
                let selected_text = match &field_state {
                    InspectorFieldState::Uniform(v) => format_field_value(v),
                    InspectorFieldState::Mixed => "Mixed".to_owned(),
                    InspectorFieldState::Unset => "(Select)".to_owned(),
                };
                egui::ComboBox::from_id_salt(format!("tl_cf_{}", def.key))
                    .selected_text(selected_text)
                    .show_ui(ui, |ui| {
                        for opt in &def.options {
                            if ui.selectable_label(false, opt).clicked() {
                                commands.push(StudioCommand::InspectorBatchSetCustomField {
                                    key: def.key.clone(),
                                    raw_value: opt.clone(),
                                });
                            }
                        }
                    });
            }
            CustomFieldType::MultilineText => {
                let buf = state
                    .inspector_drafts
                    .field_inputs
                    .entry(def.key.clone())
                    .or_default();
                let resp = ui.add(egui::TextEdit::multiline(buf).desired_rows(2));
                if resp.lost_focus() {
                    commands.push(StudioCommand::InspectorBatchSetCustomField {
                        key: def.key.clone(),
                        raw_value: buf.clone(),
                    });
                }
            }
            _ => {
                let buf = state
                    .inspector_drafts
                    .field_inputs
                    .entry(def.key.clone())
                    .or_default();
                let hint = if is_mixed { "Mixed" } else { "" };
                let resp = ui.add(egui::TextEdit::singleline(buf).hint_text(hint));
                if resp.lost_focus() {
                    commands.push(StudioCommand::InspectorBatchSetCustomField {
                        key: def.key.clone(),
                        raw_value: buf.clone(),
                    });
                }
            }
        }
    }
}
