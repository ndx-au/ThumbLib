use std::ffi::OsString;
use std::path::PathBuf;

use craft_settings::{Location, Portable, Probe, Settings, paths::resolve_named};
use serde::Serialize;

use super::{AppConfig, ConfigError};

pub const CONFIG_DIR_ENV: &str = "THUMBLIB_CONFIG_DIR";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AppPaths {
    pub config_dir: PathBuf,
    pub config_file: PathBuf,
    pub database: PathBuf,
    pub shadow_dir: PathBuf,
    pub daemon_token: PathBuf,
    pub daemon_pid: PathBuf,
    pub daemon_socket: PathBuf,
    pub cache_dir: PathBuf,
    pub preview_cache: PathBuf,
}

impl AppPaths {
    /// Resolve paths without reading or creating any ThumbLib files.
    pub fn resolve(config_dir: Option<PathBuf>) -> Result<Self, ConfigError> {
        let env_dir = std::env::var_os(CONFIG_DIR_ENV);
        Self::resolve_with(config_dir, env_dir, PlatformBases::discover)
    }

    pub fn apply_cache_settings(&mut self, config: &AppConfig) {
        if let Some(path) = &config.cache.directory {
            self.cache_dir = self.config_dir.join(path);
            self.preview_cache = self.cache_dir.join("previews");
        }
    }

    fn resolve_with(
        cli_dir: Option<PathBuf>,
        env_dir: Option<OsString>,
        defaults: impl FnOnce() -> Result<PlatformBases, ConfigError>,
    ) -> Result<Self, ConfigError> {
        if cli_dir
            .as_ref()
            .is_some_and(|path| path.as_os_str().is_empty())
        {
            return Err(ConfigError::EmptyOverride("--config-dir"));
        }
        // Resolve platform defaults lazily. With an override, even the OS directory
        // discovery is skipped.
        let platform = if cli_dir.is_none() && env_dir.is_none() {
            Some(defaults()?)
        } else {
            None
        };
        let probe = Probe {
            env: Box::new(move |name| {
                if name == CONFIG_DIR_ENV {
                    env_dir.clone()
                } else {
                    None
                }
            }),
            exe_dir: None,
            platform_config_dir: platform.as_ref().map(|bases| bases.config.clone()),
        };
        let location = cli_dir.map_or(Location::Auto, Location::Dir);
        let config_dir = resolve_named(
            AppConfig::APP_ID,
            AppConfig::FOLDER_NAME,
            &Portable::DEFAULT,
            &location,
            &probe,
        )
        .dir
        .ok_or(ConfigError::EmptyOverride(CONFIG_DIR_ENV))?;
        let cache_dir = platform.map_or_else(|| config_dir.join("cache"), PlatformBases::app_cache);
        Ok(Self {
            config_file: config_dir.join("config.json"),
            database: config_dir.join("thumblib.sqlite"),
            shadow_dir: config_dir.join("shadows"),
            daemon_token: config_dir.join("daemon.token"),
            daemon_pid: config_dir.join("daemon.pid"),
            daemon_socket: config_dir.join("daemon.sock"),
            preview_cache: cache_dir.join("previews"),
            config_dir,
            cache_dir,
        })
    }
}

struct PlatformBases {
    config: PathBuf,
    cache: PathBuf,
    windows: bool,
}

impl PlatformBases {
    fn discover() -> Result<Self, ConfigError> {
        Ok(Self {
            config: dirs::config_dir().ok_or(ConfigError::MissingPlatformDir("config"))?,
            cache: dirs::cache_dir().ok_or(ConfigError::MissingPlatformDir("cache"))?,
            windows: cfg!(windows),
        })
    }

    fn app_cache(self) -> PathBuf {
        let cache = self.cache.join(AppConfig::FOLDER_NAME);
        if self.windows {
            cache.join("Cache")
        } else {
            cache
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn config_platform_paths_and_override_precedence() {
        let platforms = [
            ("/home/test/.config", "/home/test/.cache", false),
            ("/xdg/config", "/xdg/cache", false),
            (
                "/Users/test/Library/Application Support",
                "/Users/test/Library/Caches",
                false,
            ),
            (
                "C:/Users/test/AppData/Roaming",
                "C:/Users/test/AppData/Local",
                true,
            ),
        ];
        for (config, cache, windows) in platforms {
            let defaults = || {
                Ok(PlatformBases {
                    config: config.into(),
                    cache: cache.into(),
                    windows,
                })
            };
            let paths = AppPaths::resolve_with(None, None, defaults).expect("platform paths");
            assert_eq!(paths.config_dir, Path::new(config).join("ThumbLib"));
            let expected_cache = if windows {
                Path::new(cache).join("ThumbLib/Cache")
            } else {
                Path::new(cache).join("ThumbLib")
            };
            assert_eq!(paths.cache_dir, expected_cache);

            let no_platform = || panic!("an override must not query platform defaults");
            let paths =
                AppPaths::resolve_with(Some("cli-dir".into()), Some("env-dir".into()), no_platform)
                    .expect("CLI override");
            assert_eq!(paths.config_dir, Path::new("cli-dir"));
            for path in [
                paths.config_file,
                paths.database,
                paths.shadow_dir,
                paths.daemon_token,
                paths.daemon_pid,
                paths.daemon_socket,
                paths.cache_dir,
                paths.preview_cache,
            ] {
                assert!(path.starts_with("cli-dir"));
            }
            let paths = AppPaths::resolve_with(None, Some("env-dir".into()), no_platform)
                .expect("env override");
            assert_eq!(
                paths.preview_cache,
                Path::new("env-dir").join("cache/previews")
            );
            assert!(matches!(
                AppPaths::resolve_with(None, Some(OsString::new()), no_platform),
                Err(ConfigError::EmptyOverride(CONFIG_DIR_ENV))
            ));
            assert!(
                AppPaths::resolve_with(Some("cli-dir".into()), Some(OsString::new()), no_platform)
                    .is_ok()
            );
        }
    }
}
