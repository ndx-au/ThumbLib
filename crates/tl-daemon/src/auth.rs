//! Local bearer token generation (`0600` on Unix) and constant-time `axum` auth middleware.

use std::fs;
use std::path::Path;
use std::sync::Arc;

use axum::Json;
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::json;
use subtle::ConstantTimeEq;

use crate::error::DaemonError;

/// Length of the random bearer token in raw bytes (64 hex chars).
const TOKEN_BYTES: usize = 32;

/// Load an existing `daemon.token` or atomically generate a new cryptographically random token
/// with `0600` permissions on Unix.
pub fn ensure_daemon_token(path: &Path) -> Result<String, DaemonError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| DaemonError::io(parent, err))?;
    }

    if path.exists() {
        let existing = fs::read_to_string(path).map_err(|err| DaemonError::io(path, err))?;
        let trimmed = existing.trim();
        if trimmed.len() >= 32 && trimmed.bytes().all(|b| b.is_ascii_graphic()) {
            enforce_owner_only_permissions(path)?;
            return Ok(trimmed.to_owned());
        }
    }

    let token = generate_random_token()?;
    let payload = format!("{token}\n");
    craft_atomic::atomic_write(path, payload.as_bytes())
        .map_err(|err| DaemonError::io(path, err))?;
    enforce_owner_only_permissions(path)?;
    Ok(token)
}

/// Read an existing `daemon.token` without creating one.
pub fn read_daemon_token(path: &Path) -> Result<String, DaemonError> {
    let raw = fs::read_to_string(path).map_err(|err| DaemonError::io(path, err))?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(DaemonError::Unauthorized(format!(
            "daemon token file `{}` is empty",
            path.display()
        )));
    }
    Ok(trimmed.to_owned())
}

fn generate_random_token() -> Result<String, DaemonError> {
    let mut raw = [0u8; TOKEN_BYTES];
    getrandom::fill(&mut raw).map_err(|err| DaemonError::TokenGeneration(err.to_string()))?;
    let mut hex = String::with_capacity(TOKEN_BYTES * 2);
    for byte in raw {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    Ok(hex)
}

#[cfg(unix)]
pub(crate) fn enforce_owner_only_permissions(path: &Path) -> Result<(), DaemonError> {
    use std::os::unix::fs::PermissionsExt as _;
    let perms = fs::Permissions::from_mode(0o600);
    fs::set_permissions(path, perms).map_err(|err| DaemonError::io(path, err))
}

#[cfg(not(unix))]
pub(crate) fn enforce_owner_only_permissions(_path: &Path) -> Result<(), DaemonError> {
    Ok(())
}

/// Constant-time check for an `Authorization: Bearer <token>` header value.
pub fn verify_bearer_header(header_value: Option<&str>, expected_token: &str) -> bool {
    let Some(raw) = header_value else {
        return false;
    };
    let Some(supplied) = raw.strip_prefix("Bearer ") else {
        return false;
    };
    let supplied_bytes = supplied.trim().as_bytes();
    let expected_bytes = expected_token.as_bytes();
    if supplied_bytes.len() != expected_bytes.len() {
        return false;
    }
    bool::from(supplied_bytes.ct_eq(expected_bytes))
}

#[derive(Clone)]
pub struct AuthState {
    expected_token: Arc<String>,
}

impl AuthState {
    pub fn new(token: String) -> Self {
        Self {
            expected_token: Arc::new(token),
        }
    }

    pub fn token(&self) -> &str {
        self.expected_token.as_str()
    }
}

/// Axum middleware enforcing `Authorization: Bearer <token>` on all protected routes.
pub async fn require_bearer_auth(
    State(auth): State<AuthState>,
    request: Request,
    next: Next,
) -> Response {
    let auth_header = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    if !verify_bearer_header(auth_header, auth.token()) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "error": "unauthorized",
                "message": "missing or invalid Authorization: Bearer <token> header"
            })),
        )
            .into_response();
    }
    next.run(request).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_generation_and_constant_time_verification() {
        let dir = tempfile::tempdir().expect("tempdir");
        let token_path = dir.path().join("daemon.token");
        let t1 = ensure_daemon_token(&token_path).expect("create token");
        assert_eq!(t1.len(), 64);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&token_path)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Calling again reuses the same token.
        let t2 = ensure_daemon_token(&token_path).expect("reuse token");
        assert_eq!(t1, t2);

        assert!(verify_bearer_header(Some(&format!("Bearer {t1}")), &t1));
        assert!(!verify_bearer_header(None, &t1));
        assert!(!verify_bearer_header(Some("Bearer wrong"), &t1));
        assert!(!verify_bearer_header(Some(&t1), &t1));
    }
}
