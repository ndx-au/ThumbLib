use std::fmt;
use std::num::NonZeroU32;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use super::RelFilePath;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ContentHash(blake3::Hash);

impl ContentHash {
    pub fn as_hex(&self) -> String {
        self.0.to_hex().to_string()
    }
}

impl fmt::Display for ContentHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0.to_hex().as_str())
    }
}

impl From<blake3::Hash> for ContentHash {
    fn from(value: blake3::Hash) -> Self {
        Self(value)
    }
}

impl TryFrom<String> for ContentHash {
    type Error = blake3::HexError;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        blake3::Hash::from_hex(text).map(Self)
    }
}

impl From<ContentHash> for String {
    fn from(value: ContentHash) -> Self {
        value.0.to_hex().to_string()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RenditionFormat {
    Png,
    Webp,
    Jpg,
    Avif,
    Jxl,
    Heif,
    Svg,
    Svgz,
    Gif,
    Bmp,
    Tiff,
    Tga,
    Ico,
    Pcraft,
    Psd,
    Kra,
    Af,
}

impl RenditionFormat {
    pub fn from_extension(extension: &str) -> Option<Self> {
        Some(match extension.to_ascii_lowercase().as_str() {
            "png" => Self::Png,
            "webp" => Self::Webp,
            "jpg" | "jpeg" => Self::Jpg,
            "avif" => Self::Avif,
            "jxl" => Self::Jxl,
            "heif" | "heic" => Self::Heif,
            "svg" => Self::Svg,
            "svgz" => Self::Svgz,
            "gif" => Self::Gif,
            "bmp" => Self::Bmp,
            "tiff" | "tif" => Self::Tiff,
            "tga" => Self::Tga,
            "ico" => Self::Ico,
            "pcraft" => Self::Pcraft,
            "psd" | "psb" => Self::Psd,
            "kra" | "krz" => Self::Kra,
            "af" | "afphoto" | "afdesign" | "afpub" => Self::Af,
            _ => return None,
        })
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Webp => "webp",
            Self::Jpg => "jpg",
            Self::Avif => "avif",
            Self::Jxl => "jxl",
            Self::Heif => "heif",
            Self::Svg => "svg",
            Self::Svgz => "svgz",
            Self::Gif => "gif",
            Self::Bmp => "bmp",
            Self::Tiff => "tiff",
            Self::Tga => "tga",
            Self::Ico => "ico",
            Self::Pcraft => "pcraft",
            Self::Psd => "psd",
            Self::Kra => "kra",
            Self::Af => "af",
        }
    }

    pub const fn is_layered_source(self) -> bool {
        matches!(self, Self::Pcraft | Self::Psd | Self::Kra | Self::Af)
    }

    pub fn default_role(self) -> RenditionRole {
        match self {
            Self::Pcraft | Self::Psd | Self::Kra | Self::Af => RenditionRole::Source,
            Self::Png | Self::Tiff | Self::Bmp | Self::Tga | Self::Svg | Self::Svgz => {
                RenditionRole::Master
            }
            Self::Webp
            | Self::Jpg
            | Self::Avif
            | Self::Jxl
            | Self::Heif
            | Self::Gif
            | Self::Ico => RenditionRole::Export,
        }
    }

    fn primary_priority(self) -> u8 {
        match self {
            Self::Png => 0,
            Self::Webp => 1,
            Self::Jpg => 2,
            Self::Avif => 3,
            Self::Jxl => 4,
            Self::Heif
            | Self::Svg
            | Self::Svgz
            | Self::Gif
            | Self::Bmp
            | Self::Tiff
            | Self::Tga
            | Self::Ico => 5,
            Self::Pcraft | Self::Psd | Self::Kra | Self::Af => 6,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RenditionRole {
    Source,
    Master,
    Export,
}

impl RenditionRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Source => "source",
            Self::Master => "master",
            Self::Export => "export",
        }
    }
}

impl FromStr for RenditionRole {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text.to_ascii_lowercase().as_str() {
            "source" => Ok(Self::Source),
            "master" => Ok(Self::Master),
            "export" => Ok(Self::Export),
            _ => Err(format!("invalid rendition role {text:?}")),
        }
    }
}

impl FromStr for RenditionFormat {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::from_extension(text).ok_or_else(|| format!("invalid rendition format {text:?}"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rendition {
    pub filename: RelFilePath,
    pub format: RenditionFormat,
    pub role: RenditionRole,
    #[serde(default)]
    pub is_primary: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<NonZeroU32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<NonZeroU32>,
    pub bytes: u64,
    pub blake3: ContentHash,
}

/// Resolve an explicit primary or choose a fallback by format and then stored path.
pub fn primary_rendition(renditions: &[Rendition]) -> Option<&Rendition> {
    renditions.iter().min_by(|left, right| {
        (
            !left.is_primary,
            left.format.primary_priority(),
            &left.filename,
        )
            .cmp(&(
                !right.is_primary,
                right.format.primary_priority(),
                &right.filename,
            ))
    })
}
