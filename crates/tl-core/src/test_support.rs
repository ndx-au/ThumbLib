//! Cross-platform disk-backed temporary directories for tests and local harnesses.
//!
//! On Unix this prefers `/var/tmp` (typically disk-backed) over the process default
//! temp directory, which is often `/tmp` and may be a RAM-backed tmpfs. If
//! `/var/tmp` is missing or unusable, it falls back to the system temp directory.
//! On Windows it always uses the system temp directory.

use tempfile::{Builder, TempDir};

/// Create a temporary directory, preferring disk-backed `/var/tmp` on Unix.
pub fn disk_tempdir() -> std::io::Result<TempDir> {
    disk_tempdir_with_prefix("thumblib-")
}

/// Same as [`disk_tempdir`], with a custom directory-name prefix.
pub fn disk_tempdir_with_prefix(prefix: &str) -> std::io::Result<TempDir> {
    #[cfg(unix)]
    {
        use std::path::Path;
        if Path::new("/var/tmp").is_dir()
            && let Ok(dir) = Builder::new().prefix(prefix).tempdir_in("/var/tmp")
        {
            return Ok(dir);
        }
    }
    Builder::new().prefix(prefix).tempdir()
}
