//! Platform adapters: OS appearance tracking (`craft-platform`), native folder picker
//! (`craft-dialogs`), and OS file-manager reveal (`craft-platform::open`).

use std::path::{Path, PathBuf};

use craft_dialogs::{Answer, Dialogs, FileDialog, Kind, Request};
use craft_platform::appearance::Theme as SystemTheme;
use egui::Visuals;
use tl_core::config::ThemePreference;

/// Continuation tag for non-blocking `craft-dialogs` requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogContinuation {
    AddLibraryRoot,
}

/// Thin wrapper over `craft_dialogs::Dialogs` supporting deterministic test overrides.
pub struct FolderPicker {
    dialogs: Dialogs<DialogContinuation>,
}

impl Default for FolderPicker {
    fn default() -> Self {
        Self::new()
    }
}

impl FolderPicker {
    pub fn new() -> Self {
        Self::with_wake(craft_dialogs::Wake::new(|| {}))
    }

    pub fn with_wake(wake: craft_dialogs::Wake) -> Self {
        Self {
            dialogs: Dialogs::new(wake),
        }
    }

    /// Install a deterministic test override that answers folder requests without opening OS UI.
    pub fn with_override(mut self, handler: impl FnMut(&Request) -> Answer + 'static) -> Self {
        self.dialogs.set_override(Some(Box::new(handler)));
        self
    }

    /// Queue a native folder selection dialog for adding a Library Root.
    pub fn request_library_root(&mut self, start_dir: Option<PathBuf>) {
        let mut dialog = FileDialog::new(Kind::Folder);
        dialog.title = Some("Select ThumbLib Library Root".to_owned());
        dialog.directory = start_dir;
        self.dialogs.ask(dialog, DialogContinuation::AddLibraryRoot);
    }

    /// Pump any queued dialog requests without a parent window handle (for headless overrides
    /// or standalone folder dialogs).
    pub fn pump_headless(&mut self) {
        self.dialogs.show_pending::<eframe::Frame>(None);
    }

    /// Drain completed folder dialog answers.
    pub fn take_answers(&mut self) -> Vec<(DialogContinuation, Option<PathBuf>)> {
        self.dialogs
            .take_answers()
            .into_iter()
            .map(|(cont, answer)| {
                let path = match answer {
                    Answer::Paths(paths) => paths.into_iter().next(),
                    _ => None,
                };
                (cont, path)
            })
            .collect()
    }

    pub fn dialogs_mut(&mut self) -> &mut Dialogs<DialogContinuation> {
        &mut self.dialogs
    }
}

/// Resolve the active `egui::Visuals` from user `ThemePreference` and optional OS appearance.
pub fn resolve_visuals(pref: ThemePreference, system_theme: Option<SystemTheme>) -> Visuals {
    match pref {
        ThemePreference::Dark => Visuals::dark(),
        ThemePreference::Light => Visuals::light(),
        ThemePreference::System => match system_theme {
            Some(SystemTheme::Light) => Visuals::light(),
            Some(SystemTheme::Dark) | None => Visuals::dark(),
        },
    }
}

/// Reveal `path` in the native OS file manager via `craft-platform::open::reveal`.
pub fn reveal_in_file_manager(path: &Path) -> Result<(), String> {
    craft_platform::open::reveal(path)
}
