use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

use super::{Client, directory, linked};

const BASE_HASH: &str = "610462f6be6a579fa070263a8c2f0c0e99204c4f76ef8fbcd3b5ae9009c25924";

#[derive(Deserialize)]
pub(super) struct Manifest {
    id: String,
    files: Vec<Entry>,
}

#[derive(Deserialize)]
pub(super) struct Entry {
    path: String,
    url: String,
    sha256: String,
    size: u64,
}

pub(super) fn valid_path(path: &str) -> bool {
    path.len() <= 512
        && path.split('/').count() <= 32
        && path.split('/').all(|part| {
            let stem = part
                .split('.')
                .next()
                .unwrap_or("")
                .trim_end()
                .to_ascii_lowercase();
            !part.is_empty()
                && part.len() <= 240
                && !part.starts_with('.')
                && !part.ends_with(['.', ' '])
                && !part.contains(['\\', ':', '*', '?', '"', '<', '>', '|'])
                && !part.contains(char::is_control)
                && !matches!(
                    stem.as_str(),
                    "nul" | "aux" | "con" | "prn" | "conin$" | "conout$"
                )
                && !matches!(
                    stem.as_bytes(),
                    [b'c', b'o', b'm', b'0'..=b'9'] | [b'l', b'p', b't', b'0'..=b'9']
                )
        })
}

fn pack(path: &str) -> bool {
    matches!(
        path.split_once('/').map(|(dir, _)| dir),
        Some("mods" | "config" | "defaultconfigs" | "resourcepacks" | "shaderpacks" | "kubejs")
    )
}

fn official(url: &str) -> bool {
    let Some((host, path)) = url.strip_prefix("https://").and_then(|s| s.split_once('/')) else {
        return false;
    };
    matches!(
        host,
        "piston-meta.mojang.com"
            | "piston-data.mojang.com"
            | "resources.download.minecraft.net"
            | "libraries.minecraft.net"
            | "maven.neoforged.net"
    ) && valid_path(path)
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/-._+".contains(&b))
}

impl Manifest {
    pub(super) fn validate(mut self, id: &str) -> Result<Vec<Entry>> {
        ensure!(
            self.id == id && self.files.len() <= 100_000,
            "Неверный манифест"
        );
        self.files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        let mut names = HashSet::new();
        let mut hash = Sha256::new();
        let mut size = 0u64;
        for entry in &self.files {
            let path = &entry.path;
            ensure!(
                valid_path(path) && names.insert(path.to_lowercase()),
                "Недопустимый путь в сборке: {path}"
            );
            ensure!(
                entry.sha256.len() == 64 && entry.sha256.bytes().all(|b| b.is_ascii_hexdigit()),
                "Неверная сумма файла {path}"
            );
            size = size.saturating_add(entry.size);
            ensure!(
                size <= 64 * 1024 * 1024 * 1024 && entry.size <= 4 * 1024 * 1024 * 1024,
                "Слишком большая сборка"
            );
            if pack(path) {
                ensure!(
                    entry
                        .url
                        .ends_with(&format!("/api/v1/files/{}", entry.sha256)),
                    "Неверный адрес файла {path}"
                );
            } else {
                ensure!(
                    official(&entry.url),
                    "Неподдерживаемый источник файла {path}"
                );
                hash.update(format!("{}\0{}\0{}\n", path, entry.sha256, entry.size));
            }
        }
        for path in &names {
            for (end, _) in path.match_indices('/') {
                ensure!(!names.contains(&path[..end]), "Конфликт имён файлов");
            }
        }
        ensure!(
            format!("{:x}", hash.finalize()) == BASE_HASH,
            "Файлы Minecraft 1.21.1 или NeoForge 21.1.268 отличаются от проверенной версии"
        );
        Ok(self.files)
    }
}

fn target(root: &Path, relative: &str) -> Result<PathBuf> {
    ensure!(valid_path(relative), "Недопустимый путь");
    let mut parent = root.to_owned();
    if let Some((dirs, _)) = relative.rsplit_once('/') {
        for dir in dirs.split('/') {
            parent.push(dir);
            directory(&parent)?;
        }
    }
    let file = root.join(relative);
    match fs::symlink_metadata(&file) {
        Ok(meta) => ensure!(
            meta.is_file() && !linked(&meta),
            "Небезопасный путь {relative}"
        ),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    Ok(file)
}

fn matches(path: &Path, entry: &Entry) -> Result<bool> {
    if !path.try_exists()? || path.metadata()?.len() != entry.size {
        return Ok(false);
    }
    let mut file = File::open(path)?;
    let mut hash = Sha256::new();
    io::copy(&mut file, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()) == entry.sha256)
}

struct Transfer<'a> {
    http: &'a ureq::Agent,
    origin: &'a str,
    token: &'a str,
    bytes: AtomicU64,
    failed: AtomicBool,
}

impl Transfer<'_> {
    fn fetch(&self, entry: &Entry, destination: &Path) -> Result<()> {
        let request = if pack(&entry.path) {
            self.http
                .get(format!("{}/api/v1/files/{}", self.origin, entry.sha256))
                .header("Authorization", format!("Bearer {}", self.token))
        } else {
            self.http.get(&entry.url)
        };
        let mut response = request.call()?;
        ensure!(response.status() == 200, "HTTP {}", response.status());
        let mut reader = response.body_mut().as_reader();
        let mut output =
            NamedTempFile::new_in(destination.parent().context("Нет каталога файла")?)?;
        let mut hash = Sha256::new();
        let mut read = 0u64;
        let mut buffer = [0u8; 65536];
        let result = (|| -> Result<()> {
            loop {
                let n = reader.read(&mut buffer)?;
                if n == 0 {
                    break;
                }
                ensure!(read + n as u64 <= entry.size, "Превышен размер файла");
                output.write_all(&buffer[..n])?;
                hash.update(&buffer[..n]);
                read += n as u64;
                self.bytes.fetch_add(n as u64, Ordering::Relaxed);
            }
            ensure!(
                read == entry.size && format!("{:x}", hash.finalize()) == entry.sha256,
                "Не совпадает размер или SHA-256"
            );
            output.persist(destination)?;
            Ok(())
        })();
        if result.is_err() {
            self.bytes.fetch_sub(read, Ordering::Relaxed);
        }
        result
    }

    fn retry(&self, entry: &Entry, destination: &Path) -> Result<()> {
        for attempt in 0..3 {
            match self.fetch(entry, destination) {
                Ok(()) => return Ok(()),
                Err(e) if attempt == 2 => {
                    return Err(e).with_context(|| format!("Не удалось скачать {}", entry.path));
                }
                Err(_) => thread::sleep(Duration::from_millis(400 << attempt)),
            }
        }
        unreachable!()
    }
}

fn downloads(root: &Path, client: &Client<'_>, jobs: &[&Entry]) -> Result<()> {
    if jobs.is_empty() {
        return Ok(());
    }
    let total: u64 = jobs.iter().map(|e| e.size).sum();
    let transfer = Transfer {
        http: &client.http,
        origin: &client.origin,
        token: &client.token,
        bytes: AtomicU64::new(0),
        failed: AtomicBool::new(false),
    };
    let cursor = AtomicUsize::new(0);
    let start = Instant::now();
    thread::scope(|scope| {
        let threads: Vec<_> = (0..jobs.len().min(8))
            .map(|_| {
                scope.spawn(|| -> Result<()> {
                    while !transfer.failed.load(Ordering::Relaxed) {
                        let Some(entry) = jobs.get(cursor.fetch_add(1, Ordering::Relaxed)) else {
                            break;
                        };
                        if let Err(error) = transfer.retry(entry, &root.join(&entry.path)) {
                            transfer.failed.store(true, Ordering::Relaxed);
                            return Err(error);
                        }
                    }
                    Ok(())
                })
            })
            .collect();
        loop {
            let current = transfer.bytes.load(Ordering::Relaxed);
            let speed = (current as f64 / start.elapsed().as_secs_f64().max(0.1)) as u64;
            let eta = total.saturating_sub(current).checked_div(speed);
            (client.notify)(
                json!({"type":"game","stage":"download","message":"Загрузка сборки",
                "current":current,"total":total,"speed":speed,"eta":eta})
                .to_string(),
            );
            if threads.iter().all(thread::ScopedJoinHandle::is_finished) {
                break;
            }
            thread::sleep(Duration::from_millis(150));
        }
        for handle in threads {
            handle
                .join()
                .map_err(|_| anyhow::anyhow!("Поток загрузки остановлен"))??;
        }
        Ok(())
    })
}

pub(super) fn apply(root: &Path, client: &Client<'_>, plan: Vec<Entry>) -> Result<()> {
    let state = root.join(".abstraction");
    let file = state.join("managed.json");
    let old: BTreeMap<String, String> = match fs::read(&file) {
        Ok(bytes) => serde_json::from_slice(&bytes).context("Повреждён список файлов сборки")?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => BTreeMap::new(),
        Err(e) => return Err(e.into()),
    };
    let mut next = BTreeMap::new();
    let mut pending = Vec::new();
    for (index, entry) in plan.iter().enumerate() {
        let path = target(root, &entry.path)?;
        if !matches(&path, entry)? {
            pending.push(entry);
        }
        if pack(&entry.path) {
            next.insert(entry.path.clone(), entry.sha256.clone());
        }
        if index % 50 == 0 || index + 1 == plan.len() {
            (client.notify)(
                json!({"type":"game","stage":"checking","message":"Проверка файлов",
                "current":index+1,"total":plan.len()})
                .to_string(),
            );
        }
    }
    let staging = tempfile::Builder::new()
        .prefix("sync-")
        .tempdir_in(&state)?;
    for item in &pending {
        target(staging.path(), &item.path)?;
    }
    downloads(staging.path(), client, &pending)?;
    let archive = state.join("backups");
    directory(&archive)?;
    let backup = tempfile::tempdir_in(&archive)?;
    let keep = backup.path().to_path_buf();
    let mut saved = false;
    for name in old
        .keys()
        .filter(|s| !next.contains_key(*s))
        .chain(pending.iter().filter(|e| pack(&e.path)).map(|e| &e.path))
    {
        if !valid_path(name) || !pack(name) {
            bail!("Недопустимый путь в списке файлов сборки")
        }
        let dest = target(root, name)?;
        if dest.try_exists()? {
            let path = target(&keep, name)?;
            saved = true;
            fs::copy(&dest, &path)?;
        }
    }
    if saved {
        let _ = backup.keep();
    }
    for item in &pending {
        let dest = target(root, &item.path)?;
        fs::rename(staging.path().join(&item.path), dest)
            .with_context(|| format!("Не удалось обновить {}", item.path))?;
    }
    for name in old.keys().filter(|s| !next.contains_key(*s)) {
        let dest = target(root, name)?;
        if dest.try_exists()? && !next.keys().any(|key| key.eq_ignore_ascii_case(name)) {
            fs::remove_file(dest)?;
        }
    }
    let mut tmp = NamedTempFile::new_in(state)?;
    serde_json::to_writer(&mut tmp, &next)?;
    tmp.persist(file)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn rejects_escape_and_untrusted_origins() {
        for path in [
            "../mods/evil.jar",
            "/etc/passwd",
            "dir/CON.txt",
            "k/NUL",
            "a\\b",
            "C:/temp",
            "x/.ssh/id",
            "x/a:b",
        ] {
            assert!(!valid_path(path), "{path}");
        }
        assert!(valid_path("config/Русский язык/config.toml"));
        assert!(!official(
            "https://libraries.minecraft.net.evil.example/mod.jar"
        ));
        assert!(!official("https://maven.neoforged.net/../evil.jar"));
        assert!(official("https://resources.download.minecraft.net/aa/abc"));
        assert!(
            Manifest {
                id: "one".into(),
                files: vec![]
            }
            .validate("one")
            .is_err()
        );
    }

    #[test]
    fn modified_files_only_and_preserved_player_data() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        directory(&root.join(".abstraction"))?;
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let client = Client {
            http: ureq::Agent::config_builder().proxy(None).build().into(),
            origin: format!("http://{}", listener.local_addr()?),
            token: "fake".into(),
            notify: &|_| {},
        };
        let server = thread::spawn(move || {
            for body in ["old", "new"] {
                let (mut socket, _) = listener.accept().unwrap();
                let mut bytes = [0u8; 4096];
                let size = socket.read(&mut bytes).unwrap();
                let headers = String::from_utf8_lossy(&bytes[..size]).to_lowercase();
                assert!(headers.starts_with("get /api/v1/files/"));
                assert!(headers.contains("authorization: bearer fake"));
                write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\n{body}"
                )
                .unwrap();
            }
        });
        let entry = |body: &str| Entry {
            path: "mods/a.jar".into(),
            size: 3,
            url: "https://third.example/".into(),
            sha256: format!("{:x}", Sha256::digest(body.as_bytes())),
        };
        apply(root, &client, vec![entry("old")])?;
        fs::write(root.join("mods/user.jar"), "keep")?;
        apply(root, &client, vec![entry("old")])?;
        apply(root, &client, vec![entry("new")])?;
        server.join().unwrap();
        assert_eq!(fs::read(root.join("mods/a.jar"))?, b"new");
        assert!(apply(root, &client, vec![entry("bad")]).is_err());
        assert_eq!(fs::read(root.join("mods/a.jar"))?, b"new");
        apply(root, &client, vec![])?;
        assert!(!root.join("mods/a.jar").exists());
        assert_eq!(fs::read(root.join("mods/user.jar"))?, b"keep");
        Ok(())
    }
}
