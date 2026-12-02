//! Shared MCP tool backends: in-process coordinator, HTTP daemon proxy, or direct SQLite WAL.

use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Value, json};
use tl_core::config::{AppConfig, AppPaths};
use tl_core::domain::{AgentNote, AssetId, CustomFieldValue, StackId, TagNamespace};
use tl_core::import::{ImportOptions, import_folder};
use tl_core::ops::{
    ConvertFormat, ConvertRequest, CropRequest, OutputMode, ResampleFilter, ResizePreset,
    ResizeRequest, SystemTrash, op_convert, op_crop, op_resize,
};
use tl_core::preview::{DiskPreviewCache, PreviewTier, hash_file_blake3};
use tl_core::stacks::{
    add_to_stack, create_stack, remove_from_stack, set_stack_cover, write_through_asset,
};
use tl_core::storage::{AssetQuery, EntityKind, FieldPredicate, LibraryDb, StorageError};
use tokio::sync::Semaphore;

use crate::api::{
    AssetMutationRequest, BatchAssetMutationRequest, CreateStackRequest, ImportRequest,
    NoteAddition, OpsRequest, PatchStackRequest, apply_asset_mutation_in_ctx,
};
use crate::client::DaemonClient;
use crate::coordinator::DbCoordinator;
use crate::error::DaemonError;
use crate::events::DaemonEventKind;

/// How MCP tools reach ThumbLib storage.
#[derive(Clone)]
pub enum McpBackend {
    /// Daemon-hosted MCP route using the live single-writer coordinator.
    Coordinator(DbCoordinator),
    /// `tl mcp` proxying to a running daemon over authenticated HTTP/IPC.
    Daemon(DaemonClient),
    /// Standalone SQLite WAL fallback when no daemon is running.
    Local(Arc<Mutex<LocalWalState>>),
}

pub struct LocalWalState {
    pub paths: AppPaths,
    pub db: LibraryDb,
    pub preview_cache: DiskPreviewCache,
}

impl McpBackend {
    /// Prefer a live daemon; otherwise open SQLite WAL directly.
    pub fn discover_or_local(paths: AppPaths) -> Result<Self, DaemonError> {
        if let Some(client) = DaemonClient::discover(&paths) {
            return Ok(Self::Daemon(client));
        }
        let config = AppConfig::load_or_create(&paths)?;
        let mut paths = paths;
        paths.apply_cache_settings(&config);
        let db = LibraryDb::open(&paths)?;
        let preview_cache =
            DiskPreviewCache::new(paths.preview_cache.clone(), config.cache.quota_bytes);
        Ok(Self::Local(Arc::new(Mutex::new(LocalWalState {
            paths,
            db,
            preview_cache,
        }))))
    }

    pub fn mode_label(&self) -> &'static str {
        match self {
            Self::Coordinator(_) => "coordinator",
            Self::Daemon(_) => "daemon_proxy",
            Self::Local(_) => "sqlite_wal",
        }
    }

    pub async fn library_overview(&self) -> Result<Value, DaemonError> {
        match self {
            Self::Coordinator(coord) => coord.run(|ctx| Ok(build_library_overview(ctx.db)?)).await,
            Self::Daemon(client) => {
                proxy_call(client, move |client| {
                    let taxonomy = client.taxonomy()?;
                    let folders = client.folders()?;
                    Ok(json!({
                        "roots": folders.roots.iter().map(|r| json!({
                            "id": r.id.to_string(),
                            "label": r.label,
                            "path": r.abs_path.display().to_string(),
                        })).collect::<Vec<_>>(),
                        "folders": folders.folders.iter().map(|f| json!({
                            "root_id": f.root_id.to_string(),
                            "path": f.rel_path.as_str(),
                            "direct": f.direct_count,
                            "recursive": f.recursive_count,
                        })).collect::<Vec<_>>(),
                        "states": taxonomy.states.iter().map(|t| json!({
                            "name": t.name, "n": t.count
                        })).collect::<Vec<_>>(),
                        "collections": taxonomy.collections.iter().map(|t| json!({
                            "name": t.name, "n": t.count
                        })).collect::<Vec<_>>(),
                        "tags": taxonomy.user_tags.iter().map(|t| json!({
                            "name": t.name, "n": t.count
                        })).collect::<Vec<_>>(),
                        "fields": taxonomy.custom_fields.iter().map(|f| json!({
                            "key": f.key,
                            "type": format!("{:?}", f.field_type).to_ascii_lowercase(),
                        })).collect::<Vec<_>>(),
                    }))
                })
                .await
            }
            Self::Local(local) => {
                let guard = lock_local(local)?;
                Ok(build_library_overview(&guard.db)?)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn search_assets(
        &self,
        folder: Option<String>,
        collection: Option<String>,
        state: Option<String>,
        tag: Option<String>,
        field: Option<String>,
        text: Option<String>,
        stacks_only: bool,
        limit: usize,
        cursor: Option<usize>,
    ) -> Result<Value, DaemonError> {
        let limit = limit.clamp(1, 100);
        let offset = cursor.unwrap_or(0);
        match self {
            Self::Coordinator(coord) => {
                coord
                    .run(move |ctx| {
                        query_assets_page(
                            ctx.db,
                            folder,
                            collection,
                            state,
                            tag,
                            field,
                            text,
                            stacks_only,
                            limit,
                            offset,
                        )
                    })
                    .await
            }
            Self::Daemon(client) => {
                proxy_call(client, move |client| {
                    let mut qs = vec![
                        format!("limit={limit}"),
                        format!("offset={offset}"),
                        "fields=asset_id,primary_path,stack_id,state,tags,snippet".to_owned(),
                    ];
                    if let Some(f) = folder {
                        qs.push(format!("folder={}", crate::client::url_encode(&f)));
                    }
                    if let Some(c) = collection {
                        qs.push(format!("collection={}", crate::client::url_encode(&c)));
                    }
                    if let Some(s) = state {
                        qs.push(format!("state={}", crate::client::url_encode(&s)));
                    }
                    if let Some(t) = tag {
                        qs.push(format!("tag={}", crate::client::url_encode(&t)));
                    }
                    if let Some(f) = field {
                        qs.push(format!("field={}", crate::client::url_encode(&f)));
                    }
                    if let Some(t) = text {
                        qs.push(format!("text={}", crate::client::url_encode(&t)));
                    }
                    if stacks_only {
                        qs.push("stacks_only=true".to_owned());
                    }
                    client.list_assets(&qs.join("&"))
                })
                .await
            }
            Self::Local(local) => {
                let guard = lock_local(local)?;
                query_assets_page(
                    &guard.db,
                    folder,
                    collection,
                    state,
                    tag,
                    field,
                    text,
                    stacks_only,
                    limit,
                    offset,
                )
            }
        }
    }

    pub async fn get_asset_bundle(&self, asset_ids: Vec<String>) -> Result<Value, DaemonError> {
        if asset_ids.is_empty() {
            return Err(DaemonError::BadRequest(
                "asset_ids must not be empty".to_owned(),
            ));
        }
        match self {
            Self::Coordinator(coord) => {
                coord
                    .run(move |ctx| {
                        let mut assets = Vec::with_capacity(asset_ids.len());
                        for raw in &asset_ids {
                            let id = ctx.db.resolve_asset_id(raw)?;
                            let detail = ctx.db.get_asset_detail(id, true, true)?;
                            assets.push(serde_json::to_value(detail).map_err(|err| {
                                DaemonError::Coordinator(format!("serialize asset: {err}"))
                            })?);
                        }
                        Ok(json!({ "assets": assets, "count": assets.len() }))
                    })
                    .await
            }
            Self::Daemon(client) => {
                proxy_call(client, move |client| {
                    let mut assets = Vec::with_capacity(asset_ids.len());
                    for raw in &asset_ids {
                        let detail = client.get_asset(raw, true, true)?;
                        assets.push(serde_json::to_value(detail).map_err(|err| {
                            DaemonError::Transport(format!("serialize asset: {err}"))
                        })?);
                    }
                    Ok(json!({ "assets": assets, "count": assets.len() }))
                })
                .await
            }
            Self::Local(local) => {
                let guard = lock_local(local)?;
                let mut assets = Vec::with_capacity(asset_ids.len());
                for raw in &asset_ids {
                    let id = guard.db.resolve_asset_id(raw)?;
                    let detail = guard.db.get_asset_detail(id, true, true)?;
                    assets.push(serde_json::to_value(detail).map_err(|err| {
                        DaemonError::Coordinator(format!("serialize asset: {err}"))
                    })?);
                }
                Ok(json!({ "assets": assets, "count": assets.len() }))
            }
        }
    }

    pub async fn get_visual_preview(
        &self,
        asset_id: String,
        tier: Option<String>,
        include_bytes: bool,
    ) -> Result<Value, DaemonError> {
        let tier_label = tier.unwrap_or_else(|| "grid".to_owned());
        let preview_tier = match tier_label.as_str() {
            "grid" | "512" => PreviewTier::Grid,
            "medium" | "1280" => PreviewTier::Medium,
            other => {
                return Err(DaemonError::BadRequest(format!(
                    "invalid preview tier `{other}`; expected `grid` or `medium`"
                )));
            }
        };

        match self {
            Self::Coordinator(coord) => {
                let source = coord
                    .run({
                        let asset_id = asset_id.clone();
                        move |ctx| {
                            let id = ctx.db.resolve_asset_id(&asset_id)?;
                            let detail = ctx.db.get_asset_detail(id, false, false)?;
                            let hash = detail
                                .renditions
                                .iter()
                                .find(|r| r.is_primary)
                                .or_else(|| detail.renditions.first())
                                .map(|r| r.blake3.as_hex().to_owned());
                            Ok((detail.primary_path, hash))
                        }
                    })
                    .await?;
                // Prefer sync disk cache path to avoid nesting runtimes from tool handlers.
                let hash = source.1.unwrap_or_else(|| {
                    hash_file_blake3(&source.0).unwrap_or_else(|_| "unknown".into())
                });
                let cached =
                    coord
                        .preview_cache()
                        .get_or_generate(&source.0, &hash, preview_tier)?;
                let bytes = fs::read(&cached.path)
                    .map_err(|err| DaemonError::io(cached.path.clone(), err))?;
                Ok(preview_payload(
                    &asset_id,
                    &tier_label,
                    &cached.path,
                    &bytes,
                    cached.decoded.width,
                    cached.decoded.height,
                    cached.cache_hit,
                    include_bytes,
                ))
            }
            Self::Daemon(client) => {
                proxy_call(client, move |client| {
                    let bytes = client.get_preview_bytes(&asset_id, &tier_label)?;
                    let (width, height) = probe_webp_dims(&bytes);
                    Ok(preview_payload(
                        &asset_id,
                        &tier_label,
                        Path::new(""),
                        &bytes,
                        width,
                        height,
                        true,
                        include_bytes,
                    ))
                })
                .await
            }
            Self::Local(local) => {
                let guard = lock_local(local)?;
                let id = guard.db.resolve_asset_id(&asset_id)?;
                let detail = guard.db.get_asset_detail(id, false, false)?;
                let hash = detail
                    .renditions
                    .iter()
                    .find(|r| r.is_primary)
                    .or_else(|| detail.renditions.first())
                    .map(|r| r.blake3.as_hex().to_owned())
                    .unwrap_or_else(|| {
                        hash_file_blake3(&detail.primary_path).unwrap_or_else(|_| "unknown".into())
                    });
                let cached = guard.preview_cache.get_or_generate(
                    &detail.primary_path,
                    &hash,
                    preview_tier,
                )?;
                let bytes = fs::read(&cached.path)
                    .map_err(|err| DaemonError::io(cached.path.clone(), err))?;
                Ok(preview_payload(
                    &asset_id,
                    &tier_label,
                    &cached.path,
                    &bytes,
                    cached.decoded.width,
                    cached.decoded.height,
                    cached.cache_hit,
                    include_bytes,
                ))
            }
        }
    }

    pub async fn mutate_metadata(
        &self,
        asset_ids: Vec<String>,
        mutation: AssetMutationRequest,
    ) -> Result<Value, DaemonError> {
        if asset_ids.is_empty() {
            return Err(DaemonError::BadRequest(
                "asset_ids must not be empty".to_owned(),
            ));
        }
        match self {
            Self::Coordinator(coord) => {
                coord
                    .run(move |ctx| {
                        let mut updated = Vec::with_capacity(asset_ids.len());
                        for raw in &asset_ids {
                            let id = ctx.db.resolve_asset_id(raw)?;
                            let detail = apply_asset_mutation_in_ctx(ctx, id, &mutation)?;
                            updated.push(detail.asset_id.to_string());
                        }
                        Ok(json!({ "updated_count": updated.len(), "asset_ids": updated }))
                    })
                    .await
            }
            Self::Daemon(client) => {
                proxy_call(client, move |client| {
                    if asset_ids.len() == 1 {
                        let detail = client.patch_asset(&asset_ids[0], &mutation)?;
                        Ok(json!({
                            "updated_count": 1,
                            "asset_ids": [detail.asset_id.to_string()],
                        }))
                    } else {
                        client.batch_assets(&BatchAssetMutationRequest {
                            asset_ids,
                            mutation,
                        })
                    }
                })
                .await
            }
            Self::Local(local) => {
                let mut guard = lock_local(local)?;
                let mut updated = Vec::with_capacity(asset_ids.len());
                for raw in &asset_ids {
                    let id = guard.db.resolve_asset_id(raw)?;
                    apply_local_mutation(&mut guard.db, id, &mutation)?;
                    updated.push(id.to_string());
                }
                Ok(json!({ "updated_count": updated.len(), "asset_ids": updated }))
            }
        }
    }

    pub async fn manage_stack(
        &self,
        create: Option<CreateStackRequest>,
        stack_id: Option<String>,
        patch: Option<PatchStackRequest>,
    ) -> Result<Value, DaemonError> {
        match self {
            Self::Coordinator(coord) => {
                if let Some(req) = create {
                    let detail = coord.run(move |ctx| create_stack_in_ctx(ctx, req)).await?;
                    return serde_json::to_value(detail)
                        .map_err(|err| DaemonError::Coordinator(err.to_string()));
                }
                let sid = stack_id.ok_or_else(|| {
                    DaemonError::BadRequest("stack_id required when create is omitted".to_owned())
                })?;
                let req = patch.unwrap_or_default();
                return coord
                    .run(move |ctx| patch_stack_in_ctx(ctx, &sid, req))
                    .await;
            }
            Self::Daemon(client) => {
                proxy_call(client, move |client| {
                    if let Some(req) = create {
                        let detail = client.create_stack(&req)?;
                        return serde_json::to_value(detail)
                            .map_err(|err| DaemonError::Transport(err.to_string()));
                    }
                    let sid = stack_id.ok_or_else(|| {
                        DaemonError::BadRequest(
                            "stack_id required when create is omitted".to_owned(),
                        )
                    })?;
                    let req = patch.unwrap_or_default();
                    client.patch_stack(&sid, &req)
                })
                .await
            }
            Self::Local(local) => {
                let mut guard = lock_local(local)?;
                if let Some(req) = create {
                    let detail = create_stack_local(&mut guard.db, req)?;
                    return serde_json::to_value(detail)
                        .map_err(|err| DaemonError::Coordinator(err.to_string()));
                }
                let sid = stack_id.ok_or_else(|| {
                    DaemonError::BadRequest("stack_id required when create is omitted".to_owned())
                })?;
                let req = patch.unwrap_or_default();
                patch_stack_local(&mut guard.db, &sid, req)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn register_generated_asset(
        &self,
        path: String,
        parent_asset_id: Option<String>,
        prompt: Option<String>,
        model: Option<String>,
        notes: Option<String>,
        variant_label: Option<String>,
    ) -> Result<Value, DaemonError> {
        let path_buf = PathBuf::from(&path);
        reject_path_traversal(&path_buf)?;

        match self {
            Self::Coordinator(coord) => {
                let path_buf = path_buf.clone();
                coord
                    .run(move |ctx| {
                        let canon = validate_under_roots(&path_buf, &ctx.db.list_roots()?)?;
                        let value = register_file_in_db(
                            ctx.db,
                            ctx.paths,
                            &canon,
                            parent_asset_id.as_deref(),
                            prompt.as_deref(),
                            model.as_deref(),
                            notes.as_deref(),
                            variant_label.as_deref(),
                        )?;
                        if let Some(sidecar) = value.get("sidecar_path").and_then(|v| v.as_str()) {
                            ctx.record_internal_write(Path::new(sidecar));
                        }
                        ctx.mark_dirty();
                        ctx.events.publish(
                            DaemonEventKind::AssetAdded,
                            value
                                .get("asset_id")
                                .and_then(|v| v.as_str())
                                .map(str::to_owned),
                            value
                                .get("parent_asset_id")
                                .and_then(|v| v.as_str())
                                .map(str::to_owned),
                            value
                                .get("primary_path")
                                .and_then(|v| v.as_str())
                                .map(str::to_owned),
                            Some("register_generated_asset".to_owned()),
                        );
                        Ok(value)
                    })
                    .await
            }
            Self::Daemon(client) => {
                proxy_call(client, move |client| {
                    // Validate containment via daemon taxonomy/folders by importing parent after
                    // a local containment check against daemon-reported roots.
                    let folders = client.folders()?;
                    let roots: Vec<_> = folders.roots.iter().map(|r| r.abs_path.clone()).collect();
                    let canon = validate_under_root_paths(&path_buf, &roots)?;
                    let parent = canon.parent().ok_or_else(|| {
                        DaemonError::BadRequest("generated asset path has no parent".to_owned())
                    })?;
                    let report = client.import_folder(&ImportRequest {
                        folder: parent.to_path_buf(),
                        parse_xmp: false,
                        dry_run: false,
                        register_root: false,
                        root_label: None,
                    })?;
                    let asset = client
                        .get_asset(canon.to_string_lossy().as_ref(), true, true)
                        .or_else(|_| {
                            // Fall back to listing by filename stem if path resolve fails.
                            client.get_asset(&path, true, true)
                        })?;
                    let mut mutation = AssetMutationRequest {
                        parent_asset_id: parent_asset_id.clone(),
                        variant_label: variant_label.clone(),
                        ..Default::default()
                    };
                    if let Some(body) = compose_generation_note(prompt, model, notes) {
                        mutation.add_notes.push(NoteAddition {
                            author: "mcp".to_owned(),
                            body,
                        });
                    }
                    let detail = if mutation.parent_asset_id.is_some()
                        || mutation.variant_label.is_some()
                        || !mutation.add_notes.is_empty()
                    {
                        client.patch_asset(&asset.asset_id.to_string(), &mutation)?
                    } else {
                        asset
                    };
                    Ok(json!({
                        "asset_id": detail.asset_id.to_string(),
                        "primary_path": detail.primary_path.display().to_string(),
                        "sidecar_path": detail.sidecar_path.display().to_string(),
                        "parent_asset_id": detail.parent_asset_id.map(|id| id.to_string()),
                        "imported_assets": report.assets_created,
                        "immediate": true,
                    }))
                })
                .await
            }
            Self::Local(local) => {
                let mut guard = lock_local(local)?;
                let roots = guard.db.list_roots()?;
                let canon = validate_under_roots(&path_buf, &roots)?;
                let paths = guard.paths.clone();
                register_file_in_db(
                    &mut guard.db,
                    &paths,
                    &canon,
                    parent_asset_id.as_deref(),
                    prompt.as_deref(),
                    model.as_deref(),
                    notes.as_deref(),
                    variant_label.as_deref(),
                )
            }
        }
    }

    pub async fn transform_image(&self, req: OpsRequest) -> Result<Value, DaemonError> {
        match self {
            Self::Coordinator(coord) => coord.run(move |ctx| run_ops_in_ctx(ctx, req)).await,
            Self::Daemon(client) => proxy_call(client, move |client| client.run_op(&req)).await,
            Self::Local(local) => {
                let mut guard = lock_local(local)?;
                run_ops_local(&mut guard.db, req)
            }
        }
    }
}

// Proxy requests use synchronous HTTP or Unix transports. Keep them off the
// runtime workers and hold the permit until the blocking request actually ends.
async fn proxy_call<T: Send + 'static>(
    client: &DaemonClient,
    request: impl FnOnce(DaemonClient) -> Result<T, DaemonError> + Send + 'static,
) -> Result<T, DaemonError> {
    static REQUESTS: Semaphore = Semaphore::const_new(8);
    let permit = REQUESTS
        .acquire()
        .await
        .map_err(|err| DaemonError::Transport(format!("MCP proxy queue closed: {err}")))?;
    let client = client.clone();
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        request(client)
    })
    .await
    .map_err(|err| DaemonError::Transport(format!("MCP proxy request failed: {err}")))?
}

fn lock_local(
    state: &Arc<Mutex<LocalWalState>>,
) -> Result<std::sync::MutexGuard<'_, LocalWalState>, DaemonError> {
    state
        .lock()
        .map_err(|_| DaemonError::Coordinator("local WAL mutex poisoned".to_owned()))
}

fn build_library_overview(db: &LibraryDb) -> Result<Value, StorageError> {
    let roots = db.list_roots()?;
    let folders = db.list_folder_counts()?;
    let taxonomy = db.list_taxonomy_counts()?;
    let fields = db.list_custom_field_defs()?;

    let mut states = Vec::new();
    let mut collections = Vec::new();
    let mut tags = Vec::new();
    for t in taxonomy {
        let entry = json!({ "name": t.name, "n": t.count });
        match t.namespace {
            TagNamespace::State => states.push(entry),
            TagNamespace::Collection => collections.push(entry),
            TagNamespace::User => tags.push(entry),
        }
    }

    Ok(json!({
        "roots": roots.iter().map(|r| json!({
            "id": r.id.to_string(),
            "label": r.label,
            "path": r.abs_path.display().to_string(),
        })).collect::<Vec<_>>(),
        "folders": folders.iter().map(|f| json!({
            "root_id": f.root_id.to_string(),
            "path": f.rel_path.as_str(),
            "direct": f.direct_count,
            "recursive": f.recursive_count,
        })).collect::<Vec<_>>(),
        "states": states,
        "collections": collections,
        "tags": tags,
        "fields": fields.iter().map(|f| json!({
            "key": f.key,
            "type": format!("{:?}", f.field_type).to_ascii_lowercase(),
        })).collect::<Vec<_>>(),
    }))
}

#[allow(clippy::too_many_arguments)]
fn query_assets_page(
    db: &LibraryDb,
    folder: Option<String>,
    collection: Option<String>,
    state: Option<String>,
    tag: Option<String>,
    field: Option<String>,
    text: Option<String>,
    stacks_only: bool,
    limit: usize,
    offset: usize,
) -> Result<Value, DaemonError> {
    let mut field_predicates = Vec::new();
    if let Some(raw) = field {
        let Some((key, val)) = raw.split_once('=') else {
            return Err(DaemonError::BadRequest(format!(
                "invalid field filter `{raw}`; expected key=value"
            )));
        };
        field_predicates.push(FieldPredicate {
            key: key.trim().to_owned(),
            value: val.trim().to_owned(),
        });
    }
    let query = AssetQuery {
        folder,
        collections: split_csv(collection.as_deref()),
        states: split_csv(state.as_deref()),
        tags: split_csv(tag.as_deref()),
        fields: field_predicates,
        text,
        stacks_only,
        limit: offset.saturating_add(limit).saturating_add(1),
        ..Default::default()
    };
    let mut hits = db.query_assets(&query)?;
    let has_more = hits.len() > offset.saturating_add(limit);
    let page: Vec<_> = hits.drain(..).skip(offset).take(limit).collect();
    let next_cursor = if has_more {
        Some(offset.saturating_add(page.len()))
    } else {
        None
    };
    let assets: Vec<Value> = page
        .into_iter()
        .map(|hit| {
            json!({
                "asset_id": hit.asset_id.to_string(),
                "primary_path": hit.primary_path.display().to_string(),
                "stack_id": hit.stack_id.map(|s| s.to_string()),
                "state": hit.state,
                "tags": hit.tags,
                "snippet": hit.snippet,
            })
        })
        .collect();
    Ok(json!({
        "assets": assets,
        "count": assets.len(),
        "next_cursor": next_cursor,
    }))
}

fn split_csv(raw: Option<&str>) -> Vec<String> {
    raw.map(|s| {
        s.split(',')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(str::to_owned)
            .collect()
    })
    .unwrap_or_default()
}

#[allow(clippy::too_many_arguments)]
fn preview_payload(
    asset_id: &str,
    tier: &str,
    path: &Path,
    bytes: &[u8],
    width: u32,
    height: u32,
    cache_hit: bool,
    include_bytes: bool,
) -> Value {
    let mut obj = json!({
        "asset_id": asset_id,
        "tier": tier,
        "format": "webp",
        "width": width,
        "height": height,
        "bytes": bytes.len(),
        "cache_hit": cache_hit,
        "preview_path": if path.as_os_str().is_empty() {
            Value::Null
        } else {
            Value::String(path.display().to_string())
        },
    });
    if include_bytes && let Some(map) = obj.as_object_mut() {
        map.insert(
            "data_base64".to_owned(),
            Value::String(BASE64.encode(bytes)),
        );
    }
    obj
}

fn probe_webp_dims(bytes: &[u8]) -> (u32, u32) {
    // Best-effort RIFF/WEBP VP8X/VP8 dimension peek; fall back to 0x0.
    if bytes.len() >= 30 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        let chunk = &bytes[12..16];
        if chunk == b"VP8X" && bytes.len() >= 30 {
            let w = 1 + u32::from_le_bytes([bytes[24], bytes[25], bytes[26], 0]);
            let h = 1 + u32::from_le_bytes([bytes[27], bytes[28], bytes[29], 0]);
            return (w, h);
        }
    }
    (0, 0)
}

pub fn reject_path_traversal(path: &Path) -> Result<(), DaemonError> {
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(DaemonError::BadRequest(
            "path traversal (`..`) is not allowed".to_owned(),
        ));
    }
    Ok(())
}

fn validate_under_roots(
    path: &Path,
    roots: &[tl_core::storage::RootRecord],
) -> Result<PathBuf, DaemonError> {
    let root_paths: Vec<_> = roots.iter().map(|r| r.abs_path.clone()).collect();
    validate_under_root_paths(path, &root_paths)
}

fn validate_under_root_paths(path: &Path, roots: &[PathBuf]) -> Result<PathBuf, DaemonError> {
    reject_path_traversal(path)?;
    if !path.exists() {
        return Err(DaemonError::NotFound(format!(
            "generated asset file not found: {}",
            path.display()
        )));
    }
    let canon = fs::canonicalize(path).map_err(|err| DaemonError::io(path, err))?;
    for root in roots {
        let root_canon = fs::canonicalize(root).unwrap_or_else(|_| root.clone());
        if canon.starts_with(&root_canon) {
            return Ok(canon);
        }
    }
    Err(DaemonError::BadRequest(format!(
        "path `{}` is outside all registered Library Roots",
        canon.display()
    )))
}

fn compose_generation_note(
    prompt: Option<String>,
    model: Option<String>,
    notes: Option<String>,
) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(p) = prompt.filter(|s| !s.trim().is_empty()) {
        parts.push(format!("prompt: {p}"));
    }
    if let Some(m) = model.filter(|s| !s.trim().is_empty()) {
        parts.push(format!("model: {m}"));
    }
    if let Some(n) = notes.filter(|s| !s.trim().is_empty()) {
        parts.push(n);
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" | "))
    }
}

#[allow(clippy::too_many_arguments)]
fn register_file_in_db(
    db: &mut LibraryDb,
    paths: &AppPaths,
    canon: &Path,
    parent_asset_id: Option<&str>,
    prompt: Option<&str>,
    model: Option<&str>,
    notes: Option<&str>,
    variant_label: Option<&str>,
) -> Result<Value, DaemonError> {
    let parent = canon
        .parent()
        .ok_or_else(|| DaemonError::BadRequest("generated asset path has no parent".to_owned()))?;
    let report = import_folder(
        db,
        paths,
        parent,
        ImportOptions {
            parse_xmp: false,
            dry_run: false,
        },
    )?;
    let asset_id = db.resolve_asset_id(&canon.to_string_lossy())?;
    if let Some(parent_raw) = parent_asset_id {
        let pid = db.resolve_asset_id(parent_raw)?;
        db.set_asset_parent(asset_id, Some(pid))?;
    }
    if let Some(label) = variant_label {
        db.update_stack_member_meta(asset_id, Some(Some(label)), None)?;
    }
    if let Some(body) = compose_generation_note(
        prompt.map(str::to_owned),
        model.map(str::to_owned),
        notes.map(str::to_owned),
    ) {
        let note = AgentNote::new("mcp".to_owned(), body);
        db.add_agent_note(EntityKind::Asset, &asset_id.to_string(), &note)?;
    }
    let _ = write_through_asset(db, asset_id)?;
    let detail = db.get_asset_detail(asset_id, true, true)?;
    Ok(json!({
        "asset_id": detail.asset_id.to_string(),
        "primary_path": detail.primary_path.display().to_string(),
        "sidecar_path": detail.sidecar_path.display().to_string(),
        "parent_asset_id": detail.parent_asset_id.map(|id| id.to_string()),
        "imported_assets": report.assets_created,
        "immediate": true,
    }))
}

fn apply_local_mutation(
    db: &mut LibraryDb,
    asset_id: AssetId,
    req: &AssetMutationRequest,
) -> Result<(), DaemonError> {
    if let Some(title) = &req.title {
        db.set_asset_title(asset_id, Some(title.as_str()))?;
    }
    if let Some(label) = &req.variant_label {
        db.update_stack_member_meta(asset_id, Some(Some(label.as_str())), None)?;
    }
    if let Some(parent_raw) = &req.parent_asset_id {
        if parent_raw.trim().is_empty() {
            db.set_asset_parent(asset_id, None)?;
        } else {
            let parent_id = db.resolve_asset_id(parent_raw)?;
            db.set_asset_parent(asset_id, Some(parent_id))?;
        }
    }
    if let Some(state_name) = &req.state {
        let existing = db.get_asset_tags(asset_id)?;
        for old_state in existing.state {
            db.remove_asset_tag(asset_id, TagNamespace::State, &old_state)?;
        }
        if !state_name.trim().is_empty() {
            db.add_asset_tag(asset_id, TagNamespace::State, state_name)?;
        }
    }
    for add in &req.add_tags {
        db.add_asset_tag(asset_id, add.namespace, &add.value)?;
    }
    for rm in &req.remove_tags {
        db.remove_asset_tag(asset_id, rm.namespace, &rm.value)?;
    }
    for (key, val) in &req.custom_fields {
        let cf_val: CustomFieldValue = serde_json::from_value(val.clone()).map_err(|err| {
            DaemonError::BadRequest(format!("invalid custom field value for `{key}`: {err}"))
        })?;
        db.set_custom_field_value(EntityKind::Asset, &asset_id.to_string(), key, &cf_val)?;
    }
    for key in &req.remove_fields {
        db.remove_custom_field_value(EntityKind::Asset, &asset_id.to_string(), key)?;
    }
    for note in &req.add_notes {
        let entry = AgentNote::new(note.author.clone(), note.body.clone());
        db.add_agent_note(EntityKind::Asset, &asset_id.to_string(), &entry)?;
    }
    let _ = write_through_asset(db, asset_id)?;
    Ok(())
}

fn create_stack_in_ctx(
    ctx: &mut crate::coordinator::CoordinatorContext<'_>,
    req: CreateStackRequest,
) -> Result<tl_core::storage::StackDetail, DaemonError> {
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
        Some("stack created via MCP".to_owned()),
    );
    Ok(refreshed)
}

fn patch_stack_in_ctx(
    ctx: &mut crate::coordinator::CoordinatorContext<'_>,
    stack_id_raw: &str,
    req: PatchStackRequest,
) -> Result<Value, DaemonError> {
    let stack_id: StackId = stack_id_raw
        .parse()
        .map_err(|err| DaemonError::BadRequest(format!("invalid stack_id: {err}")))?;
    for target in &req.add_asset_ids {
        let aid = ctx.db.resolve_asset_id(target)?;
        add_to_stack(ctx.db, stack_id, &[aid])?;
    }
    let mut dissolved = false;
    for target in &req.remove_asset_ids {
        let aid = ctx.db.resolve_asset_id(target)?;
        if remove_from_stack(ctx.db, stack_id, aid)?.is_none() {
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
    if dissolved {
        Ok(json!({ "stack_id": stack_id.to_string(), "dissolved": true }))
    } else {
        let detail = ctx.db.get_stack_detail(stack_id)?;
        serde_json::to_value(detail).map_err(|err| DaemonError::Coordinator(err.to_string()))
    }
}

fn create_stack_local(
    db: &mut LibraryDb,
    req: CreateStackRequest,
) -> Result<tl_core::storage::StackDetail, DaemonError> {
    let mut ids = Vec::with_capacity(req.asset_ids.len());
    for target in &req.asset_ids {
        ids.push(db.resolve_asset_id(target)?);
    }
    let cover = match &req.cover_asset_id {
        Some(raw) => Some(db.resolve_asset_id(raw)?),
        None => None,
    };
    let stack = create_stack(db, &ids, req.title.as_deref(), req.slug.as_deref(), cover)?;
    for (target, label) in &req.variant_labels {
        let aid = db.resolve_asset_id(target)?;
        db.update_stack_member_meta(aid, Some(Some(label.as_str())), None)?;
        let _ = write_through_asset(db, aid)?;
    }
    for (target, parent_raw) in &req.parent_links {
        let aid = db.resolve_asset_id(target)?;
        let pid = db.resolve_asset_id(parent_raw)?;
        db.set_asset_parent(aid, Some(pid))?;
        let _ = write_through_asset(db, aid)?;
    }
    Ok(db.get_stack_detail(stack.stack_id)?)
}

fn patch_stack_local(
    db: &mut LibraryDb,
    stack_id_raw: &str,
    req: PatchStackRequest,
) -> Result<Value, DaemonError> {
    let stack_id: StackId = stack_id_raw
        .parse()
        .map_err(|err| DaemonError::BadRequest(format!("invalid stack_id: {err}")))?;
    for target in &req.add_asset_ids {
        let aid = db.resolve_asset_id(target)?;
        add_to_stack(db, stack_id, &[aid])?;
    }
    let mut dissolved = false;
    for target in &req.remove_asset_ids {
        let aid = db.resolve_asset_id(target)?;
        if remove_from_stack(db, stack_id, aid)?.is_none() {
            dissolved = true;
        }
    }
    if !dissolved {
        if let Some(cover_raw) = &req.cover_asset_id {
            let cover_id = db.resolve_asset_id(cover_raw)?;
            set_stack_cover(db, stack_id, cover_id)?;
        }
        for (target, label) in &req.variant_labels {
            let aid = db.resolve_asset_id(target)?;
            db.update_stack_member_meta(aid, Some(Some(label.as_str())), None)?;
            let _ = write_through_asset(db, aid)?;
        }
        for (target, parent_raw) in &req.parent_links {
            let aid = db.resolve_asset_id(target)?;
            let pid = db.resolve_asset_id(parent_raw)?;
            db.set_asset_parent(aid, Some(pid))?;
            let _ = write_through_asset(db, aid)?;
        }
        let detail = db.get_stack_detail(stack_id)?;
        serde_json::to_value(detail).map_err(|err| DaemonError::Coordinator(err.to_string()))
    } else {
        Ok(json!({ "stack_id": stack_id.to_string(), "dissolved": true }))
    }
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

fn run_ops_in_ctx(
    ctx: &mut crate::coordinator::CoordinatorContext<'_>,
    req: OpsRequest,
) -> Result<Value, DaemonError> {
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
    ctx.mark_dirty();
    serde_json::to_value(result).map_err(|err| DaemonError::Coordinator(err.to_string()))
}

fn run_ops_local(db: &mut LibraryDb, req: OpsRequest) -> Result<Value, DaemonError> {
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
            let asset_id = db.resolve_asset_id(&target)?;
            op_resize(
                db,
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
            let asset_id = db.resolve_asset_id(&target)?;
            op_crop(
                db,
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
            let asset_id = db.resolve_asset_id(&target)?;
            op_convert(
                db,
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
    serde_json::to_value(result).map_err(|err| DaemonError::Coordinator(err.to_string()))
}

/// Estimate LLM tokens for a JSON payload using UTF-8 byte length / 4.
pub fn estimate_tokens(payload: &Value) -> usize {
    let encoded = serde_json::to_vec(payload).unwrap_or_default();
    encoded.len().div_ceil(4)
}
