//! Clipboard abstraction (`arboard` on desktop + deterministic in-memory implementation for tests)
//! and modifier-key path formatting helpers.

use std::path::PathBuf;

use egui::Modifiers;
use tl_core::config::CopyPathModifier;

/// Injectable clipboard interface so `thumblib` uses `arboard` in production and
/// `MemoryClipboard` in deterministic headless tests.
pub trait ClipboardPort: Send {
    fn set_text(&mut self, text: &str) -> Result<(), String>;
    fn get_text(&mut self) -> Result<String, String>;
}

/// System clipboard backed by `arboard` (lazy-initialized so headless environments never fail at boot).
#[derive(Default)]
pub struct SystemClipboard {
    inner: Option<arboard::Clipboard>,
}

impl SystemClipboard {
    pub fn new() -> Self {
        Self { inner: None }
    }

    fn ensure(&mut self) -> Result<&mut arboard::Clipboard, String> {
        if self.inner.is_none() {
            let cb =
                arboard::Clipboard::new().map_err(|e| format!("clipboard unavailable: {e}"))?;
            self.inner = Some(cb);
        }
        self.inner
            .as_mut()
            .ok_or_else(|| "clipboard unavailable".to_owned())
    }
}

impl ClipboardPort for SystemClipboard {
    fn set_text(&mut self, text: &str) -> Result<(), String> {
        self.ensure()?
            .set_text(text.to_owned())
            .map_err(|e| format!("failed to write clipboard: {e}"))
    }

    fn get_text(&mut self) -> Result<String, String> {
        self.ensure()?
            .get_text()
            .map_err(|e| format!("failed to read clipboard: {e}"))
    }
}

/// Deterministic in-memory clipboard for headless unit/integration tests.
#[derive(Debug, Default, Clone)]
pub struct MemoryClipboard {
    pub content: Option<String>,
    pub write_count: usize,
}

impl MemoryClipboard {
    pub fn with_initial(text: impl Into<String>) -> Self {
        Self {
            content: Some(text.into()),
            write_count: 0,
        }
    }
}

impl ClipboardPort for MemoryClipboard {
    fn set_text(&mut self, text: &str) -> Result<(), String> {
        self.content = Some(text.to_owned());
        self.write_count = self.write_count.saturating_add(1);
        Ok(())
    }

    fn get_text(&mut self) -> Result<String, String> {
        Ok(self.content.clone().unwrap_or_default())
    }
}

/// Format one or more absolute filesystem paths for clipboard copy, optionally shell-quoting
/// each path for safe shell/prompt pasting.
pub fn format_copied_paths(paths: &[PathBuf], shell_quote: bool) -> String {
    paths
        .iter()
        .map(|p| {
            let raw = p.to_string_lossy();
            if shell_quote {
                shell_quote_path(&raw)
            } else {
                raw.into_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn shell_quote_path(raw: &str) -> String {
    if cfg!(windows) {
        let escaped = raw.replace('"', "\"\"");
        format!("\"{escaped}\"")
    } else {
        let escaped = raw.replace('\'', "'\\''");
        format!("'{escaped}'")
    }
}

/// Returns `true` when `mods` matches the user's configured modifier-key path-copy chord.
pub fn matches_copy_modifier(pref: CopyPathModifier, mods: Modifiers) -> bool {
    match pref {
        CopyPathModifier::AltClick => mods.alt && !mods.ctrl && !mods.command && !mods.shift,
        CopyPathModifier::CtrlShiftClick => (mods.ctrl || mods.command) && mods.shift && !mods.alt,
        CopyPathModifier::SuperClick => mods.mac_cmd && !mods.alt && !mods.shift,
    }
}
