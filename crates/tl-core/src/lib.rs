#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::todo)
)]

//! The headless ThumbLib engine and portable data contracts.

pub mod config;
pub mod domain;
pub mod sidecar;

pub fn ci_lint_control(value: Option<u8>) -> u8 {
    value.unwrap()
}
