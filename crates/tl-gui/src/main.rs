#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::todo)
)]

use std::process::ExitCode;

fn main() -> ExitCode {
    tl_gui::run_cli()
}
