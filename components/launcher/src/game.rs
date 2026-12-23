use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use abstraction_config::{ClientProfile, Loader, normalize_origin, valid_profile_id};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

mod java;
mod neoforge;
mod sync;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Play {
    #[serde(rename = "type")]
    action: String,
    profile: String,
    token: String,
    memory: u32,
}

#[derive(Deserialize)]
struct Identity {
    login: String,
}

struct Install<'a> {
    root: &'a Path,
    java: &'a Path,
    minecraft: &'a str,
    neoforge: &'a str,
    username: &'a str,
    min_ram: u32,
    max_ram: u32,
}

struct Client<'a> {
    http: ureq::Agent,
    origin: String,
    token: String,
    notify: &'a dyn Fn(String),
}

impl Client<'_> {
    fn status(&self, stage: &str, message: &str) {
        (self.notify)(json!({"type":"game","stage":stage,"message":message}).to_string());
    }

    fn api<T: serde::de::DeserializeOwned>(&self, endpoint: &str, limit: u64) -> Result<T> {
        let url = format!("{}/api/v1/{endpoint}", self.origin);
        let mut response = self
            .http
            .get(&url)
            .header("Authorization", format!("Bearer {}", self.token))
            .call()
            .map_err(|error| match error {
                ureq::Error::StatusCode(401) => anyhow::anyhow!("Сессия истекла. Войди снова."),
                _ => anyhow::anyhow!("Ошибка запроса {endpoint}: {error}"),
            })?;
        ensure!(response.status() == 200, "Неожиданный ответ LaunchServer");
        let mut bytes = Vec::new();
        response
            .body_mut()
            .as_reader()
            .take(limit + 1)
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 <= limit,
            "Слишком большой ответ LaunchServer"
        );
        serde_json::from_slice(&bytes).context("Неверный формат ответа LaunchServer")
    }
}

fn base_dir() -> Result<PathBuf> {
    #[cfg(windows)]
    let path = PathBuf::from(std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA не задан")?)
        .join("Abstraction");
    #[cfg(not(windows))]
    let path = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
        .context("HOME не задан")?
        .join("abstraction");
    ensure!(path.is_absolute(), "Путь к данным должен быть абсолютным");
    fs::create_dir_all(&path)?;
    path.canonicalize()
        .map(|p| {
            #[cfg(windows)]
            if let Some(value) = p.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
                return PathBuf::from(value);
            }
            p
        })
        .map_err(Into::into)
}

fn directory(path: &Path) -> Result<()> {
    match fs::create_dir(path) {
        Ok(()) => (),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(error.into()),
    }
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_dir() && !linked(&metadata),
        "Небезопасный каталог {}",
        path.display()
    );
    Ok(())
}

fn linked(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    meta.is_symlink()
}

fn lock(dir: &Path) -> Result<File> {
    let lock = File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .open(dir.join("game.lock"))?;
    lock.try_lock()
        .context("Уже запущен другой экземпляр игры или установки")?;
    Ok(lock)
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .https_only(true)
        .max_redirects(0)
        .proxy(None)
        .timeout_connect(Some(Duration::from_secs(12)))
        .timeout_per_read(Some(Duration::from_secs(40)))
        .timeout_global(Some(Duration::from_secs(600)))
        .max_idle_connections_per_host(8)
        .build()
        .into()
}

fn run(origin: &str, payload: &str, notify: &dyn Fn(String)) -> Result<()> {
    ensure!(payload.len() <= 4096, "Запрос слишком большой");
    let request: Play = serde_json::from_str(payload).context("Некорректный запрос запуска")?;
    ensure!(
        request.action == "play"
            && valid_profile_id(&request.profile)
            && sync::valid_path(&request.profile)
            && request.token.len() == 64
            && request.token.bytes().all(|b| b.is_ascii_hexdigit()),
        "Некорректные данные запуска"
    );
    let origin = normalize_origin(origin)
        .filter(|s| s.starts_with("https://"))
        .context("Для запуска требуется HTTPS")?;
    let client = Client {
        http: agent(),
        origin,
        token: request.token,
        notify,
    };
    client.status("checking", "Проверка сессии…");
    let user: Identity = client.api("auth/me", 4096)?;
    ensure!(
        (1..=16).contains(&user.login.len())
            && user
                .login
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_'),
        "Для Minecraft нужно игровое имя до 16 символов из латинских букв, цифр и _"
    );
    let id = request.profile;
    let mut profile: Value = client.api(&format!("profiles/{id}"), 64 * 1024)?;
    ensure!(
        profile.get("id").and_then(Value::as_str) == Some(&id),
        "Несовпадение профиля"
    );
    profile.as_object_mut().unwrap().remove("id");
    let profile: ClientProfile = serde_json::from_value(profile)?;
    let info = &profile.profile;
    ensure!(
        info.loader == Loader::NeoForge
            && info.version == "1.21.1"
            && info.loader_version.as_deref() == Some("21.1.268")
            && profile.java.version == 21,
        "Эта версия поддерживает Minecraft 1.21.1, NeoForge 21.1.268 и Java 21"
    );
    ensure!(
        profile.java.min_ram >= 256
            && (profile.java.min_ram..=profile.java.max_ram.min(65536)).contains(&request.memory),
        "Объём памяти за пределами настроек профиля"
    );
    let manifest: sync::Manifest =
        client.api(&format!("profiles/{id}/manifest"), 32 * 1024 * 1024)?;
    let plan = manifest.validate(&id)?;
    let base = base_dir()?;
    let _guard = lock(&base)?;
    let project = format!("{:x}", Sha256::digest(client.origin.as_bytes()));
    let mut root = base.clone();
    for part in ["instances", &project[..16], &id] {
        root.push(part);
        directory(&root)?;
    }
    for name in [".abstraction", "logs"] {
        directory(&root.join(name))?;
    }
    let java = java::install(&base, &client)?;
    sync::apply(&root, &client, plan)?;
    let active: Identity = client.api("auth/me", 4096)?;
    ensure!(
        active.login == user.login,
        "Сессия изменилась. Войди снова."
    );
    let install = Install {
        root: &root,
        java: &java,
        minecraft: &info.version,
        neoforge: "21.1.268",
        username: &user.login,
        min_ram: profile.java.min_ram,
        max_ram: request.memory,
    };
    neoforge::run(&install, &|message| {
        if message == "running" {
            client.status("running", "Minecraft запущен");
        } else {
            client.status("prepare", message);
        }
    })
}

pub fn start(origin: &str, payload: &str, notify: impl Fn(String)) {
    let result = run(origin, payload, &notify);
    let (stage, message) = match result {
        Ok(()) => ("done", "Игра закрыта".to_owned()),
        Err(error) => ("error", format!("{error:#}").chars().take(400).collect()),
    };
    notify(json!({"type":"game","stage":stage,"message":message}).to_string());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_origin_and_commands_never_start_downloads() {
        let valid =
            json!({"type":"play","profile":"NovaAera","token":"ab".repeat(32),"memory":4096});
        for origin in [
            "http://localhost",
            "https://x.test/private",
            "https://u@x.test",
        ] {
            assert!(run(origin, &valid.to_string(), &|_| panic!()).is_err());
        }
        for invalid in [
            json!({"cmd":"run"}),
            json!({"type":"play","profile":"../a","token":"a","memory":512}),
        ] {
            assert!(run("https://x.test", &invalid.to_string(), &|_| panic!()).is_err());
        }
    }

    #[test]
    fn game_lock_excludes_a_second_launcher() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let first = lock(dir.path())?;
        assert!(lock(dir.path()).is_err());
        drop(first);
        drop(lock(dir.path())?);
        Ok(())
    }

    #[test]
    #[ignore = "requires a private copy of a prepared NovaAera client, a JRE archive and a display"]
    fn prepared_profile() -> Result<()> {
        let base = PathBuf::from(std::env::var("ABSTRACTION_TEST_DATA")?);
        let root = base.join("Nova Aera");
        let client = Client {
            http: agent(),
            origin: "https://example.invalid".into(),
            token: String::new(),
            notify: &|line| {
                if !line.contains("checking") && !line.contains("current") {
                    println!("{line}")
                }
            },
        };
        let mut data: Value = serde_json::from_slice(&fs::read(base.join("manifest.json"))?)?;
        data["id"] = json!("NovaAera");
        let plan = serde_json::from_value::<sync::Manifest>(data)?.validate("NovaAera")?;
        let java = java::install(&base, &client)?;
        for dir in [".abstraction", "logs"] {
            directory(&root.join(dir))?;
        }
        sync::apply(&root, &client, plan)?;
        let install = Install {
            root: &root,
            java: &java,
            minecraft: "1.21.1",
            neoforge: "21.1.268",
            username: "Player",
            min_ram: 512,
            max_ram: 1536,
        };
        neoforge::run(&install, &|m| println!("{m}"))
    }
}
