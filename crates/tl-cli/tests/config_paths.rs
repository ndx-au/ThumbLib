use std::fs;
use std::io;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;

fn tl(sentinel: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tl"));
    cmd.env("HOME", sentinel)
        .env("XDG_CONFIG_HOME", sentinel)
        .env("XDG_CACHE_HOME", sentinel)
        .env_remove("THUMBLIB_CONFIG_DIR");
    cmd
}

fn success(output: Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("paths JSON")
}

fn assert_error(output: Output, code: &str) {
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let error: Value = serde_json::from_slice(&output.stderr).expect("error JSON");
    assert_eq!(error["error"], code);
    assert!(
        error["message"]
            .as_str()
            .is_some_and(|message| !message.is_empty())
    );
}

fn assert_isolated_paths(json: &Value, config_dir: &Path) {
    assert_eq!(json["config_dir"].as_str().map(Path::new), Some(config_dir));
    for (key, relative) in [
        ("config_file", "config.json"),
        ("database", "thumblib.sqlite"),
        ("shadow_dir", "shadows"),
        ("daemon_token", "daemon.token"),
        ("cache_dir", "cache"),
        ("preview_cache", "cache/previews"),
    ] {
        assert_eq!(
            json[key].as_str().map(Path::new),
            Some(config_dir.join(relative).as_path())
        );
    }
}

#[test]
fn config_cli_uses_explicit_and_environment_overrides() {
    let root = tempfile::tempdir().expect("temp config");
    let sentinel = root.path().join("sentinel");
    let cli_dir = root.path().join("cli");
    let env_dir = root.path().join("env");
    fs::create_dir(&sentinel).expect("sentinel directory");

    let paths = success(
        tl(&sentinel)
            .env("THUMBLIB_CONFIG_DIR", &env_dir)
            .args(["config", "paths", "--json", "--config-dir"])
            .arg(&cli_dir)
            .output()
            .expect("run CLI with flag"),
    );
    assert_isolated_paths(&paths, &cli_dir);
    assert!(cli_dir.join("config.json").is_file());
    assert!(!env_dir.exists());

    let paths = success(
        tl(&sentinel)
            .env("THUMBLIB_CONFIG_DIR", &env_dir)
            .args(["config", "paths", "--json"])
            .output()
            .expect("run CLI with env"),
    );
    assert_isolated_paths(&paths, &env_dir);
    assert_eq!(fs::read_dir(&env_dir).expect("config files").count(), 2);
    assert!(env_dir.join("config.json").is_file());
    assert!(env_dir.join(".config.json.lock").is_file());
    assert_eq!(fs::read_dir(&sentinel).expect("sentinel files").count(), 0);

    assert_error(
        tl(&sentinel)
            .env("THUMBLIB_CONFIG_DIR", "")
            .args(["config", "paths", "--json"])
            .output()
            .expect("run with empty override"),
        "empty_config_override",
    );
    assert_eq!(fs::read_dir(sentinel).expect("sentinel files").count(), 0);
}

#[test]
fn config_cli_rejects_bad_files_without_fallback_or_replacement() {
    let root = tempfile::tempdir().expect("temp config");
    let sentinel = root.path().join("sentinel");
    let chosen = root.path().join("config");
    fs::create_dir(&sentinel).expect("sentinel directory");
    fs::create_dir(&chosen).expect("config directory");
    let path = chosen.join("config.json");
    let run = || {
        tl(&sentinel)
            .arg("--config-dir")
            .arg(&chosen)
            .args(["config", "paths", "--json"])
            .output()
            .expect("run CLI")
    };

    let truncated = b"{\"schema_version\": 1,";
    fs::write(&path, truncated).expect("malformed config");
    assert_error(run(), "invalid_config_json");
    assert_eq!(
        fs::read(&path).expect("malformed config unchanged"),
        truncated
    );

    let file = fs::File::options()
        .write(true)
        .open(&path)
        .expect("open config");
    let oversized_len = tl_core::config::MAX_CONFIG_BYTES + 1;
    file.set_len(oversized_len).expect("oversized config");
    assert_error(run(), "config_too_large");
    assert_eq!(
        fs::metadata(&path)
            .expect("oversized config unchanged")
            .len(),
        oversized_len
    );
    assert_eq!(fs::read_dir(&chosen).expect("config files").count(), 1);

    let blocked = root.path().join("blocked");
    fs::write(&blocked, b"regular file").expect("non-directory fixture");
    assert_error(
        tl(&sentinel)
            .arg("--config-dir")
            .arg(&blocked)
            .args(["config", "paths", "--json"])
            .output()
            .expect("run CLI"),
        "config_io",
    );
    assert_eq!(
        fs::read(&blocked).expect("blocked path unchanged"),
        b"regular file"
    );
    assert_eq!(fs::read_dir(sentinel).expect("sentinel files").count(), 0);
}

#[test]
fn config_cli_handles_closed_output_streams_without_panicking() {
    let root = tempfile::tempdir().expect("temp config");
    let sentinel = root.path().join("sentinel");
    let chosen = root.path().join("config");
    fs::create_dir(&sentinel).expect("sentinel directory");
    let command = || {
        let mut command = tl(&sentinel);
        command
            .arg("--config-dir")
            .arg(&chosen)
            .args(["config", "paths", "--json"]);
        command
    };

    let (reader, writer) = io::pipe().expect("stdout pipe");
    drop(reader);
    assert_error(
        command().stdout(writer).output().expect("run CLI"),
        "output_io",
    );

    fs::write(chosen.join("config.json"), b"{").expect("malformed config");
    let (reader, writer) = io::pipe().expect("stderr pipe");
    drop(reader);
    let output = command().stderr(writer).output().expect("run CLI");
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert_eq!(fs::read_dir(&sentinel).expect("sentinel files").count(), 0);
}

#[cfg(target_os = "linux")]
#[test]
fn config_cli_os_defaults_honor_xdg() {
    let root = tempfile::tempdir().expect("temp home");
    let sentinel = root.path().join("home");
    let config = root.path().join("xdg-config");
    let cache = root.path().join("xdg-cache");
    fs::create_dir(&sentinel).expect("sentinel directory");
    let paths = success(
        tl(&sentinel)
            .env("XDG_CONFIG_HOME", &config)
            .env("XDG_CACHE_HOME", &cache)
            .args(["config", "paths", "--json"])
            .output()
            .expect("run CLI with XDG defaults"),
    );
    assert_eq!(
        paths["config_dir"].as_str().map(Path::new),
        Some(config.join("ThumbLib").as_path())
    );
    assert_eq!(
        paths["preview_cache"].as_str().map(Path::new),
        Some(cache.join("ThumbLib/previews").as_path())
    );
    assert!(config.join("ThumbLib/config.json").is_file());
    assert!(!cache.exists());
    assert_eq!(fs::read_dir(sentinel).expect("sentinel files").count(), 0);
}
