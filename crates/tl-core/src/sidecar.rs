//! Version 1 JSON sidecars with bounded reads and atomic writes.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_path_to_error::Segment;
use thiserror::Error;

use crate::domain::{LogicalAsset, Rendition, Stack, is_portable_component};

pub const SCHEMA_VERSION: u64 = 1;
pub const MAX_SIDECAR_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 32;

#[derive(Debug, Error)]
pub enum SidecarError {
    #[error("sidecar exceeds the {MAX_SIDECAR_BYTES}-byte limit")]
    TooLarge,
    #[error("sidecar exceeds the JSON depth limit of {MAX_JSON_DEPTH}")]
    TooDeep,
    #[error("unsupported sidecar schema version {0}")]
    UnsupportedSchemaVersion(u64),
    #[error("unknown sidecar kind {0:?}")]
    UnknownKind(String),
    #[error("invalid sidecar JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid rendition path at {location}: {source}")]
    InvalidRelativePath {
        location: String,
        source: serde_json::Error,
    },
    #[error("invalid asset stem {0:?}")]
    InvalidAssetStem(String),
    #[error("{0}")]
    InvalidContents(&'static str),
    #[error("expected a .{suffix} sidecar file, got {path}")]
    InvalidDestination { path: PathBuf, suffix: &'static str },
    #[error("sidecar path must identify a regular file: {0}")]
    InvalidFile(PathBuf),
    #[error("could not access sidecar {path}: {source}")]
    Io { path: PathBuf, source: io::Error },
}

impl SidecarError {
    fn io(path: &Path, source: io::Error) -> Self {
        Self::Io {
            path: path.to_owned(),
            source,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sidecar {
    Asset(LogicalAsset),
    Stack(Stack),
}

#[derive(Deserialize)]
struct VersionHeader {
    schema_version: u64,
}

#[derive(Deserialize)]
struct Header {
    kind: String,
}

#[derive(Serialize)]
struct Document<'a, T> {
    schema_version: u64,
    kind: &'static str,
    #[serde(flatten)]
    payload: &'a T,
}

impl Sidecar {
    pub fn decode(bytes: &[u8]) -> Result<Self, SidecarError> {
        check_json_budget(bytes)?;
        let version: VersionHeader = serde_json::from_slice(bytes)?;
        if version.schema_version != SCHEMA_VERSION {
            return Err(SidecarError::UnsupportedSchemaVersion(
                version.schema_version,
            ));
        }
        let header: Header = serde_json::from_slice(bytes)?;
        let kind = header.kind;
        let sidecar = match kind.as_str() {
            "asset" => Self::Asset(decode_payload(bytes)?),
            "stack" => Self::Stack(decode_payload(bytes)?),
            _ => return Err(SidecarError::UnknownKind(kind)),
        };
        sidecar.validate()?;
        Ok(sidecar)
    }

    /// Serialize an in-memory document with its existing timestamp.
    pub fn encode(&self) -> Result<Vec<u8>, SidecarError> {
        self.validate()?;
        let mut bytes = match self {
            Self::Asset(payload) => encode_document("asset", payload)?,
            Self::Stack(payload) => encode_document("stack", payload)?,
        };
        bytes.push(b'\n');
        check_json_budget(&bytes)?;
        Ok(bytes)
    }

    pub fn read(path: &Path) -> Result<Self, SidecarError> {
        check_regular_file(path, false)?;
        let file = File::open(path).map_err(|source| SidecarError::io(path, source))?;
        if file
            .metadata()
            .map_err(|source| SidecarError::io(path, source))?
            .len()
            > MAX_SIDECAR_BYTES as u64
        {
            return Err(SidecarError::TooLarge);
        }
        let mut bytes = Vec::new();
        file.take(MAX_SIDECAR_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|source| SidecarError::io(path, source))?;
        Self::decode(&bytes)
    }

    /// Atomically save and stamp the timestamp returned to the index caller.
    pub fn write(&mut self, path: &Path) -> Result<DateTime<Utc>, SidecarError> {
        self.validate_destination(path)?;
        check_regular_file(path, true)?;
        self.publish(path, craft_atomic::atomic_write)
    }

    /// Atomically publish a new sidecar without replacing an existing path.
    pub(crate) fn write_new(&mut self, path: &Path) -> Result<DateTime<Utc>, SidecarError> {
        self.validate_destination(path)?;
        check_regular_file(path, true)?;
        self.publish(path, craft_atomic::write_new)
    }

    /// Publish previously validated, timestamped journal bytes without changing note or stack identity.
    pub(crate) fn publish_encoded(
        &self, path: &Path, bytes: &[u8], create: bool,
    ) -> Result<(), SidecarError> {
        self.validate_destination(path)?;
        check_regular_file(path, true)?;
        let result = if create {
            craft_atomic::write_new(path, bytes)
        } else {
            craft_atomic::atomic_write(path, bytes)
        };
        result.map_err(|source| SidecarError::io(path, source))
    }

    fn validate_destination(&self, path: &Path) -> Result<(), SidecarError> {
        let suffix = match self {
            Self::Asset(_) => "tl.json",
            Self::Stack(_) => "tlstack.json",
        };
        let valid_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                name.strip_suffix(suffix)
                    .and_then(|stem| stem.strip_suffix('.'))
                    .is_some_and(is_portable_component)
            });
        if !valid_name {
            return Err(SidecarError::InvalidDestination {
                path: path.to_owned(),
                suffix,
            });
        }
        Ok(())
    }

    fn publish(
        &mut self,
        path: &Path,
        write: impl FnOnce(&Path, &[u8]) -> io::Result<()>,
    ) -> Result<DateTime<Utc>, SidecarError> {
        let now = Utc::now();
        let previous = std::mem::replace(self.updated_at_mut(), now);
        let result = self
            .encode()
            .and_then(|bytes| write(path, &bytes).map_err(|source| SidecarError::io(path, source)));
        if let Err(error) = result {
            *self.updated_at_mut() = previous;
            return Err(error);
        }
        Ok(now)
    }

    pub fn updated_at(&self) -> DateTime<Utc> {
        match self {
            Self::Asset(asset) => asset.updated_at,
            Self::Stack(stack) => stack.updated_at,
        }
    }

    pub(crate) fn updated_at_mut(&mut self) -> &mut DateTime<Utc> {
        match self {
            Self::Asset(asset) => &mut asset.updated_at,
            Self::Stack(stack) => &mut stack.updated_at,
        }
    }

    fn validate(&self) -> Result<(), SidecarError> {
        match self {
            Self::Asset(asset) => {
                if !is_portable_component(&asset.stem) {
                    return Err(SidecarError::InvalidAssetStem(asset.stem.clone()));
                }
                validate_renditions(&asset.renditions)
            }
            Self::Stack(stack) => {
                let mut ids = HashSet::new();
                let mut orders = HashSet::new();
                for member in &stack.members {
                    if !ids.insert(member.asset_id) {
                        return Err(SidecarError::InvalidContents(
                            "stack member IDs must be unique",
                        ));
                    }
                    if !orders.insert(member.order) {
                        return Err(SidecarError::InvalidContents(
                            "stack member orders must be unique",
                        ));
                    }
                    validate_renditions(&member.renditions)?;
                }
                if !ids.contains(&stack.cover_asset_id) {
                    return Err(SidecarError::InvalidContents(
                        "stack cover must refer to a member",
                    ));
                }
                Ok(())
            }
        }
    }
}

fn validate_renditions(renditions: &[Rendition]) -> Result<(), SidecarError> {
    if renditions.is_empty() {
        return Err(SidecarError::InvalidContents(
            "an asset must have at least one rendition",
        ));
    }
    let mut seen = HashSet::new();
    for rendition in renditions {
        if !seen.insert(&rendition.filename) {
            return Err(SidecarError::InvalidContents(
                "rendition paths must be unique within an asset",
            ));
        }
    }
    if renditions
        .iter()
        .filter(|rendition| rendition.is_primary)
        .nth(1)
        .is_some()
    {
        return Err(SidecarError::InvalidContents(
            "an asset can have at most one explicit primary rendition",
        ));
    }
    Ok(())
}

fn encode_document<T: Serialize>(
    kind: &'static str,
    payload: &T,
) -> Result<Vec<u8>, serde_json::Error> {
    serde_json::to_vec_pretty(&Document {
        schema_version: SCHEMA_VERSION,
        kind,
        payload,
    })
}

fn decode_payload<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, SidecarError> {
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    serde_path_to_error::deserialize(&mut deserializer).map_err(|error| {
        if is_rendition_filename_path(error.path()) {
            return SidecarError::InvalidRelativePath {
                location: error.path().to_string(),
                source: error.into_inner(),
            };
        }
        SidecarError::Json(error.into_inner())
    })
}

fn is_rendition_filename_path(path: &serde_path_to_error::Path) -> bool {
    let segments: Vec<_> = path
        .iter()
        .map(|segment| match segment {
            Segment::Map { key } => Some(key.as_str()),
            Segment::Seq { .. } => None,
            Segment::Enum { .. } | Segment::Unknown => Some(""),
        })
        .collect();
    segments.as_slice() == [Some("renditions"), None, Some("filename")]
        || segments.as_slice()
            == [
                Some("members"),
                None,
                Some("renditions"),
                None,
                Some("filename"),
            ]
}

fn check_regular_file(path: &Path, allow_missing: bool) -> Result<(), SidecarError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => Ok(()),
        Ok(_) => Err(SidecarError::InvalidFile(path.to_owned())),
        Err(source) if allow_missing && source.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(SidecarError::io(path, source)),
    }
}

fn check_json_budget(bytes: &[u8]) -> Result<(), SidecarError> {
    if bytes.len() > MAX_SIDECAR_BYTES {
        return Err(SidecarError::TooLarge);
    }
    let mut depth = 0_usize;
    let mut in_string = false;
    let mut escaped = false;
    for byte in bytes {
        if escaped {
            escaped = false;
        } else if in_string {
            match byte {
                b'\\' => escaped = true,
                b'"' => in_string = false,
                _ => {}
            }
        } else {
            match byte {
                b'"' => in_string = true,
                b'[' | b'{' => {
                    depth += 1;
                    if depth > MAX_JSON_DEPTH {
                        return Err(SidecarError::TooDeep);
                    }
                }
                b']' | b'}' => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
    }
    // The JSON parser checks bracket matching, escape validity and trailing input.
    Ok(())
}
