//! `eframe::App` host and CLI launch entry point for `thumblib`.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use craft_keymap::Platform;
use eframe::{NativeOptions, Renderer};
use egui::Context;

use crate::bridge::EngineBridge;
use crate::platform::resolve_visuals;
use crate::shell::StudioShell;
use crate::state::StudioState;

#[derive(Debug, Clone, Parser)]
#[command(name = "thumblib", version, about = "ThumbLib visual asset manager")]
pub struct LaunchArgs {
    /// Override the ThumbLib configuration directory (takes precedence over THUMBLIB_CONFIG_DIR).
    #[arg(long)]
    pub config_dir: Option<PathBuf>,
    /// Optional folder or asset path to focus on startup.
    #[arg(long)]
    pub open: Option<PathBuf>,
    /// Print resolved isolated config/DB/cache paths as JSON and exit without opening a window.
    #[arg(long)]
    pub print_paths: bool,
}

/// Top-level `eframe::App` hosting the pure-data [`StudioState`] and [`EngineBridge`].
pub struct ThumbLibApp {
    bridge: EngineBridge,
    state: StudioState,
}

impl ThumbLibApp {
    /// Initialize the application against `config_dir` and optional `open` target.
    pub fn new(
        ctx: &Context,
        config_dir: Option<PathBuf>,
        open: Option<PathBuf>,
    ) -> Result<Self, String> {
        let bridge = EngineBridge::open(config_dir).map_err(|e| e.to_string())?;
        let initial_folder = open
            .as_deref()
            .and_then(|path| bridge.resolve_open_folder(path));
        let platform = craft_keymap::egui::platform(ctx);
        let state = StudioState::from_bridge(&bridge, platform, initial_folder);
        ctx.set_visuals(resolve_visuals(state.preferences.theme, None));
        Ok(Self { bridge, state })
    }
}

impl eframe::App for ThumbLibApp {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        ui.ctx()
            .set_visuals(resolve_visuals(self.state.preferences.theme, None));
        StudioShell::show(ui, &mut self.state, &mut self.bridge);
        self.state
            .folder_picker
            .dialogs_mut()
            .show_pending(Some(frame));
    }

    fn on_exit(&mut self) {
        if !self.state.quit_completed {
            let _ = self.state.execute_clean_shutdown(&mut self.bridge);
        }
    }
}

/// Parse CLI args and launch `thumblib` (or execute `--print-paths` cleanly).
pub fn run_cli() -> ExitCode {
    let args = LaunchArgs::parse();
    run_app(args)
}

/// Execute `thumblib` with pre-parsed [`LaunchArgs`].
pub fn run_app(args: LaunchArgs) -> ExitCode {
    if args.print_paths {
        match EngineBridge::open(args.config_dir) {
            Ok(bridge) => match serde_json::to_string(bridge.paths()) {
                Ok(json) => {
                    println!("{json}");
                    return ExitCode::SUCCESS;
                }
                Err(err) => {
                    eprintln!("failed to serialize paths: {err}");
                    return ExitCode::FAILURE;
                }
            },
            Err(err) => {
                eprintln!("{err}");
                return ExitCode::FAILURE;
            }
        }
    }

    let options = NativeOptions {
        renderer: Renderer::Wgpu,
        viewport: egui::ViewportBuilder::default()
            .with_title("ThumbLib Studio")
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([720.0, 480.0]),
        ..Default::default()
    };

    let config_dir = args.config_dir;
    let open = args.open;
    match eframe::run_native(
        "ThumbLib Studio",
        options,
        Box::new(move |cc| {
            let app = ThumbLibApp::new(&cc.egui_ctx, config_dir, open)
                .map_err(|msg| -> Box<dyn std::error::Error + Send + Sync> { msg.into() })?;
            Ok(Box::new(app))
        }),
    ) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("failed to launch ThumbLib Studio: {err}");
            ExitCode::FAILURE
        }
    }
}

/// Default platform helper for headless tests.
pub fn default_platform() -> Platform {
    Platform::current()
}
