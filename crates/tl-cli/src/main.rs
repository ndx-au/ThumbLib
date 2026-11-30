#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::todo)
)]

use clap::Parser;

#[derive(Parser)]
#[command(name = "tl", version, about = "ThumbLib visual asset manager")]
struct Args {}

fn main() {
    Args::parse();
}
