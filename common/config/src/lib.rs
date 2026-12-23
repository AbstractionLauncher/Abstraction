use std::fs::{self, OpenOptions};
use std::io::{self, Write};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

mod auth;
mod network;
mod profile;
pub use auth::Auth;
pub use network::{Endpoints, Network, normalize_origin};
pub use profile::{
    ClientProfile, GameServer, JavaSettings, Loader, ProfileError, ProfileInfo, parse_profile,
    valid_profile_id,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub project: Project,
    pub network: Network,
    pub logging: Logging,
    #[serde(skip_serializing)]
    pub auth: Option<Auth>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Logging {
    pub level: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            project: Project {
                name: "Abstraction".into(),
            },
            network: Network::default(),
            logging: Logging {
                level: "info".into(),
            },
            auth: None,
        }
    }
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("cannot access {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("invalid configuration in {path} at line {line}: check TOML syntax and field types")]
    Parse { path: PathBuf, line: usize },
    #[error("invalid configuration in {path}: {reason}")]
    Invalid { path: PathBuf, reason: &'static str },
    #[error("cannot serialize default configuration: {0}")]
    Serialize(#[from] toml::ser::Error),
}

pub fn load(path: &Path) -> Result<Config, ConfigError> {
    let text = fs::read_to_string(path).map_err(|source| ConfigError::Io {
        path: path.into(),
        source,
    })?;
    let mut config: Config = toml::from_str(&text).map_err(|error| {
        let offset = error.span().map_or(0, |span| span.start);
        ConfigError::Parse {
            path: path.into(),
            line: 1 + text.bytes().take(offset).filter(|&b| b == b'\n').count(),
        }
    })?;
    let invalid = |reason| ConfigError::Invalid {
        path: path.into(),
        reason,
    };
    if config.project.name.trim().is_empty() || config.project.name.contains(char::is_control) {
        return Err(invalid(
            "project.name must be nonempty and contain no control characters",
        ));
    }
    config.network.validate().map_err(invalid)?;
    if let Some(auth) = &config.auth {
        if config.network.allow_anonymous {
            return Err(invalid(
                "network.allow_anonymous cannot be true when [auth] is configured",
            ));
        }
        auth.validate().map_err(invalid)?;
    }
    if !matches!(
        config.logging.level.as_str(),
        "trace" | "debug" | "info" | "warn" | "error"
    ) {
        return Err(invalid(
            "logging.level must be trace, debug, info, warn or error",
        ));
    }
    Ok(config)
}

pub fn load_or_create(path: &Path) -> Result<Config, ConfigError> {
    match load(path) {
        Err(ConfigError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => {}
        result => return result,
    }

    let config = Config::default();
    let text = toml::to_string_pretty(&config)?;
    let io_error = |source| ConfigError::Io {
        path: path.into(),
        source,
    };
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return load(path),
        Err(error) => return Err(io_error(error)),
    };
    file.write_all(text.as_bytes()).map_err(io_error)?;
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CUSTOM: &str = r#"[project]
name = "Сервер"
[network]
host = "::1"
port = 23456
[logging]
level = "debug"
"#;

    #[test]
    fn only_startup_creates_missing_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("LaunchServer.toml");
        assert!(load(&path).is_err());
        assert!(!path.exists());

        let config = load_or_create(&path).unwrap();
        assert_eq!(config.network.host, std::net::Ipv4Addr::LOCALHOST);
        assert_eq!(config.network.port, 18472);
        assert_eq!(config.network.public_url, None);
        assert_eq!(config.network.mirror_url, None);
        assert!(!config.network.allow_anonymous);
        assert_eq!(config.auth, None);
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains('#'));
        assert!(!text.contains("[auth]"));
        assert!(!text.contains("allow_anonymous"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
        }
        assert_eq!(config.project.name, "Abstraction");
        assert_eq!(config.logging.level, "info");
        assert_eq!(config, load(&path).unwrap());
    }

    #[test]
    fn anonymous_access_requires_explicit_opt_in() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("LaunchServer.toml");
        fs::write(&path, CUSTOM).unwrap();
        assert!(!load(&path).unwrap().network.allow_anonymous);

        let text = CUSTOM.replace("[network]", "[network]\nallow_anonymous = true");
        fs::write(&path, text).unwrap();
        let config = load(&path).unwrap();
        assert!(config.auth.is_none());
        assert!(config.network.allow_anonymous);
        fs::write(&path, toml::to_string(&config).unwrap()).unwrap();
        assert_eq!(load(&path).unwrap(), config);
    }

    #[test]
    fn respects_existing_settings_and_comments() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("LaunchServer.toml");
        let original = format!("{CUSTOM}#\n");
        fs::write(&path, &original).unwrap();
        let config = load_or_create(&path).unwrap();
        assert_eq!(config.project.name, "Сервер");
        assert_eq!(config.network.host, std::net::Ipv6Addr::LOCALHOST);
        assert_eq!(config.network.port, 23456);
        assert_eq!(config.network.endpoints().ws, "ws://[::1]:23456/ws");
        assert_eq!(config.logging.level, "debug");
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
    }

    #[test]
    fn normalizes_public_and_mirror_origins_without_changing_bind_address_or_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("LaunchServer.toml");
        let text = CUSTOM.replace(
            "[network]",
            "[network]\npublic_url = 'HTTPS://Example.COM:8443/'\nmirror_url = 'https://CDN.Example.com/'",
        );
        fs::write(&path, &text).unwrap();
        let network = load(&path).unwrap().network;
        assert_eq!(network.host, std::net::Ipv6Addr::LOCALHOST);
        assert_eq!(network.port, 23456);
        assert_eq!(
            network.mirror_url.as_deref(),
            Some("https://cdn.example.com")
        );
        let endpoints = network.endpoints();
        assert_eq!(endpoints.http, "https://example.com:8443");
        assert_eq!(endpoints.ws, "wss://example.com:8443/ws");
        assert_eq!(fs::read_to_string(path).unwrap(), text);
    }

    #[test]
    fn rejects_invalid_or_incomplete_config_without_rewriting_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("LaunchServer.toml");
        for text in [
            String::new(),
            "[network".into(),
            "[project]\nname = 'Test'".into(),
            CUSTOM.replace("Сервер", " "),
            CUSTOM.replace("Сервер", "escaped\\nnewline"),
            CUSTOM.replace("::1", "invalid IP"),
            CUSTOM.replace("23456", "0"),
            CUSTOM.replace("23456", "65536"),
            CUSTOM.replace(
                "[network]",
                "[network]\npublic_url = 'https://example.com/api'",
            ),
            CUSTOM.replace(
                "[network]",
                "[network]\nmirror_url = 'https://example.com/updates'",
            ),
            CUSTOM.replace("debug", "silent"),
            format!("extra = true\n{CUSTOM}"),
            format!("{CUSTOM}extra = true"),
        ] {
            fs::write(&path, &text).unwrap();
            let error = load_or_create(&path).expect_err(&text);
            assert!(error.to_string().contains("LaunchServer.toml"));
            assert_eq!(fs::read_to_string(&path).unwrap(), text);
        }
    }
}
