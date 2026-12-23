use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context, Result, ensure};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::{process::Command, task::spawn_blocking};

use crate::{catalog::source, runtime::Runtime};

pub const DOWNLOADS: [&str; 3] = ["Abstraction.exe", "Abstraction.AppImage", "SHA256SUMS"];

pub struct Release {
    pub runtime: Runtime,
    directory: Option<PathBuf>,
}

impl Release {
    pub fn load(root: &Path) -> Result<Self> {
        let builds = root.join("builds");
        source::directory(&builds)?;
        let current = builds.join("current");
        if !current.try_exists()? {
            let defaults = tempfile::tempdir()?;
            crate::workspace::seed_runtime(defaults.path())?;
            return Ok(Self {
                runtime: Runtime::load(defaults.path())?,
                directory: None,
            });
        }
        source::directory(&current)?;
        let runtime = Runtime::load(&current.join("runtime"))?;
        ensure!(
            read_revision(&current)? == runtime.revision,
            "invalid published runtime"
        );
        let mut sums = String::new();
        source::open(&current, &current.join("SHA256SUMS"))?
            .take(1024)
            .read_to_string(&mut sums)?;
        ensure!(sums == checksums(&current)?, "invalid launcher checksums");
        Ok(Self {
            runtime,
            directory: Some(current),
        })
    }

    pub fn download(&self, name: &str) -> Option<fs::File> {
        let current = self.directory.as_ref()?;
        if !DOWNLOADS.contains(&name) {
            return None;
        }
        source::open(current.parent()?, &current.join(name)).ok()
    }
}

fn read_revision(current: &Path) -> Result<String> {
    let mut revision = String::new();
    source::open(current, &current.join(".revision"))?
        .take(65)
        .read_to_string(&mut revision)?;
    ensure!(
        revision.len() == 64 && revision.bytes().all(|c| c.is_ascii_hexdigit()),
        "not a managed launcher build"
    );
    Ok(revision)
}

fn checksums(dir: &Path) -> Result<String> {
    let mut result = String::new();
    for name in &DOWNLOADS[..2] {
        let mut file = source::open(dir, &dir.join(name))?;
        let mut hash = Sha256::new();
        let size = io::copy(&mut file, &mut hash)?;
        ensure!(size > 0, "empty launcher: {name}");
        result.push_str(&format!("{:x}  {name}\n", hash.finalize()));
    }
    Ok(result)
}

#[derive(Serialize)]
struct Settings<'a> {
    url: String,
    revision: &'a str,
    #[serde(flatten)]
    window: &'a crate::runtime::Window,
}

struct Package {
    stage: TempDir,
    cache: PathBuf,
    runtime: Runtime,
}

impl Package {
    fn prepare(root: &Path, origin: Option<String>) -> Result<Self> {
        let origin = origin
            .filter(|url| url.starts_with("https://"))
            .context("set network.public_url to the HTTPS origin of LaunchServer and run reload")?;
        let runtime = Runtime::load(&root.join("runtime"))?;
        let origin = origin.strip_suffix(":443").unwrap_or(&origin);
        let settings = serde_json::to_vec(&Settings {
            url: format!("{origin}/app/"),
            revision: &runtime.revision,
            window: &runtime.window,
        })?;
        ensure!(
            settings.len() <= 4096,
            "launcher settings exceed 4096 bytes"
        );
        let builds = root.join("builds");
        source::directory(&builds)?;
        let stage = tempfile::Builder::new()
            .prefix(".building-")
            .tempdir_in(&builds)?;
        let dir = stage.path();
        runtime.save(&dir.join("runtime"))?;
        let app = dir.join("AppDir/resources/app");
        fs::create_dir_all(&app)?;
        fs::write(app.join("settings.json"), settings)?;
        fs::write(
            app.join("main.cjs"),
            include_bytes!("../../launcher/linux/main.cjs"),
        )?;
        fs::write(
            app.join("preload.cjs"),
            include_bytes!("../../launcher/linux/preload.cjs"),
        )?;
        fs::write(
            app.join("package.json"),
            include_bytes!("../../launcher/linux/package.json"),
        )?;
        let icon = runtime
            .asset("icon.png")
            .map(|(_, bytes)| bytes)
            .unwrap_or_else(|| {
                axum::body::Bytes::from_static(include_bytes!("../../launcher/ui/icon.png"))
            });
        fs::write(app.join("icon.png"), icon)?;
        let cache = root.join("cache");
        source::directory(&cache)?;
        let cache = cache.join("builder");
        fs::create_dir_all(&cache)?;
        source::directory(&cache)?;
        Ok(Self {
            stage,
            cache,
            runtime,
        })
    }

    fn publish(self) -> Result<Release> {
        let dir = self.stage.path();
        fs::write(dir.join("SHA256SUMS"), checksums(dir)?)?;
        fs::write(dir.join(".revision"), &self.runtime.revision)?;
        let current = dir
            .parent()
            .context("missing builds directory")?
            .join("current");
        if current.try_exists()? {
            source::directory(&current)?;
            read_revision(&current).context("refusing to overwrite an unmanaged builds/current")?;
            exchange(dir, &current)?;
        } else {
            fs::rename(dir, &current)?;
        }
        Ok(Release {
            runtime: self.runtime,
            directory: Some(current),
        })
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn exchange(stage: &Path, current: &Path) -> Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    renameat_with(CWD, stage, CWD, current, RenameFlags::EXCHANGE)
        .context("cannot atomically replace launcher build")?;
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn exchange(_: &Path, _: &Path) -> Result<()> {
    anyhow::bail!("launcher packaging requires Linux")
}

pub async fn build(root: PathBuf, origin: Option<String>) -> Result<Release> {
    let package = spawn_blocking(move || Package::prepare(&root, origin)).await??;
    ensure!(
        cfg!(target_os = "linux"),
        "launcher packaging requires Linux"
    );
    let status = Command::new("python3")
        .args(["-I", "-c", include_str!("package.py")])
        .arg(&package.cache)
        .current_dir(package.stage.path())
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .status()
        .await
        .context("cannot start python3 for launcher packaging")?;
    ensure!(status.success(), "packaging failed ({status})");
    spawn_blocking(move || package.publish()).await?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prepare(dir: &Path) -> Result<Package> {
        Package::prepare(dir, Some("https://play.example.org:2443".into()))
    }

    fn publish(dir: &Path, content: &[u8]) -> Result<Release> {
        let package = prepare(dir)?;
        for name in &DOWNLOADS[..2] {
            fs::write(package.stage.path().join(name), content)?;
        }
        package.publish()
    }

    #[test]
    fn package_exports_only_window_settings_and_https_address() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path();
        crate::workspace::init(dir)?;
        fs::write(dir.join("LaunchServer.toml"), "private")?;
        assert!(Package::prepare(dir, None).is_err());
        assert!(Package::prepare(dir, Some("http://play.example.org".into())).is_err());
        let package = prepare(dir)?;
        let settings: serde_json::Value = serde_json::from_slice(&fs::read(
            package
                .stage
                .path()
                .join("AppDir/resources/app/settings.json"),
        )?)?;
        assert_eq!(settings["url"], "https://play.example.org:2443/app/");
        assert_eq!(settings["revision"], package.runtime.revision);
        assert_eq!(settings.as_object().unwrap().len(), 8);
        assert!(!settings.to_string().contains("private"));
        assert!(!package.stage.path().join("LaunchServer.toml").exists());
        assert!(package.publish().is_err());
        assert!(!dir.join("builds/current").exists());
        Ok(())
    }

    #[test]
    fn restart_uses_last_successful_publication() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        crate::workspace::init(root)?;
        fs::write(root.join("runtime/index.html"), "first")?;
        let first = publish(root, b"binary")?;
        assert!(first.download("Abstraction.exe").is_some());
        for name in [
            ".revision",
            "runtime/index.html",
            "../LaunchServer.toml",
            "settings.json",
        ] {
            assert!(first.download(name).is_none());
        }
        fs::write(root.join("runtime/index.html"), "draft")?;
        assert!(prepare(root)?.publish().is_err());
        fs::write(root.join("runtime/launcher.toml"), "invalid")?;
        assert!(prepare(root).is_err());
        let restored = Release::load(root)?;
        assert_eq!(restored.runtime.revision, first.runtime.revision);
        assert_eq!(restored.runtime.asset("index.html").unwrap().1, "first");
        fs::write(root.join("builds/current/Abstraction.exe"), "changed")?;
        assert!(Release::load(root).is_err());
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn replacement_preserves_in_flight_download() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        crate::workspace::init(root)?;
        let old = publish(root, b"old")?;
        let mut transfer = old.download("Abstraction.AppImage").unwrap();
        fs::write(root.join("runtime/index.html"), "next")?;
        let new = publish(root, b"new")?;
        let mut data = String::new();
        transfer.read_to_string(&mut data)?;
        assert_eq!(data, "old");
        assert_ne!(old.runtime.revision, new.runtime.revision);
        assert_eq!(
            fs::read(root.join("builds/current/Abstraction.AppImage"))?,
            b"new"
        );
        assert_eq!(fs::read_dir(root.join("builds"))?.count(), 1);
        Ok(())
    }
}
