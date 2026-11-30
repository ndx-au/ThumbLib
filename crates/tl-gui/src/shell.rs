//! Workspace shell view: Top Bar, collapsible Left Sidebar & RHS Inspector slots,
//! Center gallery slot, Status Bar, Preferences window, Error Banner, and Toast overlay.

use std::time::Instant;

use egui::{Align, Key, Layout, Panel, RichText, Ui, ViewportCommand};
use tl_core::config::{
    CopyPathModifier, MAX_GALLERY_TILE_SIZE, MIN_GALLERY_TILE_SIZE, SortOrder, ThemePreference,
};

use crate::bridge::EngineBridge;
use crate::state::{StudioCommand, StudioState, ToastLevel};

/// Renders the ThumbLib desktop studio shell into an `egui::Ui` and applies emitted
/// [`StudioCommand`]s to [`StudioState`] and [`EngineBridge`].
pub struct StudioShell;

impl StudioShell {
    /// Render one full frame of the studio shell, applying emitted commands to `state`/`bridge`.
    pub fn show(ui: &mut Ui, state: &mut StudioState, bridge: &mut EngineBridge) {
        let ctx = ui.ctx().clone();
        state.prune_expired_toasts(Instant::now());

        // Handle craft-quit close interception when dirty so shadow backup flushes cleanly.
        if craft_quit::intercept_close(&ctx, bridge.is_dirty() && !state.quit_completed) {
            state.apply_command(StudioCommand::RequestCleanQuit, bridge);
            if state.should_close_viewport && !craft_quit::quit() {
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
        }

        let mut commands = Vec::new();

        // Drain completed native folder-picker answers (craft-dialogs).
        for (cont, maybe_path) in state.folder_picker.take_answers() {
            if let (crate::platform::DialogContinuation::AddLibraryRoot, Some(path)) =
                (cont, maybe_path)
            {
                commands.push(StudioCommand::AddLibraryRoot(path));
            }
        }

        // When the full-screen Lightbox is open, render it full-screen and bypass gallery panels.
        if state.lightbox.is_some() {
            crate::lightbox::show_lightbox_overlay(ui, state, bridge, &mut commands);
            Self::show_toasts(&ctx, state);
            for cmd in commands {
                state.apply_command(cmd, bridge);
            }
            return;
        }

        // Collect keyboard actions via craft-keymap, respecting active text input focus.
        let typing = ctx.egui_wants_keyboard_input();
        for action in state.keymap.collect_frame_actions(&ctx, typing) {
            if let Some(cmd) = state.command_for_action(action) {
                commands.push(cmd);
            }
        }

        Self::show_top_bar(ui, state, &mut commands);
        Self::show_error_banner(ui, state, &mut commands);
        Self::show_status_bar(ui, state, bridge);
        Self::show_left_sidebar(ui, state, &mut commands);
        Self::show_right_inspector(ui, state, &mut commands);
        Self::show_center_slot(ui, state, &mut commands);
        Self::show_preferences_window(&ctx, state, &mut commands);
        Self::show_toasts(&ctx, state);

        for cmd in commands {
            state.apply_command(cmd, bridge);
        }
    }

    fn show_top_bar(ui: &mut Ui, state: &StudioState, commands: &mut Vec<StudioCommand>) {
        Panel::top("tl_top_bar").show(ui, |ui| {
            ui.horizontal(|ui| {
                let sidebar_label = if state.preferences.sidebar_open {
                    "Hide Sidebar"
                } else {
                    "Show Sidebar"
                };
                if ui.button(sidebar_label).clicked() {
                    commands.push(StudioCommand::ToggleSidebar);
                }

                ui.separator();

                let mut search = state.search_query.clone();
                let search_resp = ui.add(
                    egui::TextEdit::singleline(&mut search)
                        .hint_text("Search titles, tags, notes...")
                        .desired_width(240.0),
                );
                if search_resp.changed() {
                    commands.push(StudioCommand::SetSearchQuery(search));
                }
                if search_resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    commands.push(StudioCommand::SubmitSearch);
                }

                ui.separator();

                let mut sort = state.preferences.sort_order;
                egui::ComboBox::from_id_salt("tl_sort_combo")
                    .selected_text(sort.label())
                    .show_ui(ui, |ui| {
                        for option in SortOrder::ALL {
                            if ui
                                .selectable_value(&mut sort, option, option.label())
                                .changed()
                            {
                                commands.push(StudioCommand::SetSortOrder(option));
                            }
                        }
                    });

                ui.separator();

                let mut tile_size = state.preferences.effective_tile_size();
                ui.label("Size");
                if ui
                    .add(
                        egui::Slider::new(
                            &mut tile_size,
                            MIN_GALLERY_TILE_SIZE..=MAX_GALLERY_TILE_SIZE,
                        )
                        .show_value(false),
                    )
                    .changed()
                {
                    commands.push(StudioCommand::SetTileSize(tile_size));
                }

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Preferences").clicked() {
                        commands.push(StudioCommand::TogglePreferences);
                    }

                    let inspector_label = if state.preferences.inspector_open {
                        "Inspector (I) [On]"
                    } else {
                        "Inspector (I)"
                    };
                    if ui.button(inspector_label).clicked() {
                        commands.push(StudioCommand::ToggleInspector);
                    }

                    ui.separator();
                    ui.label(RichText::new(state.sync_status.label()).small().strong());
                });
            });
        });
    }

    fn show_error_banner(ui: &mut Ui, state: &StudioState, commands: &mut Vec<StudioCommand>) {
        let Some(message) = state.error_banner.as_deref() else {
            return;
        };
        Panel::top("tl_error_banner").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    RichText::new(format!("Error: {message}")).strong(),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Dismiss").clicked() {
                        commands.push(StudioCommand::DismissErrorBanner);
                    }
                });
            });
        });
    }

    fn show_status_bar(ui: &mut Ui, state: &StudioState, bridge: &EngineBridge) {
        Panel::bottom("tl_status_bar").show(ui, |ui| {
            ui.horizontal(|ui| {
                let shown = state.assets.len();
                let total = state.total_assets;
                let count_text = if shown == total {
                    format!("{total} assets ({} selected)", state.selected_ids.len())
                } else {
                    format!(
                        "{shown} / {total} assets ({} selected)",
                        state.selected_ids.len()
                    )
                };
                ui.label(RichText::new(count_text).small());
                ui.separator();
                ui.label(
                    RichText::new(format!(
                        "{}: Copy Path",
                        state.preferences.copy_path_modifier.label()
                    ))
                    .small(),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(format!("Engine: {}", bridge.mode().label())).small());
                });
            });
        });
    }

    fn show_left_sidebar(ui: &mut Ui, state: &StudioState, commands: &mut Vec<StudioCommand>) {
        if !state.preferences.sidebar_open {
            return;
        }
        let resp = Panel::left("tl_left_sidebar")
            .resizable(true)
            .default_size(f32::from(state.preferences.sidebar_width))
            .size_range(180.0..=520.0)
            .show(ui, |ui| {
                crate::sidebar::show_sidebar_contents(ui, state, commands);
            });
        let width_u16 = resp.response.rect.width().round().clamp(180.0, 520.0) as u16;
        if width_u16.abs_diff(state.preferences.sidebar_width) >= 2 {
            commands.push(StudioCommand::SetSidebarWidth(width_u16));
        }
    }

    fn show_right_inspector(ui: &mut Ui, state: &StudioState, commands: &mut Vec<StudioCommand>) {
        if !state.preferences.inspector_open {
            return;
        }
        let resp = Panel::right("tl_right_inspector")
            .resizable(true)
            .default_size(f32::from(state.preferences.inspector_width))
            .size_range(220.0..=560.0)
            .show(ui, |ui| {
                ui.heading("Inspector");
                ui.separator();
                if state.selected_ids.is_empty() {
                    ui.label("Select an asset to inspect metadata.");
                } else {
                    ui.label(format!("{} asset(s) selected", state.selected_ids.len()));
                }
            });
        let width_u16 = resp.response.rect.width().round().clamp(220.0, 560.0) as u16;
        if width_u16.abs_diff(state.preferences.inspector_width) >= 2 {
            commands.push(StudioCommand::SetInspectorWidth(width_u16));
        }
    }

    fn show_center_slot(ui: &mut Ui, state: &mut StudioState, commands: &mut Vec<StudioCommand>) {
        egui::CentralPanel::default().show(ui, |ui| {
            crate::gallery::show_gallery_grid(ui, state, commands);
        });
    }

    fn show_preferences_window(
        ctx: &egui::Context,
        state: &StudioState,
        commands: &mut Vec<StudioCommand>,
    ) {
        if !state.preferences_open {
            return;
        }
        let mut open = true;
        egui::Window::new("Preferences")
            .open(&mut open)
            .resizable(true)
            .show(ctx, |ui| {
                ui.heading("Appearance");
                let mut theme = state.preferences.theme;
                egui::ComboBox::from_id_salt("tl_pref_theme")
                    .selected_text(format!("{theme:?}"))
                    .show_ui(ui, |ui| {
                        for option in [
                            ThemePreference::System,
                            ThemePreference::Dark,
                            ThemePreference::Light,
                        ] {
                            if ui
                                .selectable_value(&mut theme, option, format!("{option:?}"))
                                .changed()
                            {
                                commands.push(StudioCommand::SetTheme(option));
                            }
                        }
                    });

                ui.separator();
                ui.heading("Clipboard Path Copy");
                let mut modifier = state.preferences.copy_path_modifier;
                egui::ComboBox::from_id_salt("tl_pref_copy_mod")
                    .selected_text(modifier.label())
                    .show_ui(ui, |ui| {
                        for option in CopyPathModifier::ALL {
                            if ui
                                .selectable_value(&mut modifier, option, option.label())
                                .changed()
                            {
                                commands.push(StudioCommand::SetCopyPathModifier(option));
                            }
                        }
                    });

                let mut quote = state.preferences.shell_quote_copied_paths;
                if ui
                    .checkbox(&mut quote, "Shell-quote copied paths")
                    .changed()
                {
                    commands.push(StudioCommand::SetShellQuoteCopiedPaths(quote));
                }

                ui.separator();
                ui.heading("Card Overlays");
                let mut stack_badge = state.preferences.show_stack_badge;
                let mut state_pill = state.preferences.show_state_pill;
                let mut rendition_pill = state.preferences.show_rendition_pill;
                let mut size_warning = state.preferences.show_size_warning;
                let changed = ui.checkbox(&mut stack_badge, "Stack badge").changed()
                    | ui.checkbox(&mut state_pill, "State pill").changed()
                    | ui.checkbox(&mut rendition_pill, "Rendition pill").changed()
                    | ui.checkbox(&mut size_warning, "Size limit warning")
                        .changed();
                if changed {
                    commands.push(StudioCommand::SetCardOverlays {
                        stack_badge,
                        state_pill,
                        rendition_pill,
                        size_warning,
                    });
                }

                let mut max_kb = state.preferences.youtube_max_bytes / 1_000;
                ui.horizontal(|ui| {
                    ui.label("Size warning threshold (KB):");
                    if ui
                        .add(egui::DragValue::new(&mut max_kb).range(100..=100_000))
                        .changed()
                    {
                        commands.push(StudioCommand::SetYoutubeMaxBytes(max_kb * 1_000));
                    }
                });
            });
        if !open {
            commands.push(StudioCommand::TogglePreferences);
        }
    }

    fn show_toasts(ctx: &egui::Context, state: &StudioState) {
        if state.toasts.is_empty() {
            return;
        }
        egui::Area::new(egui::Id::unique("tl_toast_stack"))
            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-16.0, -36.0))
            .interactable(false)
            .show(ctx, |ui| {
                ui.vertical(|ui| {
                    for toast in &state.toasts {
                        let prefix = match toast.level {
                            ToastLevel::Info => "",
                            ToastLevel::Success => "OK: ",
                            ToastLevel::Warning => "Notice: ",
                        };
                        egui::Frame::popup(ui.style()).show(ui, |ui| {
                            ui.label(format!("{prefix}{}", toast.message));
                        });
                    }
                });
            });
    }
}
