//! Engine types shared by the library index and versioned sidecars.

mod paths;
mod rendition;

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use ulid::Ulid;

pub use paths::{InvalidRelativePath, RelFilePath, RelFolderPath};
pub use rendition::{ContentHash, Rendition, RenditionFormat, RenditionRole, primary_rendition};

pub(crate) use paths::is_portable_component;

macro_rules! domain_id {
    ($name:ident) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
        #[serde(transparent)]
        pub struct $name(Ulid);

        impl From<Ulid> for $name {
            fn from(value: Ulid) -> Self {
                Self(value)
            }
        }

        impl FromStr for $name {
            type Err = ulid::DecodeError;

            fn from_str(text: &str) -> Result<Self, Self::Err> {
                if text.len() != ulid::ULID_LEN {
                    return Err(ulid::DecodeError::InvalidLength);
                }
                // The first base32 digit has only three bits in a 128-bit ULID.
                if !matches!(text.as_bytes().first(), Some(b'0'..=b'7')) {
                    return Err(ulid::DecodeError::InvalidChar);
                }
                Ulid::from_string(text).map(Self)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                String::deserialize(deserializer)?
                    .parse()
                    .map_err(serde::de::Error::custom)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }
    };
}

domain_id!(AssetId);
domain_id!(StackId);
domain_id!(RootId);
domain_id!(NoteId);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryRoot {
    pub id: RootId,
    pub label: String,
    abs_path: PathBuf,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, thiserror::Error)]
#[error("library root must be an absolute OS directory: {0}")]
pub struct InvalidRootPath(PathBuf);

impl LibraryRoot {
    pub fn new(
        id: RootId,
        label: String,
        abs_path: PathBuf,
        created_at: DateTime<Utc>,
    ) -> Result<Self, InvalidRootPath> {
        if !abs_path.is_absolute() {
            return Err(InvalidRootPath(abs_path));
        }
        Ok(Self {
            id,
            label,
            abs_path,
            created_at,
        })
    }

    pub fn abs_path(&self) -> &Path {
        &self.abs_path
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogicalAsset {
    pub asset_id: AssetId,
    pub stem: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack_id: Option<StackId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_asset_id: Option<AssetId>,
    #[serde(with = "rfc3339_utc")]
    pub updated_at: DateTime<Utc>,
    #[serde(default)]
    pub tags: Tags,
    #[serde(default)]
    pub custom_fields: CustomFields,
    #[serde(default)]
    pub agent_notes: Vec<AgentNote>,
    pub renditions: Vec<Rendition>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stack {
    pub stack_id: StackId,
    pub title: String,
    pub cover_asset_id: AssetId,
    #[serde(with = "rfc3339_utc")]
    pub updated_at: DateTime<Utc>,
    #[serde(default)]
    pub tags: Tags,
    #[serde(default)]
    pub custom_fields: CustomFields,
    #[serde(default)]
    pub agent_notes: Vec<AgentNote>,
    pub members: Vec<StackMember>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackMember {
    pub asset_id: AssetId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant_label: Option<String>,
    pub order: u32,
    pub parent_asset_id: Option<AssetId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_override: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub custom_fields_override: CustomFields,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agent_notes: Vec<AgentNote>,
    pub renditions: Vec<Rendition>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TagNamespace {
    User,
    Collection,
    State,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tags {
    pub user: Vec<String>,
    pub collection: Vec<String>,
    pub state: Vec<String>,
}

impl Tags {
    pub fn in_namespace(&self, namespace: TagNamespace) -> &[String] {
        match namespace {
            TagNamespace::User => &self.user,
            TagNamespace::Collection => &self.collection,
            TagNamespace::State => &self.state,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomFieldDef {
    pub key: String,
    pub label: String,
    pub field_type: CustomFieldType,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    #[serde(default)]
    pub sort_order: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CustomFieldType {
    Text,
    MultilineText,
    Number,
    Boolean,
    SingleSelect,
    Date,
    Url,
}

/// The JSON representation stays scalar. Definitions distinguish the string-backed field kinds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CustomFieldValue {
    Text(String),
    Number(serde_json::Number),
    Boolean(bool),
}

pub type CustomFields = BTreeMap<String, CustomFieldValue>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentNote {
    pub id: NoteId,
    pub author: String,
    #[serde(with = "rfc3339_utc")]
    pub created_at: DateTime<Utc>,
    pub body: String,
}

mod rfc3339_utc {
    use chrono::{DateTime, Datelike, Utc};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub(super) fn serialize<S: Serializer>(
        timestamp: &DateTime<Utc>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        check_year(timestamp).map_err(serde::ser::Error::custom)?;
        timestamp.serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<DateTime<Utc>, D::Error> {
        let text = String::deserialize(deserializer)?;
        let timestamp = DateTime::parse_from_rfc3339(&text)
            .map_err(serde::de::Error::custom)?
            .to_utc();
        check_year(&timestamp).map_err(serde::de::Error::custom)?;
        Ok(timestamp)
    }

    fn check_year(timestamp: &DateTime<Utc>) -> Result<(), &'static str> {
        if !(0..=9999).contains(&timestamp.year()) {
            return Err("UTC timestamp year is outside the RFC 3339 range");
        }
        Ok(())
    }
}
