//! All 12 authenticated `/v1/*` REST + `/v1/events` SSE endpoints (PRD §6.4).

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::path::PathBuf;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tl_core::domain::{AgentNote, AssetId, CustomFieldDef, StackId, TagNamespace};
use tl_core::import::{ImportOptions, import_folder};
use tl_core::ops::{
    ConvertFormat, ConvertRequest, CropRequest, OutputMode, ResampleFilter, ResizePreset,
    ResizeRequest, SystemTrash, op_convert, op_crop, op_resize,
};
use tl_core::preview::PreviewTier;
use tl_core::stacks::{
    add_to_stack, create_stack, remove_from_stack, set_stack_cover, write_through_asset,
};
use tl_core::storage::{
    AssetQuery, EntityKind, FieldPredicate, FolderCountSummary, RootRecord, StorageError,
    TaxonomyCount,
};

use crate::coordinator::CoordinatorContext;
use crate::error::DaemonError;
use crate::events::DaemonEventKind;
use crate::server::ServerState;

pub const ASSET_LIST_ALLOWED_FIELDS: &[&str] = &[
    "asset_id",
    "stem",
    "title",
    "folder",
    "path",
    "primary_path",
    "primary_rel_path",
    "sidecar_rel_path",
    "stack_id",
    "variant_label",
    "state",
    "tags",
    "custom_fields",
    "updated_at",
    "snippet",
];

/// Map a `DaemonError` to an HTTP response with structured JSON body.
pub(crate) fn error_response(err: DaemonError) -> Response {
    let status = match &err {
        DaemonError::Unauthorized(_) => StatusCode::UNAUTHORIZED,
        DaemonError::NotFound(_) | DaemonError::Storage(StorageError::NotFound { .. }) => {
            StatusCode::NOT_FOUND
        }
        DaemonError::BadRequest(_)
        | DaemonError::InvalidBindAddress(_)
        | DaemonError::Storage(
            StorageError::InvalidArgument(_)
            | StorageError::InvalidCustomFieldValue(_)
            | StorageError::InvalidRelativePath(_)
            | StorageError::InvalidRootPath(_),
        )
        | DaemonError::Ops(_)
        | DaemonError::Sync(_)
        | DaemonError::Import(_) => StatusCode::BAD_REQUEST,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (
        status,
        Json(json!({
            "error": err.code(),
            "message": err.to_string(),
        })),
    )
        .into_response()
}

// ---------------------------------------------------------------------------
// 2. GET /v1/taxonomy
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaxonomyResponse {
    pub states: Vec<TaxonomyCount>,
    pub collections: Vec<TaxonomyCount>,
    pub user_tags: Vec<TaxonomyCount>,
    pub custom_fields: Vec<CustomFieldDef>,
}

pub(crate) async fn handle_taxonomy(State(state): State<ServerState>) -> Response {
    match state
        .coordinator
        .run(|ctx| {
            let counts = ctx.db.list_taxonomy_counts()?;
            let custom_fields = ctx.db.list_custom_field_defs()?;
            let mut states = Vec::new();
            let mut collections = Vec::new();
            let mut user_tags = Vec::new();
            for item in counts {
                match item.namespace {
                    TagNamespace::State => states.push(item),
                    TagNamespace::Collection => collections.push(item),
                    TagNamespace::User => user_tags.push(item),
                }
            }
            Ok(TaxonomyResponse {
                states,
                collections,
                user_tags,
                custom_fields,
            })
        })
        .await
    {
        Ok(body) => (StatusCode::OK, Json(body)).into_response(),
        Err(err) => error_response(err),
    }
}

// ---------------------------------------------------------------------------
// 3. GET /v1/folders
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FoldersResponse {
    pub roots: Vec<RootRecord>,
    pub folders: Vec<FolderCountSummary>,
}

pub(crate) async fn handle_folders(State(state): State<ServerState>) -> Response {
    match state
        .coordinator
        .run(|ctx| {
            let roots = ctx.db.list_roots()?;
            let folders = ctx.db.list_folder_counts()?;
            Ok(FoldersResponse { roots, folders })
        })
        .await
    {
        Ok(body) => (StatusCode::OK, Json(body)).into_response(),
        Err(err) => error_response(err),
    }
}

// ---------------------------------------------------------------------------
// 4. GET /v1/assets
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
pub struct AssetsQueryParams {
    pub folder: Option<String>,
    pub collection: Option<String>,
    pub state: Option<String>,
    pub tag: Option<String>,
    pub field: Option<String>,
    pub text: Option<String>,
    pub stacks_only: Option<bool>,
    pub limit: Option<usize>,
    pub cursor: Option<usize>,
    pub fields: Option<String>,
}

pub(crate) async fn handle_list_assets(
    State(state): State<ServerState>,
    Query(params): Query<AssetsQueryParams>,
) -> Response {
    let projected_fields: Option<Vec<String>> = if let Some(raw) = &params.fields {
        let mut parsed = Vec::new();
        for token in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            if !ASSET_LIST_ALLOWED_FIELDS.contains(&token) {
                return error_response(DaemonError::BadRequest(format!(
                    "unknown projection field `{token}`"
                )));
            }
            parsed.push(token.to_owned());
        }
        Some(parsed)
    } else {
        None
    };

    let limit = params.limit.unwrap_or(50).clamp(1, 500);
    let offset = params.cursor.unwrap_or(0);

    let mut field_predicates = Vec::new();
    if let Some(raw_fields) = &params.field {
        for expr in raw_fields
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let Some((key, val)) = expr.split_once('=') else {
                return error_response(DaemonError::BadRequest(format!(
                    "field filter expects key=value, got `{expr}`"
                )));
            };
            field_predicates.push(FieldPredicate {
                key: key.trim().to_owned(),
                value: val.trim().to_owned(),
            });
        }
    }

    let query = AssetQuery {
        folder: params.folder,
        collections: split_csv(params.collection.as_deref()),
        states: split_csv(params.state.as_deref()),
        tags: split_csv(params.tag.as_deref()),
        fields: field_predicates,
        text: params.text,
        stacks_only: params.stacks_only.unwrap_or(false),
        limit: offset.saturating_add(limit).saturating_add(1),
        ..Default::default()
    };

    match state
        .coordinator
        .run(move |ctx| {
            let mut hits = ctx.db.query_assets(&query)?;
            let total_returned_window = hits.len();
            let has_more = total_returned_window > offset.saturating_add(limit);
            let page: Vec<_> = hits.drain(..).skip(offset).take(limit).collect();
            let next_cursor = if has_more {
                Some(offset.saturating_add(page.len()))
            } else {
                None
            };
            let mut items = Vec::with_capacity(page.len());
            for hit in page {
                let val = serde_json::to_value(&hit)
                    .map_err(|err| DaemonError::Coordinator(err.to_string()))?;
                let val = match &projected_fields {
                    Some(fields) => project_json_object(val, fields),
                    None => val,
                };
                items.push(val);
            }
            Ok(json!({
                "assets": items,
                "count": items.len(),
                "next_cursor": next_cursor,
            }))
        })
        .await
    {
        Ok(body) => (StatusCode::OK, Json(body)).into_response(),
        Err(err) => error_response(err),
    }
}

// ---------------------------------------------------------------------------
// 5. GET /v1/assets/{id}
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
pub struct AssetDetailParams {
    pub include_notes: Option<bool>,
    pub include_stack: Option<bool>,
}

pub(crate) async fn handle_get_asset(
    State(state): State<ServerState>,
    Path(id): Path<String>,
    Query(params): Query<AssetDetailParams>,
) -> Response {
    let include_notes = params.include_notes.unwrap_or(true);
    let include_stack = params.include_stack.unwrap_or(true);
    match state
        .coordinator
        .run(move |ctx| {
            let asset_id = ctx.db.resolve_asset_id(&id)?;
            let detail = ctx
                .db
                .get_asset_detail(asset_id, include_notes, include_stack)?;
            Ok(detail)
        })
        .await
    {
        Ok(detail) => (StatusCode::OK, Json(detail)).into_response(),
        Err(err) => error_response(err),
    }
}

// ---------------------------------------------------------------------------
// 6. PATCH /v1/assets/{id}  &  7. POST /v1/assets/batch
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TagPatch {
    pub namespace: TagNamespace,
    pub value: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NoteAddition {
    pub author: String,
    pub body: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AssetMutationRequest {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub variant_label: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub add_tags: Vec<TagPatch>,
    #[serde(default)]
    pub remove_tags: Vec<TagPatch>,
    #[serde(default)]
    pub custom_fields: BTreeMap<String, Value>,
    #[serde(default)]
    pub remove_fields: Vec<String>,
    #[serde(default)]
    pub add_notes: Vec<NoteAddition>,
    #[serde(default)]
    pub parent_asset_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchAssetMutationRequest {
    pub asset_ids: Vec<String>,
    #[serde(flatten)]
    pub mutation: AssetMutationRequest,
}

pub(crate) fn apply_asset_mutation_in_ctx(
    ctx: &mut CoordinatorContext<'_>,
    asset_id: AssetId,
    req: &AssetMutationRequest,
) -> Result<tl_core::storage::AssetDetail, DaemonError> {
    if let Some(title) = &req.title {
        ctx.db.set_asset_title(asset_id, Some(title.as_str()))?;
    }
    if let Some(label) = &req.variant_label {
        ctx.db
            .update_stack_member_meta(asset_id, Some(Some(label.as_str())), None)?;
    }
    if let Some(parent_raw) = &req.parent_asset_id {
        if parent_raw.trim().is_empty() {
            ctx.db.set_asset_parent(asset_id, None)?;
        } else {
            let parent_id = ctx.db.resolve_asset_id(parent_raw)?;
            ctx.db.set_asset_parent(asset_id, Some(parent_id))?;
        }
    }
    if let Some(state_name) = &req.state {
        // Replace existing state tags with the new state (single state semantics).
        let existing = ctx.db.get_asset_tags(asset_id)?;
        for old_state in existing.state {
            ctx.db
                .remove_asset_tag(asset_id, TagNamespace::State, &old_state)?;
        }
        if !state_name.trim().is_empty() {
            ctx.db
                .add_asset_tag(asset_id, TagNamespace::State, state_name)?;
        }
    }
    for add in &req.add_tags {
        ctx.db.add_asset_tag(asset_id, add.namespace, &add.value)?;
    }
    for rm in &req.remove_tags {
        ctx.db.remove_asset_tag(asset_id, rm.namespace, &rm.value)?;
    }
    for (key, val) in &req.custom_fields {
        let cf_val: tl_core::domain::CustomFieldValue = serde_json::from_value(val.clone())
            .map_err(|err| {
                DaemonError::BadRequest(format!("invalid custom field value for `{key}`: {err}"))
            })?;
        ctx.db
            .set_custom_field_value(EntityKind::Asset, &asset_id.to_string(), key, &cf_val)?;
    }
    for key in &req.remove_fields {
        ctx.db
            .remove_custom_field_value(EntityKind::Asset, &asset_id.to_string(), key)?;
    }
    for note in &req.add_notes {
        let entry = AgentNote::new(note.author.clone(), note.body.clone());
        ctx.db
            .add_agent_note(EntityKind::Asset, &asset_id.to_string(), &entry)?;
    }

    let _updated_at = write_through_asset(ctx.db, asset_id)?;
    let detail = ctx.db.get_asset_detail(asset_id, true, true)?;
    ctx.record_internal_write(&detail.sidecar_path);
    ctx.mark_dirty();
    ctx.events.publish(
        DaemonEventKind::MetadataUpdated,
        Some(asset_id.to_string()),
        detail.stack_id.map(|s| s.to_string()),
        Some(detail.sidecar_path.display().to_string()),
        Some("asset metadata updated".to_owned()),
    );
    Ok(detail)
}

pub(crate) async fn handle_patch_asset(
    State(state): State<ServerState>,
    Path(id): Path<String>,
    Json(req): Json<AssetMutationRequest>,
) -> Response {
    match state
        .coordinator
        .run(move |ctx| {
            let asset_id = ctx.db.resolve_asset_id(&id)?;
            apply_asset_mutation_in_ctx(ctx, asset_id, &req)
        })
        .await
    {
        Ok(detail) => (StatusCode::OK, Json(detail)).into_response(),
        Err(err) => error_response(err),
    }
}

pub(crate) async fn handle_batch_assets(
    State(state): State<ServerState>,
    Json(req): Json<BatchAssetMutationRequest>,
) -> Response {
    if req.asset_ids.is_empty() {
        return error_response(DaemonError::BadRequest(
            "asset_ids must not be empty".to_owned(),
        ));
    }
    match state
        .coordinator
        .run(move |ctx| {
            let mut updated_ids = Vec::with_capacity(req.asset_ids.len());
            for target in &req.asset_ids {
                let asset_id = ctx.db.resolve_asset_id(target)?;
                let detail = apply_asset_mutation_in_ctx(ctx, asset_id, &req.mutation)?;
                updated_ids.push(detail.asset_id.to_string());
            }
            Ok(json!({
                "updated_count": updated_ids.len(),
                "asset_ids": updated_ids,
            }))
        })
        .await
    {
        Ok(body) => (StatusCode::OK, Json(body)).into_response(),
        Err(err) => error_response(err),
    }
}

// ---------------------------------------------------------------------------
// 8. GET /v1/assets/{id}/preview?tier=grid|medium
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
pub struct PreviewParams {
    pub tier: Option<String>,
}

pub(crate) async fn handle_asset_preview(
    State(state): State<ServerState>,
    Path(id): Path<String>,
    Query(params): Query<PreviewParams>,
) -> Response {
    let tier = match params.tier.as_deref().unwrap_or("grid") {
        "grid" | "512" => PreviewTier::Grid,
        "medium" | "1280" => PreviewTier::Medium,
        other => {
            return error_response(DaemonError::BadRequest(format!(
                "invalid preview tier `{other}`; expected `grid` or `medium`"
            )));
        }
    };

    let target_info = state
        .coordinator
        .run(move |ctx| {
            let asset_id = ctx.db.resolve_asset_id(&id)?;
            let detail = ctx.db.get_asset_detail(asset_id, false, false)?;
            let primary_hash = detail
                .renditions
                .iter()
                .find(|r| r.is_primary)
                .or_else(|| detail.renditions.first())
                .map(|r| r.blake3.as_hex().to_owned());
            Ok((detail.primary_path, primary_hash))
        })
        .await;

    let (source_path, blake3_hex) = match target_info {
        Ok(pair) => pair,
        Err(err) => return error_response(err),
    };

    match state
        .coordinator
        .ensure_preview_bytes(source_path, blake3_hex, tier)
        .await
    {
        Ok((_path, bytes, width, height, cache_hit)) => {
            let mut resp = (StatusCode::OK, bytes).into_response();
            let headers = resp.headers_mut();
            headers.insert(
                header::CONTENT_TYPE,
                header::HeaderValue::from_static("image/webp"),
            );
            if let Ok(val) = header::HeaderValue::from_str(&width.to_string()) {
                headers.insert("x-thumblib-preview-width", val);
            }
            if let Ok(val) = header::HeaderValue::from_str(&height.to_string()) {
                headers.insert("x-thumblib-preview-height", val);
            }
            headers.insert(
                "x-thumblib-cache-hit",
                header::HeaderValue::from_static(if cache_hit { "true" } else { "false" }),
            );
            resp
        }
        Err(err) => error_response(err),
    }
}

// ---------------------------------------------------------------------------
// 9. POST /v1/stacks  &  PATCH /v1/stacks/{id}
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateStackRequest {
    pub asset_ids: Vec<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub cover_asset_id: Option<String>,
    #[serde(default)]
    pub variant_labels: BTreeMap<String, String>,
    #[serde(default)]
    pub parent_links: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PatchStackRequest {
    #[serde(default)]
    pub add_asset_ids: Vec<String>,
    #[serde(default)]
    pub remove_asset_ids: Vec<String>,
    #[serde(default)]
    pub cover_asset_id: Option<String>,
    #[serde(default)]
    pub variant_labels: BTreeMap<String, String>,
    #[serde(default)]
    pub parent_links: BTreeMap<String, String>,
}

pub(crate) async fn handle_create_stack(
    State(state): State<ServerState>,
    Json(req): Json<CreateStackRequest>,
) -> Response {
    match state
        .coordinator
        .run(move |ctx| {
            let mut ids = Vec::with_capacity(req.asset_ids.len());
            for target in &req.asset_ids {
                ids.push(ctx.db.resolve_asset_id(target)?);
            }
            let cover = match &req.cover_asset_id {
                Some(raw) => Some(ctx.db.resolve_asset_id(raw)?),
                None => None,
            };
            let stack = create_stack(
                ctx.db,
                &ids,
                req.title.as_deref(),
                req.slug.as_deref(),
                cover,
            )?;
            for (target, label) in &req.variant_labels {
                let aid = ctx.db.resolve_asset_id(target)?;
                ctx.db
                    .update_stack_member_meta(aid, Some(Some(label.as_str())), None)?;
                let _ = write_through_asset(ctx.db, aid)?;
            }
            for (target, parent_raw) in &req.parent_links {
                let aid = ctx.db.resolve_asset_id(target)?;
                let pid = ctx.db.resolve_asset_id(parent_raw)?;
                ctx.db.set_asset_parent(aid, Some(pid))?;
                let _ = write_through_asset(ctx.db, aid)?;
            }
            let refreshed = ctx.db.get_stack_detail(stack.stack_id)?;
            ctx.mark_dirty();
            ctx.events.publish(
                DaemonEventKind::MetadataUpdated,
                None,
                Some(refreshed.stack_id.to_string()),
                None,
                Some("stack created".to_owned()),
            );
            Ok(refreshed)
        })
        .await
    {
        Ok(stack) => (StatusCode::CREATED, Json(stack)).into_response(),
        Err(err) => error_response(err),
    }
}

pub(crate) async fn handle_patch_stack(
    State(state): State<ServerState>,
    Path(id): Path<String>,
    Json(req): Json<PatchStackRequest>,
) -> Response {
    let stack_id: StackId = match id.parse() {
        Ok(sid) => sid,
        Err(err) => {
            return error_response(DaemonError::BadRequest(format!(
                "invalid stack_id `{id}`: {err}"
            )));
        }
    };
    match state
        .coordinator
        .run(move |ctx| {
            for target in &req.add_asset_ids {
                let aid = ctx.db.resolve_asset_id(target)?;
                add_to_stack(ctx.db, stack_id, &[aid])?;
            }
            let mut dissolved = false;
            for target in &req.remove_asset_ids {
                let aid = ctx.db.resolve_asset_id(target)?;
                let outcome = remove_from_stack(ctx.db, stack_id, aid)?;
                if outcome.is_none() {
                    dissolved = true;
                }
            }
            if !dissolved {
                if let Some(cover_raw) = &req.cover_asset_id {
                    let cover_id = ctx.db.resolve_asset_id(cover_raw)?;
                    set_stack_cover(ctx.db, stack_id, cover_id)?;
                }
                for (target, label) in &req.variant_labels {
                    let aid = ctx.db.resolve_asset_id(target)?;
                    ctx.db
                        .update_stack_member_meta(aid, Some(Some(label.as_str())), None)?;
                    let _ = write_through_asset(ctx.db, aid)?;
                }
                for (target, parent_raw) in &req.parent_links {
                    let aid = ctx.db.resolve_asset_id(target)?;
                    let pid = ctx.db.resolve_asset_id(parent_raw)?;
                    ctx.db.set_asset_parent(aid, Some(pid))?;
                    let _ = write_through_asset(ctx.db, aid)?;
                }
            }
            ctx.mark_dirty();
            ctx.events.publish(
                DaemonEventKind::MetadataUpdated,
                None,
                Some(stack_id.to_string()),
                None,
                Some(if dissolved {
                    "stack dissolved".to_owned()
                } else {
                    "stack updated".to_owned()
                }),
            );
            if dissolved {
                Ok(json!({ "stack_id": stack_id.to_string(), "dissolved": true }))
            } else {
                let detail = ctx.db.get_stack_detail(stack_id)?;
                serde_json::to_value(detail)
                    .map_err(|err| DaemonError::Coordinator(err.to_string()))
            }
        })
        .await
    {
        Ok(body) => (StatusCode::OK, Json(body)).into_response(),
        Err(err) => error_response(err),
    }
}

// ---------------------------------------------------------------------------
// 10. POST /v1/import
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportRequest {
    pub folder: PathBuf,
    #[serde(default)]
    pub parse_xmp: bool,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub register_root: bool,
    #[serde(default)]
    pub root_label: Option<String>,
}

pub(crate) async fn handle_import(
    State(state): State<ServerState>,
    Json(req): Json<ImportRequest>,
) -> Response {
    let coordinator = state.coordinator.clone();
    match state
        .coordinator
        .run(move |ctx| {
            if req.register_root {
                let root =
                    ctx.db
                        .add_root(Some(ctx.paths), &req.folder, req.root_label.as_deref())?;
                coordinator.watch_root(root.abs_path);
            }
            let report = import_folder(
                ctx.db,
                ctx.paths,
                &req.folder,
                ImportOptions {
                    parse_xmp: req.parse_xmp,
                    dry_run: req.dry_run,
                },
            )?;
            if !req.dry_run && report.assets_created > 0 {
                for planned in &report.planned {
                    let sc = if planned.folder.as_str().is_empty() {
                        report.root_path.join(planned.sidecar_rel_path.as_str())
                    } else {
                        report
                            .root_path
                            .join(planned.folder.as_str())
                            .join(planned.sidecar_rel_path.as_str())
                    };
                    ctx.record_internal_write(&sc);
                }
                ctx.mark_dirty();
                ctx.events.publish(
                    DaemonEventKind::AssetAdded,
                    None,
                    None,
                    Some(req.folder.display().to_string()),
                    Some(format!("imported {} assets", report.assets_created)),
                );
            }
            Ok(report)
        })
        .await
    {
        Ok(report) => (StatusCode::OK, Json(report)).into_response(),
        Err(err) => error_response(err),
    }
}

// ---------------------------------------------------------------------------
// 11. POST /v1/ops
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub enum OpsRequest {
    Resize {
        target: String,
        #[serde(default)]
        width: Option<u32>,
        #[serde(default)]
        height: Option<u32>,
        #[serde(default)]
        scale_percent: Option<f32>,
        #[serde(default)]
        preset: Option<String>,
        #[serde(default = "default_true")]
        keep_aspect: bool,
        #[serde(default)]
        filter: Option<String>,
        #[serde(default)]
        output_mode: Option<String>,
        #[serde(default)]
        no_trash: bool,
    },
    Crop {
        target: String,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        #[serde(default)]
        output_mode: Option<String>,
        #[serde(default)]
        no_trash: bool,
    },
    Convert {
        target: String,
        format: String,
        #[serde(default = "default_quality")]
        quality: u8,
        #[serde(default)]
        strip_metadata: bool,
        #[serde(default)]
        max_kb: Option<u32>,
        #[serde(default)]
        output_mode: Option<String>,
        #[serde(default)]
        no_trash: bool,
    },
}

fn default_true() -> bool {
    true
}

fn default_quality() -> u8 {
    85
}

fn parse_output_mode(
    mode: Option<&str>,
    no_trash: bool,
    default_sibling: bool,
) -> Result<OutputMode, DaemonError> {
    match mode {
        None => Ok(if default_sibling {
            OutputMode::SiblingRendition
        } else {
            OutputMode::NewStackVariant
        }),
        Some("sibling") | Some("sibling_rendition") => Ok(OutputMode::SiblingRendition),
        Some("variant") | Some("new_stack_variant") => Ok(OutputMode::NewStackVariant),
        Some("overwrite") => Ok(OutputMode::Overwrite {
            use_trash: !no_trash,
        }),
        Some(other) => Err(DaemonError::BadRequest(format!(
            "unknown output_mode `{other}`; expected `sibling`, `variant`, or `overwrite`"
        ))),
    }
}

pub(crate) async fn handle_ops(
    State(state): State<ServerState>,
    Json(req): Json<OpsRequest>,
) -> Response {
    match state
        .coordinator
        .run(move |ctx| {
            let trash = SystemTrash;
            let result = match req {
                OpsRequest::Resize {
                    target,
                    width,
                    height,
                    scale_percent,
                    preset,
                    keep_aspect,
                    filter,
                    output_mode,
                    no_trash,
                } => {
                    let parsed_preset = match preset {
                        Some(raw) => Some(
                            raw.parse::<ResizePreset>()
                                .map_err(DaemonError::BadRequest)?,
                        ),
                        None => None,
                    };
                    let parsed_filter = match filter {
                        Some(raw) => raw
                            .parse::<ResampleFilter>()
                            .map_err(DaemonError::BadRequest)?,
                        None => ResampleFilter::Lanczos3,
                    };
                    let mode = parse_output_mode(output_mode.as_deref(), no_trash, false)?;
                    let asset_id = ctx.db.resolve_asset_id(&target)?;
                    op_resize(
                        ctx.db,
                        asset_id,
                        &ResizeRequest {
                            width,
                            height,
                            scale_percent,
                            preset: parsed_preset,
                            keep_aspect,
                            filter: parsed_filter,
                            output_mode: mode,
                        },
                        &trash,
                    )?
                }
                OpsRequest::Crop {
                    target,
                    x,
                    y,
                    width,
                    height,
                    output_mode,
                    no_trash,
                } => {
                    let mode = parse_output_mode(output_mode.as_deref(), no_trash, false)?;
                    let asset_id = ctx.db.resolve_asset_id(&target)?;
                    op_crop(
                        ctx.db,
                        asset_id,
                        &CropRequest {
                            x,
                            y,
                            width,
                            height,
                            output_mode: mode,
                        },
                        &trash,
                    )?
                }
                OpsRequest::Convert {
                    target,
                    format,
                    quality,
                    strip_metadata,
                    max_kb,
                    output_mode,
                    no_trash,
                } => {
                    let parsed_format = format
                        .parse::<ConvertFormat>()
                        .map_err(DaemonError::BadRequest)?;
                    let mode = parse_output_mode(output_mode.as_deref(), no_trash, true)?;
                    let asset_id = ctx.db.resolve_asset_id(&target)?;
                    op_convert(
                        ctx.db,
                        asset_id,
                        &ConvertRequest {
                            format: parsed_format,
                            quality,
                            strip_metadata,
                            max_kb,
                            output_mode: mode,
                        },
                        &trash,
                    )?
                }
            };
            ctx.record_internal_write(&result.output_path);
            if let Ok(detail) = ctx
                .db
                .get_asset_detail(result.result_asset_id, false, false)
            {
                ctx.record_internal_write(&detail.sidecar_path);
            }
            ctx.mark_dirty();
            let kind = if result.result_asset_id != result.source_asset_id {
                DaemonEventKind::AssetAdded
            } else {
                DaemonEventKind::MetadataUpdated
            };
            ctx.events.publish(
                kind,
                Some(result.result_asset_id.to_string()),
                result.stack_id.map(|s| s.to_string()),
                Some(result.output_path.display().to_string()),
                Some(format!("op {}", result.operation)),
            );
            Ok(result)
        })
        .await
    {
        Ok(res) => (StatusCode::OK, Json(res)).into_response(),
        Err(err) => error_response(err),
    }
}

// ---------------------------------------------------------------------------
// 12. GET /v1/events (SSE)
// ---------------------------------------------------------------------------

pub(crate) async fn handle_events_sse(
    State(state): State<ServerState>,
) -> Sse<impl tokio_stream::Stream<Item = Result<Event, Infallible>>> {
    let mut rx = state.coordinator.events().subscribe();
    let mut shutdown_rx = state.shutdown_tx.subscribe();
    let (tx, stream_rx) = tokio::sync::mpsc::channel::<Result<Event, Infallible>>(64);
    let _ = tx.try_send(Ok(Event::default().comment("connected")));

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = async {
                    while !*shutdown_rx.borrow() {
                        if shutdown_rx.changed().await.is_err() {
                            break;
                        }
                    }
                } => {
                    break;
                }
                msg = rx.recv() => {
                    match msg {
                        Ok(ev) => {
                            let payload = serde_json::to_string(&ev).unwrap_or_else(|_| "{}".to_owned());
                            let sse_event = Event::default()
                                .id(ev.seq.to_string())
                                .event(ev.kind.as_str())
                                .data(payload);
                            if tx.send(Ok(sse_event)).await.is_err() {
                                break;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
    });

    let stream = tokio_stream::wrappers::ReceiverStream::new(stream_rx);
    Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("keep-alive"),
    )
}

fn split_csv(raw: Option<&str>) -> Vec<String> {
    raw.map(|s| {
        s.split(',')
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(ToOwned::to_owned)
            .collect()
    })
    .unwrap_or_default()
}

fn project_json_object(val: Value, fields: &[String]) -> Value {
    match val {
        Value::Object(mut map) => {
            let mut out = serde_json::Map::with_capacity(fields.len());
            for key in fields {
                if let Some(v) = map.remove(key) {
                    out.insert(key.clone(), v);
                }
            }
            Value::Object(out)
        }
        other => other,
    }
}
