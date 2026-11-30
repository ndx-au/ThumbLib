use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use craft_docpath::names::{is_plain_file_name, is_reserved_device_name};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid portable relative path {0:?}")]
pub struct InvalidRelativePath(String);

pub(crate) fn is_portable_component(name: &str) -> bool {
    is_plain_file_name(name)
        && !name.contains([':', '<', '>', '"', '|', '?', '*'])
        && !name.chars().any(char::is_control)
        && !is_reserved_device_name(name.split('.').next().unwrap_or_default().trim_end())
}

macro_rules! relative_path {
    ($name:ident, $allow_root:expr) => {
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            pub fn as_str(&self) -> &str {
                &self.0
            }

            /// Convert the validated slash-separated representation at the OS boundary.
            pub fn to_native_path(&self) -> PathBuf {
                if self.0.is_empty() {
                    return PathBuf::new();
                }
                self.0.split('/').collect()
            }

            pub fn under(&self, directory: &Path) -> PathBuf {
                directory.join(self.to_native_path())
            }
        }

        impl TryFrom<String> for $name {
            type Error = InvalidRelativePath;

            fn try_from(text: String) -> Result<Self, Self::Error> {
                if ($allow_root && text.is_empty()) || text.split('/').all(is_portable_component) {
                    return Ok(Self(text));
                }
                Err(InvalidRelativePath(text))
            }
        }

        impl FromStr for $name {
            type Err = InvalidRelativePath;

            fn from_str(text: &str) -> Result<Self, Self::Err> {
                Self::try_from(text.to_owned())
            }
        }

        impl From<$name> for String {
            fn from(path: $name) -> Self {
                path.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

relative_path!(RelFilePath, false);
// The empty folder path denotes the library root. File paths always identify a file.
relative_path!(RelFolderPath, true);
