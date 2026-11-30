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

        impl $name {
            pub fn new() -> Self {
                Self(Ulid::new())
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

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
domain_id!(FolderId);
domain_id!(TagId);
domain_id!(RenditionId);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryRoot {
    pub id: RootId,
    pub label: String,
    abs_path: PathBuf,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, thiserror::Error)]
#[error("library root must be an absolute OS directory: {0}")]
pub struct InvalidRootPath(pub PathBuf);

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TagNamespace {
    User,
    Collection,
    State,
}

impl TagNamespace {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Collection => "collection",
            Self::State => "state",
        }
    }
}

impl fmt::Display for TagNamespace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid tag namespace {0:?}; expected one of user, collection, state")]
pub struct InvalidTagNamespace(pub String);

impl FromStr for TagNamespace {
    type Err = InvalidTagNamespace;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text.to_ascii_lowercase().as_str() {
            "user" => Ok(Self::User),
            "collection" => Ok(Self::Collection),
            "state" => Ok(Self::State),
            _ => Err(InvalidTagNamespace(text.to_owned())),
        }
    }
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

impl CustomFieldType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::MultilineText => "multiline_text",
            Self::Number => "number",
            Self::Boolean => "boolean",
            Self::SingleSelect => "single_select",
            Self::Date => "date",
            Self::Url => "url",
        }
    }
}

impl fmt::Display for CustomFieldType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "invalid custom field type {0:?}; expected one of text, multiline_text, number, boolean, single_select, date, url"
)]
pub struct InvalidCustomFieldType(pub String);

impl FromStr for CustomFieldType {
    type Err = InvalidCustomFieldType;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text.to_ascii_lowercase().as_str() {
            "text" => Ok(Self::Text),
            "multiline_text" => Ok(Self::MultilineText),
            "number" => Ok(Self::Number),
            "boolean" => Ok(Self::Boolean),
            "single_select" => Ok(Self::SingleSelect),
            "date" => Ok(Self::Date),
            "url" => Ok(Self::Url),
            _ => Err(InvalidCustomFieldType(text.to_owned())),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid value for custom field {key:?} ({expected}): {reason}")]
pub struct InvalidCustomFieldValue {
    pub key: String,
    pub expected: CustomFieldType,
    pub reason: String,
}

impl CustomFieldDef {
    pub fn validate_value(&self, value: &CustomFieldValue) -> Result<(), InvalidCustomFieldValue> {
        let err = |reason: String| InvalidCustomFieldValue {
            key: self.key.clone(),
            expected: self.field_type,
            reason,
        };
        match (self.field_type, value) {
            (CustomFieldType::Text | CustomFieldType::MultilineText, CustomFieldValue::Text(_)) => {
                Ok(())
            }
            (CustomFieldType::Number, CustomFieldValue::Number(n)) => {
                if n.as_f64().is_some_and(f64::is_finite) {
                    Ok(())
                } else {
                    Err(err("number must be finite".to_owned()))
                }
            }
            (CustomFieldType::Boolean, CustomFieldValue::Boolean(_)) => Ok(()),
            (CustomFieldType::SingleSelect, CustomFieldValue::Text(s)) => {
                if self.options.is_empty() || self.options.iter().any(|opt| opt == s) {
                    Ok(())
                } else {
                    Err(err(format!(
                        "value {s:?} is not in allowed options {:?}",
                        self.options
                    )))
                }
            }
            (CustomFieldType::Date, CustomFieldValue::Text(s)) => {
                if chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok() {
                    Ok(())
                } else {
                    Err(err(format!("expected YYYY-MM-DD date, got {s:?}")))
                }
            }
            (CustomFieldType::Url, CustomFieldValue::Text(s)) => {
                if (s.starts_with("http://") || s.starts_with("https://")) && s.len() > 8 {
                    Ok(())
                } else {
                    Err(err(format!("expected http:// or https:// URL, got {s:?}")))
                }
            }
            (_, other) => Err(err(format!(
                "type mismatch for value {other:?} (expected {})",
                self.field_type
            ))),
        }
    }

    pub fn parse_str_value(&self, raw: &str) -> Result<CustomFieldValue, InvalidCustomFieldValue> {
        let err = |reason: String| InvalidCustomFieldValue {
            key: self.key.clone(),
            expected: self.field_type,
            reason,
        };
        let value = match self.field_type {
            CustomFieldType::Text
            | CustomFieldType::MultilineText
            | CustomFieldType::SingleSelect
            | CustomFieldType::Date
            | CustomFieldType::Url => CustomFieldValue::Text(raw.to_owned()),
            CustomFieldType::Number => {
                let parsed: f64 = raw
                    .parse()
                    .map_err(|_| err(format!("expected a finite number, got {raw:?}")))?;
                if !parsed.is_finite() {
                    return Err(err(format!("expected a finite number, got {raw:?}")));
                }
                let num = if raw.contains('.') || raw.contains('e') || raw.contains('E') {
                    serde_json::Number::from_f64(parsed)
                        .ok_or_else(|| err(format!("non-representable number {raw:?}")))?
                } else if let Ok(i) = raw.parse::<i64>() {
                    serde_json::Number::from(i)
                } else {
                    serde_json::Number::from_f64(parsed)
                        .ok_or_else(|| err(format!("non-representable number {raw:?}")))?
                };
                CustomFieldValue::Number(num)
            }
            CustomFieldType::Boolean => match raw.to_ascii_lowercase().as_str() {
                "true" | "1" | "yes" => CustomFieldValue::Boolean(true),
                "false" | "0" | "no" => CustomFieldValue::Boolean(false),
                _ => return Err(err(format!("expected boolean (true/false), got {raw:?}"))),
            },
        };
        self.validate_value(&value)?;
        Ok(value)
    }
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

impl AgentNote {
    pub fn new(author: String, body: String) -> Self {
        Self {
            id: NoteId::new(),
            author,
            created_at: Utc::now(),
            body,
        }
    }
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
