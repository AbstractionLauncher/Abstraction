use std::fmt;
use std::net::IpAddr;

use serde::Deserialize;

#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Auth {
    pub host: String,
    pub port: u16,
    pub database: String,
    pub user: String,
    pub password: String,
    #[serde(default = "default_schema")]
    pub schema: String,
    pub table: String,
    pub login_column: String,
    pub password_column: String,
    pub hash: String,
    #[serde(default = "default_session_minutes")]
    pub session_minutes: u32,
}

fn default_schema() -> String {
    "public".into()
}

fn default_session_minutes() -> u32 {
    60
}

impl fmt::Debug for Auth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Auth")
            .field("password", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

fn valid_identifier(value: &str) -> bool {
    value.len() <= 63
        && value.starts_with(|c: char| c == '_' || c.is_ascii_alphabetic())
        && value
            .bytes()
            .all(|b| b == b'_' || b.is_ascii_alphanumeric())
}

impl Auth {
    pub(super) fn validate(&self) -> Result<(), &'static str> {
        if self.host != "localhost" && !self.host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
        {
            return Err("auth.host must be localhost or a loopback IP address");
        }
        if self.port == 0 {
            return Err("auth.port must be nonzero");
        }
        for name in [&self.database, &self.user] {
            if name.trim().is_empty() || name.len() > 63 || name.contains(char::is_control) {
                return Err(
                    "auth.database and auth.user must be nonempty names of at most 63 bytes without control characters",
                );
            }
        }
        if self.password.trim().is_empty() || self.password.contains('\0') {
            return Err("auth.password must be nonempty and contain no NUL bytes");
        }
        for name in [
            &self.schema,
            &self.table,
            &self.login_column,
            &self.password_column,
        ] {
            if !valid_identifier(name) {
                return Err(
                    "auth schema, table and column names must match [A-Za-z_][A-Za-z0-9_]{0,62}",
                );
            }
        }
        if self.login_column == self.password_column {
            return Err("auth.login_column and auth.password_column must differ");
        }
        if self.hash != "bcrypt" {
            return Err("auth.hash must be bcrypt");
        }
        if !(1..=1440).contains(&self.session_minutes) {
            return Err("auth.session_minutes must be in 1..=1440");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use crate::{Config, load, load_or_create};

    const CANARY: &str = "redaction_test_marker";

    fn config_text() -> String {
        let defaults = toml::to_string(&Config::default()).unwrap();
        format!(
            r#"{defaults}
[auth]
host = "localhost"
port = 5432
database = "accounts"
user = "reader"
password = "{CANARY}"
table = "players"
login_column = "username"
password_column = "pass_hash"
hash = "bcrypt"
"#
        )
    }

    #[test]
    fn loads_auth_with_defaults_and_keeps_credentials_private() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("LaunchServer.toml");
        let text = config_text();
        fs::write(&path, &text).unwrap();
        let config = load_or_create(&path).unwrap();
        let auth = config.auth.as_ref().unwrap();
        assert_eq!(auth.schema, "public");
        assert_eq!(auth.session_minutes, 60);
        assert_eq!(auth.password, CANARY);
        assert!(!format!("{auth:?}").contains(CANARY));
        assert!(!format!("{config:#?}").contains(CANARY));
        let serialized = toml::to_string(&config).unwrap();
        assert!(!serialized.contains(CANARY));
        assert!(!serialized.contains("[auth]"));
        assert_eq!(fs::read_to_string(path).unwrap(), text);
    }

    #[test]
    fn disallows_anonymous_access_when_auth_is_configured() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("LaunchServer.toml");
        let text = config_text().replace("[network]", "[network]\nallow_anonymous = true");
        fs::write(&path, &text).unwrap();
        let error = load_or_create(&path).unwrap_err();
        assert!(error.to_string().contains("network.allow_anonymous"));
        assert_eq!(fs::read_to_string(&path).unwrap(), text);

        fs::write(
            &path,
            text.replace("allow_anonymous = true", "allow_anonymous = false"),
        )
        .unwrap();
        assert!(load(&path).unwrap().auth.is_some());
    }

    #[test]
    fn accepts_loopback_addresses_and_explicit_session_limits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("LaunchServer.toml");
        for (host, minutes) in [("127.0.0.1", 1), ("::1", 1440)] {
            let schema = "_".repeat(63);
            let text = config_text().replace("localhost", host);
            fs::write(
                &path,
                format!("{text}schema = '{schema}'\nsession_minutes = {minutes}"),
            )
            .unwrap();
            let auth = load(&path).unwrap().auth.unwrap();
            assert_eq!(auth.schema, schema);
            assert_eq!(auth.session_minutes, minutes);
        }
    }

    #[test]
    fn rejects_invalid_auth_without_exposing_or_overwriting_input() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("LaunchServer.toml");
        let text = config_text();
        for invalid in [
            text.replace("localhost", "192.0.2.1"),
            text.replace("localhost", "db.example.com"),
            text.replace("5432", "0"),
            text.replace("accounts", " "),
            text.replace("reader", ""),
            text.replace(CANARY, " "),
            text.replace(CANARY, "\\u0000"),
            text.replace("players", "public.players"),
            text.replace("players", &"a".repeat(64)),
            text.replace("username", "1login"),
            text.replace("pass_hash", "username"),
            text.replace("pass_hash", "pwd\";"),
            text.replace("bcrypt", CANARY),
            text.replace("hash = \"bcrypt\"", ""),
            text.replace(&format!("password = \"{CANARY}\""), ""),
            text.replace(&format!("\"{CANARY}\""), &format!("[\"{CANARY}\"]")),
            text.replace(&format!("{CANARY}\""), CANARY),
            format!("{text}schema = 'игроки'"),
            format!("{text}session_minutes = 0"),
            format!("{text}session_minutes = 1441"),
            format!("{text}{CANARY} = true"),
        ] {
            fs::write(&path, &invalid).unwrap();
            let error = load_or_create(&path).unwrap_err();
            for message in [error.to_string(), format!("{error:#?}")] {
                assert!(!message.contains(CANARY));
                assert!(!message.contains("pass_hash"));
            }
            assert!(std::error::Error::source(&error).is_none());
            assert_eq!(fs::read_to_string(&path).unwrap(), invalid);
        }
    }
}
