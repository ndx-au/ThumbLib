//! Core studio keybinding registry powered by `craft-keymap`.

use craft_keymap::{
    Active, Binding, Chord, CommandDef, Key as CraftKey, Keymap, Lookup, Mods as CraftMods,
    Platform, Scope, Scopes,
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

/// Wrapper over `craft_keymap::Keymap` holding ThumbLib's core desktop bindings.
pub struct StudioKeymap {
    platform: Platform,
    keymap: Keymap,
}

impl StudioKeymap {
    /// Build the default ThumbLib studio keymap for `platform`.
    pub fn new(platform: Platform) -> Self {
        let mut catalog = Vec::new();
        let bind = |text: &str| Binding::parse(text).ok();

        let entries: &[(&str, &str, &[&str])] = &[
            (
                StudioAction::ToggleInspector.command_id(),
                "Toggle Inspector",
                &["I"],
            ),
            (
                StudioAction::SelectAll.command_id(),
                "Select All",
                &["Cmd+A"],
            ),
            (
                StudioAction::Escape.command_id(),
                "Clear / Exit",
                &["Escape"],
            ),
            (
                StudioAction::OpenLightbox.command_id(),
                "Open Lightbox",
                &["Space", "Enter"],
            ),
            (
                StudioAction::FitToScreen.command_id(),
                "Fit to Screen",
                &["0", "F"],
            ),
            (
                StudioAction::ActualPixels.command_id(),
                "100% Actual Pixels",
                &["1"],
            ),
            (
                StudioAction::NextStackVariant.command_id(),
                "Next Stack Variant",
                &["Tab", "]"],
            ),
            (
                StudioAction::PrevStackVariant.command_id(),
                "Previous Stack Variant",
                &["["],
            ),
            (
                StudioAction::ToggleYoutubeOverlay.command_id(),
                "YouTube Preview Overlay",
                &["Y"],
            ),
            (
                StudioAction::CopySelectedPaths.command_id(),
                "Copy Selected Paths",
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

        let keymap = Keymap::new(catalog, Scopes::new(), platform);
        Self { platform, keymap }
    }

    pub fn platform(&self) -> Platform {
        self.platform
    }

    pub fn inner(&self) -> &Keymap {
        &self.keymap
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
