use std::num::NonZeroU32;

use serde::{Deserialize, Serialize};

use super::RelFilePath;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ContentHash(blake3::Hash);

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
            "psd" => Self::Psd,
            "kra" => Self::Kra,
            "af" | "afphoto" | "afdesign" => Self::Af,
            _ => return None,
        })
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
