//! Core studio keybinding registry powered by `craft-keymap`.

use std::collections::BTreeMap;

use craft_keymap::{
    Active, AssignError, Binding, Chord, CommandDef, CommandRef, Key as CraftKey, Keymap, Lookup,
    Mods as CraftMods, Overrides, Platform, Policy, Scope, Scopes,
};
use egui::{Event, Key as EguiKey, Modifiers};

/// Canonical keyboard-bound studio actions registered in `craft-keymap`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StudioAction {
    ToggleInspector,
    SelectAll,
    Escape,
    OpenLightbox,
    FitToScreen,
    ActualPixels,
    NextStackVariant,
    PrevStackVariant,
    ToggleYoutubeOverlay,
    CopySelectedPaths,
}

impl StudioAction {
    pub const ALL: [Self; 10] = [
        Self::ToggleInspector,
        Self::SelectAll,
        Self::Escape,
        Self::OpenLightbox,
        Self::FitToScreen,
        Self::ActualPixels,
        Self::NextStackVariant,
        Self::PrevStackVariant,
        Self::ToggleYoutubeOverlay,
        Self::CopySelectedPaths,
    ];

    pub const fn command_id(self) -> &'static str {
        match self {
            Self::ToggleInspector => "studio.toggle_inspector",
            Self::SelectAll => "studio.select_all",
            Self::Escape => "studio.escape",
            Self::OpenLightbox => "studio.open_lightbox",
            Self::FitToScreen => "lightbox.fit",
            Self::ActualPixels => "lightbox.actual_pixels",
            Self::NextStackVariant => "lightbox.stack_next",
            Self::PrevStackVariant => "lightbox.stack_prev",
            Self::ToggleYoutubeOverlay => "lightbox.youtube_overlay",
            Self::CopySelectedPaths => "gallery.copy_selected_paths",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::ToggleInspector => "Toggle Inspector",
            Self::SelectAll => "Select All",
            Self::Escape => "Clear / Exit",
            Self::OpenLightbox => "Open Lightbox",
            Self::FitToScreen => "Fit to Screen",
            Self::ActualPixels => "100% Actual Pixels",
            Self::NextStackVariant => "Next Stack Variant",
            Self::PrevStackVariant => "Previous Stack Variant",
            Self::ToggleYoutubeOverlay => "YouTube Preview Overlay",
            Self::CopySelectedPaths => "Copy Selected Paths",
        }
    }

    pub fn from_command_id(id: &str) -> Option<Self> {
        match id {
            "studio.toggle_inspector" => Some(Self::ToggleInspector),
            "studio.select_all" => Some(Self::SelectAll),
            "studio.escape" => Some(Self::Escape),
            "studio.open_lightbox" => Some(Self::OpenLightbox),
            "lightbox.fit" => Some(Self::FitToScreen),
            "lightbox.actual_pixels" => Some(Self::ActualPixels),
            "lightbox.stack_next" => Some(Self::NextStackVariant),
            "lightbox.stack_prev" => Some(Self::PrevStackVariant),
            "lightbox.youtube_overlay" => Some(Self::ToggleYoutubeOverlay),
            "gallery.copy_selected_paths" => Some(Self::CopySelectedPaths),
            _ => None,
        }
    }
}

/// One editable Preferences → Keybindings row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeybindingRow {
    pub action: StudioAction,
    pub label: String,
    pub command_id: String,
    pub chords: Vec<String>,
}

/// Conflict surfaced when assigning an already-bound chord under `Policy::Refuse`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeybindConflict {
    pub chord: String,
    pub holders: Vec<String>,
}

impl std::fmt::Display for KeybindConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.holders.is_empty() {
            write!(f, "Chord '{}' is already bound", self.chord)
        } else {
            write!(
                f,
                "Chord '{}' conflicts with: {}",
                self.chord,
                self.holders.join(", ")
            )
        }
    }
}

/// Wrapper over `craft_keymap::Keymap` holding ThumbLib's core desktop bindings.
pub struct StudioKeymap {
    platform: Platform,
    keymap: Keymap,
}

impl StudioKeymap {
    /// Build the default ThumbLib studio keymap for `platform`.
    pub fn new(platform: Platform) -> Self {
        Self::with_overrides(platform, &BTreeMap::new())
    }

    /// Build the keymap and apply persisted chord overrides from `config.json`.
    pub fn with_overrides(platform: Platform, stored: &BTreeMap<String, Vec<String>>) -> Self {
        let mut catalog = Vec::new();
        let bind = |text: &str| Binding::parse(text).ok();

        let entries: &[(&str, &str, &[&str])] = &[
            (
                StudioAction::ToggleInspector.command_id(),
                StudioAction::ToggleInspector.label(),
                &["I"],
            ),
            (
                StudioAction::SelectAll.command_id(),
                StudioAction::SelectAll.label(),
                &["Cmd+A"],
            ),
            (
                StudioAction::Escape.command_id(),
                StudioAction::Escape.label(),
                &["Escape"],
            ),
            (
                StudioAction::OpenLightbox.command_id(),
                StudioAction::OpenLightbox.label(),
                &["Space", "Enter"],
            ),
            (
                StudioAction::FitToScreen.command_id(),
                StudioAction::FitToScreen.label(),
                &["0", "F"],
            ),
            (
                StudioAction::ActualPixels.command_id(),
                StudioAction::ActualPixels.label(),
                &["1"],
            ),
            (
                StudioAction::NextStackVariant.command_id(),
                StudioAction::NextStackVariant.label(),
                &["Tab", "]"],
            ),
            (
                StudioAction::PrevStackVariant.command_id(),
                StudioAction::PrevStackVariant.label(),
                &["["],
            ),
            (
                StudioAction::ToggleYoutubeOverlay.command_id(),
                StudioAction::ToggleYoutubeOverlay.label(),
                &["Y"],
            ),
            (
                StudioAction::CopySelectedPaths.command_id(),
                StudioAction::CopySelectedPaths.label(),
                &["Cmd+Shift+C"],
            ),
        ];

        for &(id, label, chords) in entries {
            let mut def = CommandDef::new(id, label, Scope::app());
            for chord_str in chords {
                if let Some(binding) = bind(chord_str) {
                    def = def.with_default(binding);
                }
            }
            catalog.push(def);
        }

        let mut overrides = Overrides::new();
        for (command_id, texts) in stored {
            if StudioAction::from_command_id(command_id).is_some() {
                let _ = overrides.insert(command_id.clone(), texts.clone());
            }
        }

        let keymap = Keymap::new(catalog, Scopes::new(), platform).with_overrides(overrides);
        Self { platform, keymap }
    }

    pub fn platform(&self) -> Platform {
        self.platform
    }

    pub fn inner(&self) -> &Keymap {
        &self.keymap
    }

    pub fn inner_mut(&mut self) -> &mut Keymap {
        &mut self.keymap
    }

    /// Rows for Preferences → Keybindings.
    pub fn editable_rows(&self) -> Vec<KeybindingRow> {
        StudioAction::ALL
            .into_iter()
            .map(|action| {
                let cmd = CommandRef::new(action.command_id());
                let chords = self
                    .keymap
                    .bindings(&cmd)
                    .into_iter()
                    .map(|b| b.trigger.display(self.platform))
                    .collect();
                KeybindingRow {
                    action,
                    label: action.label().to_owned(),
                    command_id: action.command_id().to_owned(),
                    chords,
                }
            })
            .collect()
    }

    /// Replace the bindings for `action` with a single chord, refusing conflicts.
    pub fn try_assign_chord(
        &mut self,
        action: StudioAction,
        chord_text: &str,
    ) -> Result<(), KeybindConflict> {
        let binding = Binding::parse(chord_text).map_err(|_| KeybindConflict {
            chord: chord_text.to_owned(),
            holders: vec!["(unparseable chord)".to_owned()],
        })?;
        let display = binding.trigger.display(self.platform);
        let cmd = CommandRef::new(action.command_id());
        match self
            .keymap
            .set_bindings(&cmd, vec![binding], Policy::Refuse)
        {
            Ok(_) => Ok(()),
            Err(AssignError::Taken(holders)) => {
                let names = holders
                    .into_iter()
                    .filter_map(|h| {
                        let key = h.command.key();
                        StudioAction::from_command_id(&key)
                            .map(|a| a.label().to_owned())
                            .or(Some(key))
                    })
                    .collect();
                Err(KeybindConflict {
                    chord: display,
                    holders: names,
                })
            }
            Err(other) => Err(KeybindConflict {
                chord: display,
                holders: vec![other.to_string()],
            }),
        }
    }

    /// Restore shipped defaults without touching unrelated Preferences fields.
    pub fn reset_to_defaults(&mut self) {
        self.keymap.set_overrides(Overrides::new());
    }

    /// Serialize current overrides for atomic `config.json` persistence.
    pub fn overrides_for_config(&self) -> BTreeMap<String, Vec<String>> {
        let mut out = BTreeMap::new();
        for (key, texts) in self.keymap.overrides().iter() {
            out.insert(key.to_owned(), texts.to_vec());
        }
        out
    }

    /// Resolve a single `egui` key press to a [`StudioAction`], respecting `typing` focus.
    pub fn lookup_egui_key(
        &self,
        key: EguiKey,
        mods: &Modifiers,
        typing: bool,
    ) -> Option<StudioAction> {
        let craft_key = CraftKey::from_egui(key)?;
        let craft_mods = CraftMods::from_egui(mods, self.platform);
        let chord = Chord::new(craft_mods, craft_key);
        let active = Active {
            typing,
            ..Active::NONE
        };
        match self.keymap.lookup(&chord, false, &active) {
            Lookup::Run(cmd_ref) => StudioAction::from_command_id(&cmd_ref.key()),
            Lookup::Cycle(list) => list
                .first()
                .and_then(|cmd_ref| StudioAction::from_command_id(&cmd_ref.key())),
            Lookup::None => None,
            _ => None,
        }
    }

    /// Build a canonical chord text from an egui key event for capture UI.
    pub fn chord_text_from_egui(&self, key: EguiKey, mods: &Modifiers) -> Option<String> {
        let craft_key = CraftKey::from_egui(key)?;
        let craft_mods = CraftMods::from_egui(mods, self.platform);
        let chord = Chord::new(craft_mods, craft_key);
        Some(chord.to_string())
    }

    /// Collect all triggered [`StudioAction`]s from the current `egui` frame's input events.
    pub fn collect_frame_actions(&self, ctx: &egui::Context, typing: bool) -> Vec<StudioAction> {
        let mut actions = Vec::new();
        ctx.input(|input| {
            for event in &input.events {
                if let Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } = event
                    && let Some(action) = self.lookup_egui_key(*key, modifiers, typing)
                {
                    actions.push(action);
                }
            }
        });
        actions
    }
}
