//! Recursive folder importer, multi-format stem grouping, and non-destructive
//! legacy `.xmp`/EXIF/IPTC ingestion.

pub mod image_meta;
pub mod metadata;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::config::{AppConfig, AppPaths, ConfigError, SyncConflictPolicy};
use crate::domain::{
    AgentNote, AssetId, ContentHash, CustomFieldDef, CustomFieldType, CustomFieldValue,
    CustomFields, LogicalAsset, NoteId, RelFilePath, RelFolderPath, Rendition, RenditionFormat,
    Tags, primary_rendition,
};
use crate::sidecar::{Sidecar, SidecarError};
use crate::storage::{LibraryDb, StorageError};

use self::image_meta::probe_image_file;
use self::metadata::{ExtractedMetadata, parse_xmp_file};

#[derive(Debug, Error)]
pub enum ImportError {
    #[error("import path does not exist or is not a directory: {0}")]
    InvalidDirectory(PathBuf),
    #[error("import path {0} is outside all registered Library Roots")]
    OutsideRegisteredRoots(PathBuf),
    #[error("configuration error: {0}")]
    Config(#[from] ConfigError),
    #[error("storage error: {0}")]
    Storage(#[from] StorageError),
    #[error("sidecar error: {0}")]
    Sidecar(#[from] SidecarError),
    #[error("I/O error at {path}: {source}")]
    Io { path: PathBuf, source: io::Error },
}

impl ImportError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidDirectory(_) => "invalid_import_directory",
            Self::OutsideRegisteredRoots(_) => "outside_registered_roots",
            Self::Config(e) => e.code(),
            Self::Storage(e) => e.code(),
            Self::Sidecar(_) => "sidecar_error",
            Self::Io { .. } => "import_io",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImportOptions {
    pub parse_xmp: bool,
    pub dry_run: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportAction {
    CreateSidecar,
    IngestExistingAssetSidecar,
    IngestExistingStackSidecar,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedAssetImport {
    pub folder: RelFolderPath,
    pub stem: String,
    pub sidecar_rel_path: RelFilePath,
    pub action: ImportAction,
    pub rendition_count: usize,
    pub primary_filename: Option<RelFilePath>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportWarning {
    pub path: PathBuf,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportReport {
    pub root_path: PathBuf,
    pub imported_folder: PathBuf,
    pub dry_run: bool,
    pub parse_xmp: bool,
    pub folders_scanned: usize,
    pub assets_created: usize,
    pub existing_sidecars_ingested: usize,
    pub renditions_indexed: usize,
    pub planned: Vec<PlannedAssetImport>,
    pub warnings: Vec<ImportWarning>,
}

/// Recursively import `folder_path` under its owning registered Library Root.
/// Never modifies or deletes original `.xmp` files or user image files.
pub fn import_folder(
    db: &mut LibraryDb,
    paths: &AppPaths,
    folder_path: &Path,
    options: ImportOptions,
) -> Result<ImportReport, ImportError> {
    let canonical_target = fs::canonicalize(folder_path)
        .map_err(|_| ImportError::InvalidDirectory(folder_path.to_owned()))?;
    if !canonical_target.is_dir() {
        return Err(ImportError::InvalidDirectory(folder_path.to_owned()));
    }

    let config = AppConfig::load_or_create(paths)?;
    let roots = db.list_roots()?;
    let owning_root = roots
        .into_iter()
        .find(|root| {
            let root_canon = fs::canonicalize(&root.abs_path).unwrap_or(root.abs_path.clone());
            canonical_target.starts_with(&root_canon)
        })
        .ok_or_else(|| ImportError::OutsideRegisteredRoots(canonical_target.clone()))?;

    let root_canon =
        fs::canonicalize(&owning_root.abs_path).unwrap_or(owning_root.abs_path.clone());
    let start_rel = canonical_target
        .strip_prefix(&root_canon)
        .map_err(|_| ImportError::OutsideRegisteredRoots(canonical_target.clone()))?;
    let start_rel_str = path_to_rel_folder_string(start_rel);

    let mut dirs_to_visit = vec![(start_rel_str, canonical_target.clone())];
    let mut visited_dirs = BTreeSet::new();

    let mut report = ImportReport {
        root_path: root_canon.clone(),
        imported_folder: canonical_target,
        dry_run: options.dry_run,
        parse_xmp: options.parse_xmp,
        folders_scanned: 0,
        assets_created: 0,
        existing_sidecars_ingested: 0,
        renditions_indexed: 0,
        planned: Vec::new(),
        warnings: Vec::new(),
    };
    let mut needs_rating_def = false;

    while let Some((rel_dir_str, abs_dir)) = dirs_to_visit.pop() {
        if !visited_dirs.insert(abs_dir.clone()) {
            continue;
        }
        let folder_rel: RelFolderPath = match rel_dir_str.parse() {
            Ok(p) => p,
            Err(err) => {
                report.warnings.push(ImportWarning {
                    path: abs_dir,
                    reason: err.to_string(),
                });
                continue;
            }
        };
        report.folders_scanned += 1;

        let entries = match fs::read_dir(&abs_dir) {
            Ok(entries) => entries,
            Err(err) => {
                report.warnings.push(ImportWarning {
                    path: abs_dir,
                    reason: err.to_string(),
                });
                continue;
            }
        };

        let mut child_dirs = Vec::new();
        let mut stack_sidecars = Vec::new();
        let mut asset_sidecars = Vec::new();
        let mut media_by_stem: BTreeMap<String, Vec<(String, RenditionFormat, PathBuf)>> =
            BTreeMap::new();

        for entry_res in entries {
            let entry = match entry_res {
                Ok(e) => e,
                Err(err) => {
                    report.warnings.push(ImportWarning {
                        path: abs_dir.clone(),
                        reason: err.to_string(),
                    });
                    continue;
                }
            };
            let path = entry.path();
            let meta = match fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(err) => {
                    report.warnings.push(ImportWarning {
                        path,
                        reason: err.to_string(),
                    });
                    continue;
                }
            };
            if meta.file_type().is_symlink() {
                report.warnings.push(ImportWarning {
                    path,
                    reason: "skipped symlink during import to prevent root escape or cycles"
                        .to_owned(),
                });
                continue;
            }
            let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if meta.is_dir() {
                let next_rel = if rel_dir_str.is_empty() {
                    file_name.to_owned()
                } else {
                    format!("{rel_dir_str}/{file_name}")
                };
                child_dirs.push((next_rel, path));
                continue;
            }
            if !meta.is_file() {
                continue;
            }
            if file_name.ends_with(".tlstack.json") {
                stack_sidecars.push((file_name.to_owned(), path));
            } else if file_name.ends_with(".tl.json") {
                asset_sidecars.push((file_name.to_owned(), path));
            } else if let Some((stem, ext)) = file_name.rsplit_once('.')
                && !stem.is_empty()
                && let Some(format) = RenditionFormat::from_extension(ext)
            {
                media_by_stem.entry(stem.to_owned()).or_default().push((
                    file_name.to_owned(),
                    format,
                    path,
                ));
            }
        }

        child_dirs.sort_by(|a, b| b.0.cmp(&a.0));
        dirs_to_visit.extend(child_dirs);
        stack_sidecars.sort_by(|a, b| a.0.cmp(&b.0));
        asset_sidecars.sort_by(|a, b| a.0.cmp(&b.0));

        // 1. Ingest existing stack sidecars and record governed rendition filenames.
        let mut governed_files: BTreeSet<String> = BTreeSet::new();
        let mut governed_stems: BTreeSet<String> = BTreeSet::new();

        for (name, full_path) in stack_sidecars {
            let sidecar_rel: RelFilePath = match name.parse() {
                Ok(p) => p,
                Err(err) => {
                    report.warnings.push(ImportWarning {
                        path: full_path,
                        reason: err.to_string(),
                    });
                    continue;
                }
            };
            let Sidecar::Stack(stack) = (match Sidecar::read(&full_path) {
                Ok(s) => s,
                Err(err) => {
                    report.warnings.push(ImportWarning {
                        path: full_path,
                        reason: err.to_string(),
                    });
                    continue;
                }
            }) else {
                report.warnings.push(ImportWarning {
                    path: full_path,
                    reason: "expected stack sidecar kind in .tlstack.json".to_owned(),
                });
                continue;
            };

            let mut mtimes = BTreeMap::new();
            let mut rendition_count = 0_usize;
            for member in &stack.members {
                for r in &member.renditions {
                    governed_files.insert(r.filename.as_str().to_owned());
                    if let Some((s, _)) = r.filename.as_str().rsplit_once('.') {
                        governed_stems.insert(s.to_owned());
                    }
                    if let Some(m) = file_mtime_secs(&r.filename.under(&abs_dir)) {
                        mtimes.insert(r.filename.clone(), m);
                    }
                    rendition_count += 1;
                }
            }
            if !options.dry_run {
                if config.conflict_policy == SyncConflictPolicy::ConfirmBeforeOverwritingSqlite
                    && db.stack_exists(stack.stack_id)?
                {
                    report.warnings.push(ImportWarning {
                        path: full_path,
                        reason: "existing stack in SQLite preserved under confirm_before_overwriting_sqlite policy; run sync to review".to_owned(),
                    });
                } else {
                    db.upsert_stack_sidecar(
                        owning_root.id,
                        &folder_rel,
                        &sidecar_rel,
                        &stack,
                        &mtimes,
                    )?;
                }
            }
            report.existing_sidecars_ingested += 1;
            report.renditions_indexed += rendition_count;
            report.planned.push(PlannedAssetImport {
                folder: folder_rel.clone(),
                stem: stack.title.clone(),
                sidecar_rel_path: sidecar_rel,
                action: ImportAction::IngestExistingStackSidecar,
                rendition_count,
                primary_filename: None,
            });
        }

        // 2. Ingest existing asset sidecars (never overwrite them from legacy .xmp).
        for (name, full_path) in asset_sidecars {
            let sidecar_rel: RelFilePath = match name.parse() {
                Ok(p) => p,
                Err(err) => {
                    report.warnings.push(ImportWarning {
                        path: full_path,
                        reason: err.to_string(),
                    });
                    continue;
                }
            };
            let Sidecar::Asset(asset) = (match Sidecar::read(&full_path) {
                Ok(s) => s,
                Err(err) => {
                    report.warnings.push(ImportWarning {
                        path: full_path,
                        reason: err.to_string(),
                    });
                    continue;
                }
            }) else {
                report.warnings.push(ImportWarning {
                    path: full_path,
                    reason: "expected asset sidecar kind in .tl.json".to_owned(),
                });
                continue;
            };

            governed_stems.insert(asset.stem.clone());
            let mut mtimes = BTreeMap::new();
            for r in &asset.renditions {
                governed_files.insert(r.filename.as_str().to_owned());
                if let Some(m) = file_mtime_secs(&r.filename.under(&abs_dir)) {
                    mtimes.insert(r.filename.clone(), m);
                }
            }
            if !options.dry_run {
                if config.conflict_policy == SyncConflictPolicy::ConfirmBeforeOverwritingSqlite
                    && db.asset_exists(asset.asset_id)?
                {
                    report.warnings.push(ImportWarning {
                        path: full_path,
                        reason: "existing asset in SQLite preserved under confirm_before_overwriting_sqlite policy; run sync to review".to_owned(),
                    });
                } else {
                    db.upsert_asset_sidecar(
                        owning_root.id,
                        &folder_rel,
                        &sidecar_rel,
                        &asset,
                        &mtimes,
                    )?;
                }
            }
            report.existing_sidecars_ingested += 1;
            report.renditions_indexed += asset.renditions.len();
            report.planned.push(PlannedAssetImport {
                folder: folder_rel.clone(),
                stem: asset.stem.clone(),
                sidecar_rel_path: sidecar_rel,
                action: ImportAction::IngestExistingAssetSidecar,
                rendition_count: asset.renditions.len(),
                primary_filename: primary_rendition(&asset.renditions).map(|r| r.filename.clone()),
            });
        }

        // 3. Stem-group remaining media files and create new `<stem>.tl.json` sidecars.
        for (stem, mut files) in media_by_stem {
            if governed_stems.contains(&stem) {
                continue;
            }
            files.retain(|(fname, _, _)| !governed_files.contains(fname));
            if files.is_empty() {
                continue;
            }
            files.sort_by(|a, b| a.0.cmp(&b.0));

            let sidecar_name = format!("{stem}.tl.json");
            let sidecar_rel: RelFilePath = match sidecar_name.parse() {
                Ok(p) => p,
                Err(err) => {
                    report.warnings.push(ImportWarning {
                        path: abs_dir.join(&sidecar_name),
                        reason: err.to_string(),
                    });
                    continue;
                }
            };

            let mut renditions = Vec::with_capacity(files.len());
            let mut mtimes = BTreeMap::new();
            let mut extracted = ExtractedMetadata::default();

            for (file_name, format, full_path) in &files {
                let rel_file: RelFilePath = match file_name.parse() {
                    Ok(p) => p,
                    Err(err) => {
                        report.warnings.push(ImportWarning {
                            path: full_path.clone(),
                            reason: err.to_string(),
                        });
                        continue;
                    }
                };
                let (bytes, hash) = match hash_file_streaming(full_path) {
                    Ok(pair) => pair,
                    Err(err) => {
                        report.warnings.push(ImportWarning {
                            path: full_path.clone(),
                            reason: err.to_string(),
                        });
                        continue;
                    }
                };
                if let Some(m) = file_mtime_secs(full_path) {
                    mtimes.insert(rel_file.clone(), m);
                }

                let probe = probe_image_file(full_path, *format, options.parse_xmp);
                for warn in probe.warnings {
                    report.warnings.push(ImportWarning {
                        path: full_path.clone(),
                        reason: warn,
                    });
                }
                if options.parse_xmp {
                    extracted.merge_from(probe.metadata);
                }

                renditions.push(Rendition {
                    filename: rel_file,
                    format: *format,
                    role: format.default_role(),
                    is_primary: false,
                    width: probe.width,
                    height: probe.height,
                    bytes,
                    blake3: hash,
                });
            }

            if renditions.is_empty() {
                continue;
            }

            // Deterministically mark canonical primary rendition (`png > webp > jpg > avif > jxl > other > source`).
            if let Some(primary_name) = primary_rendition(&renditions).map(|r| r.filename.clone()) {
                for r in &mut renditions {
                    r.is_primary = r.filename == primary_name;
                }
            }

            // Parse companion `.xmp` files (`<stem>.xmp` and `<filename>.xmp`) if enabled.
            if options.parse_xmp {
                let mut xmp_candidates = vec![abs_dir.join(format!("{stem}.xmp"))];
                for (file_name, _, _) in &files {
                    xmp_candidates.push(abs_dir.join(format!("{file_name}.xmp")));
                }
                for xmp_path in xmp_candidates {
                    if !xmp_path.exists() {
                        continue;
                    }
                    match parse_xmp_file(&xmp_path) {
                        Ok(meta) => {
                            // Companion .xmp takes precedence over embedded metadata.
                            let mut merged = meta;
                            merged.merge_from(extracted);
                            extracted = merged;
                        }
                        Err(err) => {
                            report.warnings.push(ImportWarning {
                                path: xmp_path,
                                reason: err.to_string(),
                            });
                        }
                    }
                }
            }

            let mut tags = Tags::default();
            let mut custom_fields = CustomFields::new();
            let mut agent_notes = Vec::new();

            if options.parse_xmp {
                for raw_subject in extracted
                    .subjects
                    .iter()
                    .chain(extracted.hierarchical_subjects.iter())
                {
                    if let Some((is_collection, tag_name)) =
                        config.import.classify_subject(raw_subject)
                    {
                        if is_collection {
                            if !tags.collection.contains(&tag_name) {
                                tags.collection.push(tag_name);
                            }
                        } else if !tags.user.contains(&tag_name) {
                            tags.user.push(tag_name);
                        }
                    }
                }
                if let Some(ref label) = extracted.label
                    && let Some(state_slug) = config.import.map_xmp_label(label)
                    && !tags.state.contains(&state_slug)
                {
                    tags.state.push(state_slug);
                }
                if let Some(desc) = extracted.description.as_ref() {
                    agent_notes.push(AgentNote {
                        id: NoteId::new(),
                        author: "xmp-import".to_owned(),
                        created_at: Utc::now(),
                        body: desc.clone(),
                    });
                }
                if let Some(rating) = extracted.rating
                    && let Some(num) = if rating.fract() == 0.0 {
                        Some(serde_json::Number::from(rating as i64))
                    } else {
                        serde_json::Number::from_f64(rating)
                    }
                {
                    custom_fields.insert("rating".to_owned(), CustomFieldValue::Number(num));
                    needs_rating_def = true;
                }
            }

            let primary_filename = primary_rendition(&renditions).map(|r| r.filename.clone());
            let rendition_count = renditions.len();
            let asset = LogicalAsset {
                asset_id: AssetId::new(),
                stem: stem.clone(),
                title: extracted.title,
                stack_id: None,
                variant_label: None,
                order: None,
                parent_asset_id: None,
                updated_at: Utc::now(),
                tags,
                custom_fields,
                agent_notes,
                renditions,
            };

            if !options.dry_run {
                if needs_rating_def && db.get_custom_field_def("rating")?.is_none() {
                    db.define_custom_field(
                        paths,
                        &CustomFieldDef {
                            key: "rating".to_owned(),
                            label: "Rating".to_owned(),
                            field_type: CustomFieldType::Number,
                            options: Vec::new(),
                            sort_order: 0,
                        },
                    )?;
                }
                let mut sidecar = Sidecar::Asset(asset);
                let sidecar_path = sidecar_rel.under(&abs_dir);
                sidecar.write(&sidecar_path)?;
                if let Sidecar::Asset(saved_asset) = sidecar {
                    db.upsert_asset_sidecar(
                        owning_root.id,
                        &folder_rel,
                        &sidecar_rel,
                        &saved_asset,
                        &mtimes,
                    )?;
                }
            }

            report.assets_created += 1;
            report.renditions_indexed += rendition_count;
            report.planned.push(PlannedAssetImport {
                folder: folder_rel.clone(),
                stem,
                sidecar_rel_path: sidecar_rel,
                action: ImportAction::CreateSidecar,
                rendition_count,
                primary_filename,
            });
        }
    }

    Ok(report)
}

fn hash_file_streaming(path: &Path) -> Result<(u64, ContentHash), io::Error> {
    let mut file = File::open(path)?;
    let bytes = file.metadata()?.len();
    let mut hasher = blake3::Hasher::new();
    io::copy(&mut file, &mut hasher)?;
    Ok((bytes, ContentHash::from(hasher.finalize())))
}

fn file_mtime_secs(path: &Path) -> Option<i64> {
    let modified = fs::metadata(path).ok()?.modified().ok()?;
    let dur = modified.duration_since(UNIX_EPOCH).ok()?;
    i64::try_from(dur.as_secs()).ok()
}

fn path_to_rel_folder_string(rel: &Path) -> String {
    let mut parts = Vec::new();
    for comp in rel.components() {
        if let std::path::Component::Normal(os) = comp
            && let Some(s) = os.to_str()
        {
            parts.push(s);
        }
    }
    parts.join("/")
}
