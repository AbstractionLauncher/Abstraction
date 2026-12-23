use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use abstraction_config::Auth;
use anyhow::{Context, Result, anyhow, bail, ensure};
use tokio::{task, time};
use tokio_postgres::{Config, NoTls, config::SslMode};

const DATABASE_TIMEOUT: Duration = Duration::from_secs(5);
const DUMMY_HASH: &str = "$2b$12$.....................................................";

pub async fn verify(config: &Auth, login: &str, password: String) -> Result<Option<String>> {
    if login.is_empty() || login.contains('\0') || !valid_password(&password) {
        return Ok(None);
    }
    ensure!(config.hash == "bcrypt", "unsupported password hash");
    let account = time::timeout(DATABASE_TIMEOUT, lookup(config, login))
        .await
        .context("account lookup timed out")??;
    task::spawn_blocking(move || check_password(account, &password))
        .await
        .context("password verification task failed")
}

fn local_address(host: &str) -> Result<IpAddr> {
    if host.eq_ignore_ascii_case("localhost") {
        return Ok(Ipv4Addr::LOCALHOST.into());
    }
    let address = host.parse::<IpAddr>().context("invalid database address")?;
    ensure!(address.is_loopback(), "database must be local");
    Ok(address)
}

async fn lookup(config: &Auth, login: &str) -> Result<Option<(String, String)>> {
    let address = local_address(&config.host)?;
    let (client, connection) = Config::new()
        .host(address.to_string())
        .port(config.port)
        .dbname(&config.database)
        .user(&config.user)
        .password(&config.password)
        .ssl_mode(SslMode::Disable)
        .options("-c statement_timeout=3000 -c search_path=pg_catalog")
        .connect(NoTls)
        .await
        .map_err(|_| anyhow!("account database connection failed"))?;

    let sql = format!(
        r#"SELECT "{name}"::text,
                  CASE WHEN octet_length("{hash}"::text) = 60 THEN "{hash}"::text END
           FROM "{schema}"."{table}"
           WHERE lower("{name}"::text) = lower($1::text)
           LIMIT 2"#,
        name = config.login_column,
        hash = config.password_column,
        schema = config.schema,
        table = config.table,
    );
    let rows = tokio::select! {
        result = async { client.query(sql.as_str(), &[&login]).await } => {
            result.map_err(|_| anyhow!("account lookup failed"))?
        }
        _ = connection => bail!("account database connection closed"),
    };
    let [row] = rows.as_slice() else {
        return Ok(None);
    };
    let name: String = row.try_get(0)?;
    let hash: Option<String> = row.try_get(1)?;
    Ok(hash.map(|hash| (name, hash)))
}

fn valid_password(password: &str) -> bool {
    (1..=72).contains(&password.len()) && !password.contains('\0')
}

fn allowed_hash(hash: &str) -> bool {
    let bytes = hash.as_bytes();
    bytes.len() == 60
        && matches!(hash.get(..4), Some("$2a$" | "$2b$" | "$2y$"))
        && matches!(
            &bytes[4..7],
            [b'0', b'4'..=b'9', b'$'] | [b'1', b'0'..=b'4', b'$']
        )
        && bytes[7..]
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'/'))
}

fn check_password(account: Option<(String, String)>, password: &str) -> Option<String> {
    if let Some((login, hash)) = account
        && allowed_hash(&hash)
        && let Ok(valid) = bcrypt::verify(password, &hash)
    {
        return valid.then_some(login);
    }
    let _ = bcrypt::verify(password, DUMMY_HASH);
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_only_local_addresses() {
        assert_eq!(local_address("localhost").unwrap(), Ipv4Addr::LOCALHOST);
        assert!(local_address("::1").is_ok());
        assert!(local_address("127.0.0.1").is_ok());
        assert!(local_address("db.example.org").is_err());
        assert!(local_address("192.0.2.1").is_err());
        assert!(local_address("0.0.0.0").is_err());
    }

    #[test]
    fn password_limit_counts_bytes() {
        assert!(valid_password(&"я".repeat(36)));
        assert!(!valid_password(&format!("{}x", "я".repeat(36))));
        assert!(!valid_password(&"x".repeat(73)));
        assert!(!valid_password(""));
        assert!(!valid_password("one\0two"));
    }

    #[test]
    fn rejects_invalid_formats_and_excessive_cost_before_bcrypt() {
        for prefix in ["$2a$04$", "$2b$12$", "$2y$14$"] {
            assert!(allowed_hash(&format!("{prefix}{}", &DUMMY_HASH[7..])));
        }
        for prefix in ["$2a$03$", "$2b$15$", "$2y$31$", "$2b$+4$", "$2x$12$"] {
            assert!(!allowed_hash(&format!("{prefix}{}", &DUMMY_HASH[7..])));
        }
        assert!(!allowed_hash(&DUMMY_HASH[1..]));
        assert!(!allowed_hash(&DUMMY_HASH.replace('.', "!")));
        assert!(!allowed_hash(&"я".repeat(30)));
    }

    #[test]
    fn returns_canonical_login_only_for_the_correct_password() {
        let account = (
            "NovaAera".to_owned(),
            bcrypt::hash("test password", 4).unwrap(),
        );
        assert_eq!(
            check_password(Some(account.clone()), "test password").as_deref(),
            Some("NovaAera")
        );
        assert_eq!(check_password(Some(account), "wrong"), None);
    }

    #[test]
    fn missing_accounts_and_invalid_hashes_cannot_authenticate() {
        assert!(!bcrypt::verify("password", DUMMY_HASH).unwrap());
        assert_eq!(check_password(None, "password"), None);
        let invalid = ("NovaAera".to_owned(), "not a hash".to_owned());
        assert_eq!(check_password(Some(invalid), "password"), None);
    }
}
