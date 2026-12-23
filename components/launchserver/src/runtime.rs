use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::path::Path;

use anyhow::{Context, Result, ensure};
use axum::body::Bytes;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::catalog::source;

const MAX_FILES: usize = 1024;
const MAX_SIZE: u64 = 64 * 1024 * 1024;
const SETTINGS: &str = "launcher.toml";

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Window {
    pub title: String,
    pub width: u32,
    pub height: u32,
    pub min_width: u32,
    pub min_height: u32,
    pub resizable: bool,
}

impl Window {
    fn parse(data: &[u8]) -> Result<Self> {
        let window: Self = toml::from_str(std::str::from_utf8(data)?)?;
        let title = &window.title;
        ensure!(
            (1..=80).contains(&title.chars().count())
                && title.trim() == title
                && !title.contains(char::is_control)
                && !title.contains(['\\', '%', '\u{2028}', '\u{2029}']),
            "expected a single-line title of 1–80 characters without backslashes or percent signs"
        );
        ensure!(
            (320..=8192).contains(&window.width)
                && (240..=8192).contains(&window.height)
                && (320..=window.width).contains(&window.min_width)
                && (240..=window.height).contains(&window.min_height),
            "expected 320–8192 pixels wide and 240–8192 pixels high, minimums not exceeding initial size"
        );
        Ok(window)
    }
}

pub struct Runtime {
    pub window: Window,
    pub revision: String,
    files: BTreeMap<String, Bytes>,
}

impl Runtime {
    pub fn load(dir: &Path) -> Result<Self> {
        let mut files = BTreeMap::new();
        let mut remaining = MAX_SIZE;
        collect(dir, "", &mut files, &mut remaining)?;
        let index = files
            .get("index.html")
            .context("missing runtime/index.html")?;
        ensure!(
            !std::str::from_utf8(index)
                .context("runtime/index.html must be UTF-8")?
                .trim()
                .is_empty(),
            "runtime/index.html is empty"
        );
        let settings = files
            .get(SETTINGS)
            .context("missing runtime/launcher.toml")?;
        let window = Window::parse(settings).map_err(|error| {
            if error.is::<toml::de::Error>() {
                anyhow::anyhow!(
                    "invalid runtime/launcher.toml (check field names, types and TOML syntax)"
                )
            } else {
                error.context("invalid runtime/launcher.toml")
            }
        })?;
        let mut hash = Sha256::new();
        for (name, data) in &files {
            hash.update((name.len() as u64).to_be_bytes());
            hash.update(name.as_bytes());
            hash.update((data.len() as u64).to_be_bytes());
            hash.update(data);
        }
        Ok(Self {
            window,
            revision: format!("{:x}", hash.finalize()),
            files,
        })
    }

    pub fn save(&self, dir: &Path) -> Result<()> {
        fs::create_dir(dir).with_context(|| format!("cannot create {}", dir.display()))?;
        for (name, data) in &self.files {
            let path = dir.join(name);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::File::create_new(&path)?
                .write_all(data)
                .with_context(|| format!("cannot write {}", path.display()))?;
        }
        Ok(())
    }

    pub fn asset(&self, name: &str) -> Option<(&'static str, Bytes)> {
        let data = self.files.get(name)?;
        Some((mime(name)?, data.clone()))
    }
}

fn collect(
    root: &Path,
    prefix: &str,
    files: &mut BTreeMap<String, Bytes>,
    remaining: &mut u64,
) -> Result<()> {
    ensure!(
        prefix.matches('/').count() < 64,
        "runtime directory nesting too deep"
    );
    let dir = if prefix.is_empty() {
        root.to_owned()
    } else {
        root.join(prefix)
    };
    source::directory(&dir)?;
    let mut names = HashSet::new();
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("non-UTF8 runtime filename"))?;
        ensure!(source::valid_name(&name), "invalid runtime name: {name:?}");
        ensure!(
            names.insert(name.to_lowercase()),
            "duplicate runtime name: {name}"
        );
        let relative = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let path = entry.path();
        let meta = source::metadata(&path)?;
        if meta.is_dir() {
            collect(root, &relative, files, remaining)?;
            continue;
        }
        ensure!(meta.is_file(), "not a regular runtime file: {relative}");
        ensure!(
            relative == SETTINGS || mime(&relative).is_some(),
            "unsupported runtime file: {relative}"
        );
        ensure!(files.len() < MAX_FILES, "runtime exceeds 1024 files");
        let file = source::open(root, &path)?;
        let before = file.metadata()?;
        let size = before.len();
        ensure!(size <= *remaining, "runtime exceeds 64 MiB");
        let mut data = Vec::with_capacity(size as usize);
        (&file).take(size + 1).read_to_end(&mut data)?;
        let after = file.metadata()?;
        ensure!(
            data.len() as u64 == size
                && after.len() == size
                && after.modified()? == before.modified()?,
            "runtime file changed during load: {relative}"
        );
        *remaining -= size;
        files.insert(relative, data.into());
    }
    Ok(())
}

fn mime(name: &str) -> Option<&'static str> {
    let (_, extension) = name.rsplit_once('.')?;
    Some(match extension.to_ascii_lowercase().as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" | "oga" => "audio/ogg",
        "m4a" => "audio/mp4",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "ogv" => "video/ogg",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace() -> Result<tempfile::TempDir> {
        let dir = tempfile::tempdir()?;
        crate::workspace::init(dir.path())?;
        Ok(dir)
    }

    #[test]
    fn snapshot_keeps_exact_bytes_and_tracks_names_content_and_settings() -> Result<()> {
        let dir = workspace()?;
        let root = dir.path().join("runtime");
        let settings = root.join(SETTINGS);
        let config = fs::read_to_string(&settings)?;
        fs::create_dir_all(root.join("themes/red"))?;
        let theme = root.join("themes/red/main.css");
        fs::write(&theme, "body{}")?;
        let original = Runtime::load(&root)?;
        assert_eq!(original.revision.len(), 64);
        assert!(original.asset(SETTINGS).is_none());
        fs::write(&theme, "html{}")?;
        let changed = Runtime::load(&root)?;
        assert_ne!(original.revision, changed.revision);
        fs::rename(&theme, root.join("themes/red/site.css"))?;
        let renamed = Runtime::load(&root)?;
        assert_ne!(changed.revision, renamed.revision);
        fs::write(&settings, format!("{config}\n"))?;
        assert_ne!(renamed.revision, Runtime::load(&root)?.revision);

        let saved = dir.path().join("snapshot");
        original.save(&saved)?;
        assert!(original.save(&saved).is_err());
        assert_eq!(fs::read_to_string(saved.join(SETTINGS))?, config);
        assert_eq!(
            fs::read_to_string(saved.join("themes/red/main.css"))?,
            "body{}"
        );
        assert_eq!(Runtime::load(&saved)?.revision, original.revision);
        Ok(())
    }

    #[test]
    fn validates_required_window_fields_and_desktop_title() -> Result<()> {
        let dir = workspace()?;
        let config = fs::read_to_string(dir.path().join("runtime/launcher.toml"))?;
        for invalid in [
            config.replace("resizable = true", ""),
            config.replace("1120", "8193"),
            config.replace("700", "569"),
            config.replace("900", "319"),
            config.replace("570", "239"),
            config.replace("Abstraction", "  "),
            config.replace("Abstraction", &"Л".repeat(81)),
            config.replace("Abstraction", r"App\nExec=bad"),
            config.replace("Abstraction", r"App\\s"),
            config.replace("Abstraction", "App %f"),
            format!("{config}extra = true"),
        ] {
            assert!(Window::parse(invalid.as_bytes()).is_err());
        }
        let valid = config
            .replace("Abstraction", &"Л".repeat(80))
            .replace("true", "false");
        assert!(!Window::parse(valid.as_bytes())?.resizable);
        Ok(())
    }

    #[test]
    fn rejects_missing_entry_points_and_unsupported_or_hidden_files() -> Result<()> {
        let dir = workspace()?;
        let root = dir.path().join("runtime");
        let index = root.join("index.html");
        let original = fs::read(&index)?;
        for invalid in [b" ".as_slice(), b"\xff"] {
            fs::write(&index, invalid)?;
            assert!(Runtime::load(&root).is_err());
        }
        fs::write(index, original)?;
        for name in ["index.html", SETTINGS] {
            let path = root.join(name);
            let data = fs::read(&path)?;
            fs::remove_file(&path)?;
            assert!(Runtime::load(&root).is_err());
            fs::write(path, data)?;
        }
        for name in ["extra.toml", "image.exe", ".private.js", "unknown"] {
            let path = root.join(name);
            fs::write(&path, "private")?;
            assert!(Runtime::load(&root).is_err());
            fs::remove_file(path)?;
        }
        fs::create_dir(root.join(".private"))?;
        assert!(Runtime::load(&root).is_err());
        Ok(())
    }

    #[test]
    fn enforces_total_byte_and_file_budgets() -> Result<()> {
        let dir = workspace()?;
        let root = dir.path().join("runtime");
        let mut files = BTreeMap::new();
        let mut remaining = 1;
        assert!(collect(&root, "", &mut files, &mut remaining).is_err());
        let mut files = (0..MAX_FILES)
            .map(|id| (format!("{id}.js"), Bytes::new()))
            .collect();
        remaining = MAX_SIZE;
        assert!(collect(&root, "", &mut files, &mut remaining).is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn refuses_linked_runtime_files_and_directories() -> Result<()> {
        use std::os::unix::fs::symlink;

        let dir = workspace()?;
        let root = dir.path().join("runtime");
        let alias = dir.path().join("alias");
        symlink(&root, &alias)?;
        assert!(Runtime::load(&alias).is_err());
        let target = dir.path().join("private");
        fs::write(&target, "private")?;
        let link = root.join("alias.js");
        symlink(&target, &link)?;
        assert!(Runtime::load(&root).is_err());
        fs::remove_file(&link)?;
        fs::hard_link(target, link)?;
        assert!(Runtime::load(&root).is_err());
        Ok(())
    }
}
