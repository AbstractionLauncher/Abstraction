use std::fmt;
use std::net::IpAddr;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::network::valid_hostname;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientProfile {
    pub profile: ProfileInfo,
    pub server: GameServer,
    pub java: JavaSettings,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileInfo {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub version: String,
    pub loader: Loader,
    pub loader_version: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Loader {
    Vanilla,
    Forge,
    NeoForge,
    Fabric,
    Quilt,
}

impl fmt::Display for Loader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Vanilla => "vanilla",
            Self::Forge => "forge",
            Self::NeoForge => "neoforge",
            Self::Fabric => "fabric",
            Self::Quilt => "quilt",
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GameServer {
    pub address: String,
    pub port: u16,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JavaSettings {
    pub version: u16,
    pub min_ram: u32,
    pub max_ram: u32,
}

#[derive(Debug, Error)]
pub enum ProfileError {
    #[error("invalid profile TOML: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("{0}")]
    Invalid(&'static str),
}

pub fn valid_profile_id(id: &str) -> bool {
    if !(1..=64).contains(&id.len())
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
    {
        return false;
    }
    let id = id.to_ascii_lowercase();
    !matches!(
        id.as_str(),
        "assets" | "libraries" | "con" | "prn" | "aux" | "nul"
    ) && !matches!(
        id.as_bytes(),
        [b'c', b'o', b'm', b'0'..=b'9'] | [b'l', b'p', b't', b'0'..=b'9']
    )
}

fn valid_version(value: &str) -> bool {
    value.starts_with(|c: char| c.is_ascii_alphanumeric())
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_' | b'+'))
}

pub fn parse_profile(text: &str) -> Result<ClientProfile, ProfileError> {
    use ProfileError::Invalid;

    let result: ClientProfile = toml::from_str(text)?;
    let ClientProfile {
        profile,
        server,
        java,
    } = &result;
    if profile.name.trim().is_empty() || profile.name.contains(char::is_control) {
        return Err(Invalid(
            "profile.name must be nonempty and contain no control characters",
        ));
    }
    if profile.description.contains(char::is_control) {
        return Err(Invalid(
            "profile.description must contain no control characters",
        ));
    }
    if !valid_version(&profile.version) {
        return Err(Invalid("invalid profile.version"));
    }
    if profile
        .loader_version
        .as_deref()
        .is_some_and(|v| !valid_version(v))
    {
        return Err(Invalid("invalid profile.loader_version"));
    }
    let valid_address = match server.address.parse::<IpAddr>() {
        Ok(ip) => !ip.to_canonical().is_unspecified(),
        Err(_) => valid_hostname(&server.address.to_ascii_lowercase()),
    };
    if !valid_address {
        return Err(Invalid(
            "server.address must be a DNS name or IP address without a port",
        ));
    }
    if server.port == 0 {
        return Err(Invalid("server.port must be between 1 and 65535"));
    }
    if java.version == 0 {
        return Err(Invalid("java.version must be positive"));
    }
    if java.min_ram == 0 || java.min_ram > java.max_ram {
        return Err(Invalid("expected 0 < java.min_ram <= java.max_ram in MiB"));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SURVIVAL: &str = r#"
[profile]
name = "Survival"
version = "1.21.1"
loader = "fabric"

[server]
address = "play.example.com"
port = 25565

[java]
version = 21
min_ram = 1024
max_ram = 4096
"#;

    #[test]
    fn parses_profiles_and_round_trips_supported_loaders() {
        let profile = parse_profile(SURVIVAL).unwrap();
        assert_eq!(profile.profile.description, "");
        assert_eq!(profile.profile.loader_version, None);
        assert_eq!(profile.server.port, 25565);
        assert_eq!(profile.java.version, 21);
        for (name, loader) in [
            ("vanilla", Loader::Vanilla),
            ("forge", Loader::Forge),
            ("neoforge", Loader::NeoForge),
            ("fabric", Loader::Fabric),
            ("quilt", Loader::Quilt),
        ] {
            let text = SURVIVAL.replace("fabric", name);
            let parsed = parse_profile(&text).unwrap();
            assert_eq!(parsed.profile.loader, loader);
            assert_eq!(loader.to_string(), name);
            assert_eq!(
                parse_profile(&toml::to_string(&parsed).unwrap()).unwrap(),
                parsed
            );
        }
    }

    #[test]
    fn accepts_ip_addresses_and_explicit_loader_versions() {
        let text = SURVIVAL.replace(
            "[profile]",
            "[profile]\ndescription = 'Классическое выживание'\nloader_version = '0.16.0+build.1'",
        ).replace("1.21.1", "24w14a").replace("4096", "1024");
        for addr in [
            "localhost",
            "127.0.0.1",
            "2001:db8::1",
            "xn--e1afmkfd.xn--p1ai",
        ] {
            let parsed = parse_profile(&text.replace("play.example.com", addr)).unwrap();
            assert_eq!(parsed.server.address, addr);
            assert_eq!(parsed.profile.description, "Классическое выживание");
            assert_eq!(
                parsed.profile.loader_version.as_deref(),
                Some("0.16.0+build.1")
            );
        }
    }

    #[test]
    fn rejects_invalid_addresses_and_ports() {
        for address in [
            "",
            "0.0.0.0",
            "::",
            "::ffff:0.0.0.0",
            "0X00",
            "999.0.0.1",
            "play:23456",
            "http://host",
            "[::1]:25565",
            "foo..bar",
            "-host",
            "a@b",
            "host/dir",
        ] {
            assert!(
                parse_profile(&SURVIVAL.replace("play.example.com", address)).is_err(),
                "{address}"
            );
        }
        for port in ["0", "-1", "65536"] {
            assert!(parse_profile(&SURVIVAL.replace("25565", port)).is_err());
        }
    }

    #[test]
    fn rejects_ambiguous_or_invalid_profile_settings() {
        for (key, value) in [
            ("Survival", " "),
            ("Survival", "a\\nb"),
            ("1.21.1", "../local"),
            ("fabric", "unknown"),
            ("[profile]", "[profile]\nloader_version = ''"),
            ("[profile]", "[profile]\ndescription = \"a\\tb\""),
            ("version = 21", "version = 0"),
            ("1024", "0"),
            ("4096", "512"),
            ("4096", "4294967296"),
        ] {
            assert!(
                parse_profile(&SURVIVAL.replace(key, value)).is_err(),
                "{key}: {value}"
            );
        }
        for section in ["[profile]", "[server]", "[java]"] {
            let text = SURVIVAL.replace(section, &format!("{section}\nextra = true"));
            assert!(parse_profile(&text).is_err());
        }
        assert!(parse_profile(&format!("id = 'fake'\n{SURVIVAL}")).is_err());
        assert!(parse_profile("[profile]").is_err());
    }

    #[test]
    fn restricts_ids_to_portable_non_reserved_names() {
        assert!(valid_profile_id("Survival_2026-1"));
        assert!(valid_profile_id("a"));
        assert!(valid_profile_id(&"X".repeat(64)));
        assert!(!valid_profile_id(&"X".repeat(65)));
        for id in [
            "",
            ".",
            "..",
            "a.b",
            "a/b",
            "a\\b",
            "c:",
            "сборка",
            "name ",
            "ASSETS",
            "Libraries",
            "Con",
            "prn",
            "aux",
            "nul",
            "com1",
            "LPT9",
        ] {
            assert!(!valid_profile_id(id), "{id}");
        }
    }
}
