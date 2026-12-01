//! `rmcp` server advertising all 8 ThumbLib MCP tools with Craft gateway discovery metadata.

use std::collections::BTreeMap;
use std::sync::Arc;

use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{Implementation, ProtocolVersion, ServerCapabilities, ServerConfig};
use rmcp::{ErrorData as McpError, Json, ServerHandler, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use tl_core::domain::TagNamespace;

use crate::api::{
    AssetMutationRequest, CreateStackRequest, NoteAddition, OpsRequest, PatchStackRequest, TagPatch,
};
use crate::error::DaemonError;
use crate::mcp::backend::{McpBackend, estimate_tokens};

/// ThumbLib MCP server (stdio or Streamable HTTP).
#[derive(Clone)]
pub struct ThumbLibMcpServer {
    backend: Arc<McpBackend>,
    tool_router: ToolRouter<Self>,
}

impl ThumbLibMcpServer {
    pub fn new(backend: McpBackend) -> Self {
        Self {
            backend: Arc::new(backend),
            tool_router: Self::tool_router(),
        }
    }

    pub fn backend(&self) -> &McpBackend {
        &self.backend
    }
}

fn map_err(err: DaemonError) -> McpError {
    let data = json!({
        "error": err.code(),
        "message": err.to_string(),
    });
    match &err {
        DaemonError::BadRequest(_)
        | DaemonError::NotFound(_)
        | DaemonError::Unauthorized(_)
        | DaemonError::InvalidBindAddress(_) => {
            McpError::invalid_params(err.to_string(), Some(data))
        }
        _ => McpError::internal_error(err.to_string(), Some(data)),
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct EmptyArgs {}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SearchAssetsArgs {
    pub folder: Option<String>,
    pub collection: Option<String>,
    pub state: Option<String>,
    pub tag: Option<String>,
    /// `key=value` custom field filter.
    pub field: Option<String>,
    pub text: Option<String>,
    #[serde(default)]
    pub stacks_only: bool,
    #[serde(default = "default_limit")]
    pub limit: usize,
    pub cursor: Option<usize>,
}

fn default_limit() -> usize {
    20
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetAssetBundleArgs {
    pub asset_ids: Vec<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetVisualPreviewArgs {
    pub asset_id: String,
    /// `grid` (512) or `medium` (1280).
    pub tier: Option<String>,
    /// When true, include base64 WebP bytes (default false — return path/size only).
    #[serde(default)]
    pub include_bytes: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct MutateMetadataArgs {
    pub asset_ids: Vec<String>,
    pub title: Option<String>,
    pub variant_label: Option<String>,
    pub state: Option<String>,
    #[serde(default)]
    pub add_tags: Vec<McpTagPatch>,
    #[serde(default)]
    pub remove_tags: Vec<McpTagPatch>,
    #[serde(default)]
    pub custom_fields: BTreeMap<String, Value>,
    #[serde(default)]
    pub remove_fields: Vec<String>,
    #[serde(default)]
    pub add_notes: Vec<McpNote>,
    pub parent_asset_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct McpTagPatch {
    /// `user`, `collection`, or `state`.
    pub namespace: String,
    pub value: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct McpNote {
    pub author: String,
    pub body: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ManageStackArgs {
    pub create: Option<CreateStackMcp>,
    pub stack_id: Option<String>,
    pub patch: Option<PatchStackMcp>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CreateStackMcp {
    pub asset_ids: Vec<String>,
    pub title: Option<String>,
    pub slug: Option<String>,
    pub cover_asset_id: Option<String>,
    #[serde(default)]
    pub variant_labels: BTreeMap<String, String>,
    #[serde(default)]
    pub parent_links: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PatchStackMcp {
    #[serde(default)]
    pub add_asset_ids: Vec<String>,
    #[serde(default)]
    pub remove_asset_ids: Vec<String>,
    pub cover_asset_id: Option<String>,
    #[serde(default)]
    pub variant_labels: BTreeMap<String, String>,
    #[serde(default)]
    pub parent_links: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RegisterGeneratedAssetArgs {
    pub path: String,
    pub parent_asset_id: Option<String>,
    pub prompt: Option<String>,
    pub model: Option<String>,
    pub notes: Option<String>,
    pub variant_label: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TransformImageArgs {
    /// `resize`, `crop`, or `convert`.
    pub operation: String,
    pub target: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub scale_percent: Option<f32>,
    pub preset: Option<String>,
    #[serde(default = "default_true")]
    pub keep_aspect: bool,
    pub filter: Option<String>,
    pub x: Option<u32>,
    pub y: Option<u32>,
    pub crop_width: Option<u32>,
    pub crop_height: Option<u32>,
    pub format: Option<String>,
    #[serde(default = "default_quality")]
    pub quality: u8,
    #[serde(default)]
    pub strip_metadata: bool,
    pub max_kb: Option<u32>,
    pub output_mode: Option<String>,
    #[serde(default)]
    pub no_trash: bool,
}

fn default_true() -> bool {
    true
}
fn default_quality() -> u8 {
    85
}

fn parse_namespace(raw: &str) -> Result<TagNamespace, DaemonError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "user" => Ok(TagNamespace::User),
        "collection" => Ok(TagNamespace::Collection),
        "state" => Ok(TagNamespace::State),
        other => Err(DaemonError::BadRequest(format!(
            "unknown tag namespace `{other}`"
        ))),
    }
}

#[tool_router(router = tool_router)]
impl ThumbLibMcpServer {
    /// Compact library taxonomy: roots, folder counts, states/collections/tags, custom field schemas (<500 tokens).
    #[tool(
        name = "library_overview",
        annotations(
            title = "Library Overview",
            read_only_hint = true,
            idempotent_hint = true
        )
    )]
    async fn library_overview(
        &self,
        _args: Parameters<EmptyArgs>,
    ) -> Result<Json<Value>, McpError> {
        let mut overview = self.backend.library_overview().await.map_err(map_err)?;
        let tokens = estimate_tokens(&overview);
        if let Some(obj) = overview.as_object_mut() {
            obj.insert(
                "_meta".to_owned(),
                json!({
                    "backend": self.backend.mode_label(),
                    "token_estimate": tokens,
                    "tokenizer": "utf8_bytes_div_4",
                }),
            );
        }
        Ok(Json(overview))
    }

    /// Structured SQLite+FTS5 search with minimal projection and cursor pagination.
    #[tool(
        name = "search_assets",
        annotations(title = "Search Assets", read_only_hint = true, idempotent_hint = true)
    )]
    async fn search_assets(
        &self,
        Parameters(args): Parameters<SearchAssetsArgs>,
    ) -> Result<Json<Value>, McpError> {
        let value = self
            .backend
            .search_assets(
                args.folder,
                args.collection,
                args.state,
                args.tag,
                args.field,
                args.text,
                args.stacks_only,
                args.limit,
                args.cursor,
            )
            .await
            .map_err(map_err)?;
        Ok(Json(value))
    }

    /// Batched full asset metadata, renditions, stack siblings, lineage, and notes.
    #[tool(
        name = "get_asset_bundle",
        annotations(
            title = "Get Asset Bundle",
            read_only_hint = true,
            idempotent_hint = true
        )
    )]
    async fn get_asset_bundle(
        &self,
        Parameters(args): Parameters<GetAssetBundleArgs>,
    ) -> Result<Json<Value>, McpError> {
        let value = self
            .backend
            .get_asset_bundle(args.asset_ids)
            .await
            .map_err(map_err)?;
        Ok(Json(value))
    }

    /// Return cached downscaled WebP preview (512/1280) instead of full-resolution source.
    #[tool(
        name = "get_visual_preview",
        annotations(
            title = "Get Visual Preview",
            read_only_hint = true,
            idempotent_hint = true
        )
    )]
    async fn get_visual_preview(
        &self,
        Parameters(args): Parameters<GetVisualPreviewArgs>,
    ) -> Result<Json<Value>, McpError> {
        let value = self
            .backend
            .get_visual_preview(args.asset_id, args.tier, args.include_bytes)
            .await
            .map_err(map_err)?;
        Ok(Json(value))
    }

    /// Batched atomic tag/field/note updates with .tl.json write-through.
    #[tool(
        name = "mutate_metadata",
        annotations(title = "Mutate Metadata", destructive_hint = true)
    )]
    async fn mutate_metadata(
        &self,
        Parameters(args): Parameters<MutateMetadataArgs>,
    ) -> Result<Json<Value>, McpError> {
        let mut add_tags = Vec::new();
        for t in args.add_tags {
            add_tags.push(TagPatch {
                namespace: parse_namespace(&t.namespace).map_err(map_err)?,
                value: t.value,
            });
        }
        let mut remove_tags = Vec::new();
        for t in args.remove_tags {
            remove_tags.push(TagPatch {
                namespace: parse_namespace(&t.namespace).map_err(map_err)?,
                value: t.value,
            });
        }
        let mutation = AssetMutationRequest {
            title: args.title,
            variant_label: args.variant_label,
            state: args.state,
            add_tags,
            remove_tags,
            custom_fields: args.custom_fields,
            remove_fields: args.remove_fields,
            add_notes: args
                .add_notes
                .into_iter()
                .map(|n| NoteAddition {
                    author: n.author,
                    body: n.body,
                })
                .collect(),
            parent_asset_id: args.parent_asset_id,
        };
        let value = self
            .backend
            .mutate_metadata(args.asset_ids, mutation)
            .await
            .map_err(map_err)?;
        Ok(Json(value))
    }

    /// Create or patch thumbnail stacks (labels, cover, parent_asset_id remix lineage).
    #[tool(
        name = "manage_stack",
        annotations(title = "Manage Stack", destructive_hint = true)
    )]
    async fn manage_stack(
        &self,
        Parameters(args): Parameters<ManageStackArgs>,
    ) -> Result<Json<Value>, McpError> {
        let create = args.create.map(|c| CreateStackRequest {
            asset_ids: c.asset_ids,
            title: c.title,
            slug: c.slug,
            cover_asset_id: c.cover_asset_id,
            variant_labels: c.variant_labels,
            parent_links: c.parent_links,
        });
        let patch = args.patch.map(|p| PatchStackRequest {
            add_asset_ids: p.add_asset_ids,
            remove_asset_ids: p.remove_asset_ids,
            cover_asset_id: p.cover_asset_id,
            variant_labels: p.variant_labels,
            parent_links: p.parent_links,
        });
        let value = self
            .backend
            .manage_stack(create, args.stack_id, patch)
            .await
            .map_err(map_err)?;
        Ok(Json(value))
    }

    /// Immediately register a newly saved image under a Library Root (rejects out-of-root / path traversal).
    #[tool(
        name = "register_generated_asset",
        annotations(title = "Register Generated Asset", destructive_hint = true)
    )]
    async fn register_generated_asset(
        &self,
        Parameters(args): Parameters<RegisterGeneratedAssetArgs>,
    ) -> Result<Json<Value>, McpError> {
        let value = self
            .backend
            .register_generated_asset(
                args.path,
                args.parent_asset_id,
                args.prompt,
                args.model,
                args.notes,
                args.variant_label,
            )
            .await
            .map_err(map_err)?;
        Ok(Json(value))
    }

    /// Built-in resize/crop/convert including YouTube <=2MB WebP solver.
    #[tool(
        name = "transform_image",
        annotations(title = "Transform Image", destructive_hint = true)
    )]
    async fn transform_image(
        &self,
        Parameters(args): Parameters<TransformImageArgs>,
    ) -> Result<Json<Value>, McpError> {
        let req = match args.operation.to_ascii_lowercase().as_str() {
            "resize" => OpsRequest::Resize {
                target: args.target,
                width: args.width,
                height: args.height,
                scale_percent: args.scale_percent,
                preset: args.preset,
                keep_aspect: args.keep_aspect,
                filter: args.filter,
                output_mode: args.output_mode,
                no_trash: args.no_trash,
            },
            "crop" => OpsRequest::Crop {
                target: args.target,
                x: args
                    .x
                    .ok_or_else(|| map_err(DaemonError::BadRequest("crop requires x".into())))?,
                y: args
                    .y
                    .ok_or_else(|| map_err(DaemonError::BadRequest("crop requires y".into())))?,
                width: args.crop_width.or(args.width).ok_or_else(|| {
                    map_err(DaemonError::BadRequest("crop requires width".into()))
                })?,
                height: args.crop_height.or(args.height).ok_or_else(|| {
                    map_err(DaemonError::BadRequest("crop requires height".into()))
                })?,
                output_mode: args.output_mode,
                no_trash: args.no_trash,
            },
            "convert" => OpsRequest::Convert {
                target: args.target,
                format: args.format.unwrap_or_else(|| "webp".to_owned()),
                quality: args.quality,
                strip_metadata: args.strip_metadata,
                max_kb: args.max_kb,
                output_mode: args.output_mode,
                no_trash: args.no_trash,
            },
            other => {
                return Err(map_err(DaemonError::BadRequest(format!(
                    "unknown operation `{other}`; expected resize|crop|convert"
                ))));
            }
        };
        let value = self.backend.transform_image(req).await.map_err(map_err)?;
        Ok(Json(value))
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for ThumbLibMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(
                Implementation::new("thumblib", env!("CARGO_PKG_VERSION"))
                    .with_title("ThumbLib MCP")
                    .with_website_url("https://github.com/ndx-au/ThumbLib"),
            )
            .with_instructions(concat!(
                "ThumbLib token-efficient visual asset MCP server. ",
                "Prefer library_overview then search_assets; use get_visual_preview for vision; ",
                "register_generated_asset immediately after writing files inside a Library Root. ",
                "Craft gateway compatible (craft-ai-mcp style discover/initialize)."
            ))
    }

    fn supported_protocol_versions(&self) -> std::borrow::Cow<'static, [ProtocolVersion]> {
        std::borrow::Cow::Borrowed(&[
            ProtocolVersion::V_2025_11_25,
            ProtocolVersion::V_2025_06_18,
            ProtocolVersion::V_2025_03_26,
            ProtocolVersion::V_2024_11_05,
            ProtocolVersion::V_2026_07_28,
        ])
    }
}
