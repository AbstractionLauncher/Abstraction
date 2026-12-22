use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

mod network;
pub use network::{Endpoints, Network};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub project: Project,
    pub network: Network,
    pub logging: Logging,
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
    #[error("invalid configuration in {path}: {source}")]
    Parse {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },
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
    let mut config: Config = toml::from_str(&text).map_err(|source| ConfigError::Parse {
        path: path.into(),
        source,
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
    let mut file = match File::create_new(path) {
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
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains('#'));
        assert_eq!(config.project.name, "Abstraction");
        assert_eq!(config.logging.level, "info");
        assert_eq!(config, load(&path).unwrap());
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
    fn normalizes_public_origin_without_changing_bind_address_or_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("LaunchServer.toml");
        let text = CUSTOM.replace(
            "[network]",
            "[network]\npublic_url = 'HTTPS://Example.COM:8443/'",
        );
        fs::write(&path, &text).unwrap();
        let network = load(&path).unwrap().network;
        assert_eq!(network.host, std::net::Ipv6Addr::LOCALHOST);
        assert_eq!(network.port, 23456);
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
