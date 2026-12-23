pub(crate) mod source;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;

use abstraction_config::{ClientProfile, parse_profile, valid_profile_id};
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use tempfile::{NamedTempFile, TempPath};

use crate::minecraft::{self, Game};
use source::Stamp;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SyncMode {
    Profiles,
    Updates,
    All,
}

#[derive(Default)]
pub struct Catalog {
    pub profiles: BTreeMap<String, ClientProfile>,
    pub manifests: BTreeMap<String, Arc<[Entry]>>,
    pub games: BTreeMap<String, Arc<Game>>,
    pub blobs: HashMap<String, Arc<Blob>>,
}

#[derive(Clone)]
pub struct Entry {
    pub path: String,
    pub blob: Arc<Blob>,
    #[cfg(unix)]
    stamp: Stamp,
}

pub struct Blob {
    pub file: TempPath,
    pub sha256: String,
    pub size: u64,
}

impl Blob {
    pub fn open(&self) -> Result<fs::File> {
        let root = self
            .file
            .parent()
            .and_then(Path::parent)
            .context("missing cache path")?;
        source::open(root, &self.file)
    }
}

pub(crate) fn profiles(root: &Path) -> Result<BTreeMap<String, ClientProfile>> {
    let dir = root.join("profiles");
    source::directory(&dir)?;
    let mut list = BTreeMap::new();
    let mut ids = HashSet::new();
    for item in fs::read_dir(&dir)? {
        let path = item?.path();
        if path.extension().is_none_or(|ext| ext != "toml") {
            continue;
        }
        let id = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        ensure!(
            valid_profile_id(id),
            "invalid profile ID in {}",
            path.display()
        );
        ensure!(
            ids.insert(id.to_ascii_lowercase()),
            "duplicate profile ID: {id}"
        );
        let mut text = String::new();
        ensure!(
            source::metadata(&path)?.is_file(),
            "not a profile file: {id}"
        );
        source::open(root, &path)?
            .take(65537)
            .read_to_string(&mut text)?;
        ensure!(text.len() <= 65536, "profile {id} exceeds 64 KiB");
        let profile = parse_profile(&text).with_context(|| format!("invalid profile {id}"))?;
        list.insert(id.to_owned(), profile);
    }
    Ok(list)
}

impl Catalog {
    pub fn build(&self, root: &Path, mode: SyncMode) -> Result<Self> {
        let profiles = if mode == SyncMode::Updates {
            self.profiles.clone()
        } else {
            profiles(root)?
        };
        let mut next = Self {
            profiles,
            ..Default::default()
        };
        if mode == SyncMode::Profiles {
            for (id, profile) in &next.profiles {
                if let Some(game) = self.games.get(id) {
                    ensure!(
                        game.matches(profile),
                        "version change for {id} requires installclient and applyworkspace"
                    );
                    next.games.insert(id.clone(), game.clone());
                }
                if let Some(entries) = self.manifests.get(id) {
                    next.manifests.insert(id.clone(), entries.clone());
                    for file in entries.iter() {
                        next.blobs
                            .entry(file.blob.sha256.clone())
                            .or_insert_with(|| file.blob.clone());
                    }
                }
            }
            return Ok(next);
        }
        let updates = root.join("updates");
        let cache = root.join("cache");
        source::directory(&updates)?;
        source::directory(&cache)?;
        if next.profiles.is_empty() {
            return Ok(next);
        }
        let mut scanner = Scanner {
            root,
            cache: &cache,
            previous: self,
            blobs: &mut next.blobs,
            buffer: vec![0; 128 * 1024],
            #[cfg(unix)]
            known: self
                .manifests
                .values()
                .flat_map(|files| files.iter())
                .map(|entry| (entry.stamp, &entry.blob))
                .collect(),
        };
        let mut shared = Vec::new();
        for group in ["assets", "libraries"] {
            scanner.collect(&updates.join(group), group, 0, &mut shared)?;
        }
        for (id, profile) in &next.profiles {
            let mut entries = shared.clone();
            scanner
                .collect(&updates.join(id), "", 0, &mut entries)
                .with_context(|| format!("cannot index {id}"))?;
            entries.sort_unstable_by(|a, b| a.path.cmp(&b.path));
            if let Some(game) = minecraft::load(root, id, profile, &entries)
                .with_context(|| format!("invalid Minecraft installation for {id}"))?
            {
                next.games.insert(id.clone(), Arc::new(game));
            } else {
                ensure!(
                    !self.games.contains_key(id),
                    "missing Minecraft manifest for {id}"
                );
            }
            next.manifests.insert(id.clone(), entries.into());
        }
        Ok(next)
    }
}

struct Scanner<'a> {
    root: &'a Path,
    cache: &'a Path,
    previous: &'a Catalog,
    blobs: &'a mut HashMap<String, Arc<Blob>>,
    buffer: Vec<u8>,
    #[cfg(unix)]
    known: HashMap<Stamp, &'a Arc<Blob>>,
}

impl Scanner<'_> {
    fn collect(
        &mut self,
        dir: &Path,
        prefix: &str,
        depth: usize,
        entries: &mut Vec<Entry>,
    ) -> Result<()> {
        ensure!(depth <= 64, "directory nesting too deep: {}", dir.display());
        if depth == 0
            && fs::symlink_metadata(dir).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            return Ok(());
        }
        source::directory(dir)?;
        let mut names = HashSet::new();
        for item in fs::read_dir(dir)? {
            let item = item?;
            let name = item
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("non-UTF8 path in {}", dir.display()))?;
            if name.starts_with('.') {
                continue;
            }
            ensure!(
                source::valid_name(&name),
                "non-portable file name: {name:?}"
            );
            let key = name.to_lowercase();
            ensure!(
                !prefix.is_empty() || !matches!(key.as_str(), "assets" | "libraries"),
                "put shared {name} in updates/{name}"
            );
            ensure!(
                names.insert(key),
                "duplicate file name: {}",
                item.path().display()
            );
            let rel = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            let path = item.path();
            let meta = source::metadata(&path)?;
            if meta.is_dir() {
                self.collect(&path, &rel, depth + 1, entries)?;
            } else {
                ensure!(meta.is_file(), "not a regular file: {}", path.display());
                let mut file = source::open(self.root, &path)?;
                let stamp = Stamp::read(&file)?;
                let blob = self
                    .snapshot(&mut file, stamp)
                    .with_context(|| format!("cannot snapshot {}", path.display()))?;
                entries.push(Entry {
                    path: rel,
                    blob,
                    #[cfg(unix)]
                    stamp,
                });
            }
        }
        Ok(())
    }

    fn snapshot(&mut self, file: &mut fs::File, stamp: Stamp) -> Result<Arc<Blob>> {
        #[cfg(unix)]
        if let Some(blob) = self.known.get(&stamp)
            && blob
                .file
                .symlink_metadata()
                .is_ok_and(|m| m.is_file() && m.len() == stamp.size)
        {
            self.blobs
                .entry(blob.sha256.clone())
                .or_insert_with(|| Arc::clone(blob));
            return Ok(Arc::clone(blob));
        }

        let mut tmp = NamedTempFile::new_in(self.cache)?;
        let mut hash = Sha256::new();
        let mut size = 0;
        loop {
            let n = file.read(&mut self.buffer)?;
            if n == 0 {
                break;
            }
            size += n as u64;
            ensure!(size <= stamp.size, "file grew during sync");
            hash.update(&self.buffer[..n]);
            tmp.write_all(&self.buffer[..n])?;
        }
        ensure!(
            size == stamp.size && stamp == Stamp::read(file)?,
            "file changed during sync"
        );
        let sha256 = format!("{:x}", hash.finalize());
        let blob = self.blobs.entry(sha256.clone()).or_insert_with(|| {
            if let Some(old) = self.previous.blobs.get(&sha256)
                && old
                    .file
                    .symlink_metadata()
                    .is_ok_and(|m| m.is_file() && m.len() == size)
            {
                return old.clone();
            }
            Arc::new(Blob {
                file: tmp.into_temp_path(),
                sha256,
                size,
            })
        });
        Ok(blob.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace() -> Result<tempfile::TempDir> {
        let dir = tempfile::tempdir()?;
        crate::workspace::init(dir.path())?;
        fs::create_dir(dir.path().join("updates/Survival"))?;
        fs::write(
            dir.path().join("profiles/Survival.toml"),
            r#"[profile]
name = "Survival"
version = "1.21.1"
loader = "vanilla"
[server]
address = "localhost"
port = 25565
[java]
version = 21
min_ram = 1024
max_ram = 4096
"#,
        )?;
        Ok(dir)
    }

    #[test]
    fn excludes_hidden_files_and_directories_from_manifests_and_cache() -> Result<()> {
        let dir = workspace()?;
        let updates = dir.path().join("updates");
        fs::create_dir_all(updates.join("Survival/config/.private"))?;
        fs::create_dir(updates.join("assets"))?;
        fs::write(updates.join("Survival/.env"), "secret")?;
        fs::write(updates.join("Survival/config/.private/key"), "key")?;
        fs::write(updates.join("assets/.staging"), "draft")?;
        fs::write(updates.join("Survival/config/client.toml"), "visible")?;

        let catalog = Catalog::default().build(dir.path(), SyncMode::All)?;
        let files = &catalog.manifests["Survival"];
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "config/client.toml");
        assert_eq!(catalog.blobs.len(), 1);
        Ok(())
    }

    #[test]
    fn deduplicates_content_and_preserves_empty_files() -> Result<()> {
        let dir = workspace()?;
        let files = dir.path().join("updates/Survival");
        fs::write(files.join("a.jar"), b"abc")?;
        fs::write(files.join("b.jar"), b"abc")?;
        fs::write(files.join("zero.bin"), b"")?;

        let catalog = Catalog::default().build(dir.path(), SyncMode::All)?;
        let entries = &catalog.manifests["Survival"];
        assert_eq!(entries.len(), 3);
        assert_eq!(catalog.blobs.len(), 2);
        assert!(Arc::ptr_eq(&entries[0].blob, &entries[1].blob));
        assert_eq!(entries[0].blob.size, 3);
        let empty = &entries[2];
        assert_eq!(empty.path, "zero.bin");
        assert_eq!(empty.blob.size, 0);
        assert_eq!(
            empty.blob.sha256,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(empty.blob.open()?.metadata()?.len(), 0);

        let next = catalog.build(dir.path(), SyncMode::Updates)?;
        for (hash, blob) in &catalog.blobs {
            assert!(Arc::ptr_eq(blob, &next.blobs[hash]));
        }
        Ok(())
    }

    #[test]
    fn rejects_non_portable_path_segments() {
        for name in [
            "",
            ".",
            "..",
            "../file",
            "a/b",
            r"a\b",
            "a:b",
            "name.",
            "name ",
            "a\nb",
            "CoN.txt",
            "LPT1",
            "aux.dat",
            "file?.txt",
        ] {
            assert!(!source::valid_name(name), "{name:?}");
        }
        assert!(source::valid_name("Пак ресурсов 1.21.zip"));
    }

    #[test]
    fn rejects_shared_paths_inside_a_profile() -> Result<()> {
        let dir = workspace()?;
        for name in ["Assets", "libraries"] {
            let path = dir.path().join("updates/Survival").join(name);
            fs::create_dir(&path)?;
            assert!(Catalog::default().build(dir.path(), SyncMode::All).is_err());
            fs::remove_dir(path)?;
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn refuses_unsafe_or_non_utf8_names_during_indexing() -> Result<()> {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let dir = workspace()?;
        let catalog = Catalog::default().build(dir.path(), SyncMode::All)?;
        for name in [OsStr::new(r"mods\bad.jar"), OsStr::from_bytes(b"bad\xff")] {
            let path = dir.path().join("updates/Survival").join(name);
            fs::write(&path, "invalid")?;
            assert!(catalog.build(dir.path(), SyncMode::Updates).is_err());
            fs::remove_file(path)?;
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symbolic_and_hard_links_on_resync() -> Result<()> {
        use std::os::unix::fs::symlink;

        let dir = workspace()?;
        let root = dir.path();
        let keys = root.join("keys");
        let secret = keys.join("private");
        fs::write(&secret, "private")?;
        let catalog = Catalog::default().build(root, SyncMode::All)?;
        let link = root.join("updates/Survival/link");
        for target in [&secret, &keys] {
            symlink(target, &link)?;
            assert!(catalog.build(root, SyncMode::Updates).is_err());
            fs::remove_file(&link)?;
        }
        fs::hard_link(&secret, &link)?;
        assert!(catalog.build(root, SyncMode::Updates).is_err());
        Ok(())
    }
}
