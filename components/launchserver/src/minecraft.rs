use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::process::Stdio;

use abstraction_config::{ClientProfile, Loader, parse_profile, valid_profile_id};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use tokio::process::Command;

use crate::catalog::{self, Entry, source};

#[derive(Deserialize)]
pub struct Game {
    minecraft: String,
    neoforge: String,
    pub files: Vec<Download>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Download {
    pub path: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
}

fn matches(profile: &ClientProfile, minecraft: &str, neoforge: &str) -> bool {
    let info = &profile.profile;
    info.loader == Loader::NeoForge
        && info.version == minecraft
        && info.loader_version.as_deref() == Some(neoforge)
}

impl Game {
    pub fn matches(&self, profile: &ClientProfile) -> bool {
        matches(profile, &self.minecraft, &self.neoforge)
    }
}

fn target(
    profiles: &BTreeMap<String, ClientProfile>,
    minecraft: &str,
    neoforge: &str,
    id: Option<String>,
) -> Result<String> {
    if let Some(id) = id {
        ensure!(valid_profile_id(&id), "invalid profile ID");
        if let Some((existing, profile)) =
            profiles.iter().find(|(k, _)| k.eq_ignore_ascii_case(&id))
        {
            ensure!(
                existing == &id && matches(profile, minecraft, neoforge),
                "check the ID and versions in profiles/{existing}.toml before installing"
            );
        }
        return Ok(id);
    }
    let mut matching = profiles
        .iter()
        .filter(|(_, p)| matches(p, minecraft, neoforge));
    if let Some((id, _)) = matching.next() {
        ensure!(
            matching.next().is_none(),
            "multiple profiles match, append the profile ID to installclient"
        );
        return Ok(id.clone());
    }
    ensure!(
        profiles.is_empty(),
        "no matching profile, check versions or append a new profile ID to installclient"
    );
    let id = format!("NeoForge-{}", minecraft.replace('.', "_"));
    ensure!(valid_profile_id(&id), "invalid generated profile ID");
    Ok(id)
}

pub async fn install(
    root: &Path,
    minecraft: String,
    neoforge: Option<String>,
    id: Option<String>,
) -> Result<String> {
    let profiles = catalog::profiles(root)?;
    let neoforge = neoforge
        .or_else(|| profiles.get(id.as_ref()?)?.profile.loader_version.clone())
        .context(
            "specify a pinned loader_version or use installclient neoforge <mc>-<neoforge> <id>",
        )?;
    let id = target(&profiles, &minecraft, &neoforge, id)?;
    let dir = root.join("updates").join(&id);
    let output = dir.join(".minecraft");
    println!("Preparing {id} | Minecraft {minecraft} | NeoForge {neoforge}");
    let status = Command::new("python3")
        .args(["-I", "-c", include_str!("minecraft.py")])
        .arg(&output)
        .arg(&minecraft)
        .arg(&neoforge)
        .arg(std::env::var_os("ABSTRACTION_SOURCE_IP").unwrap_or_default())
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .status()
        .await
        .context("cannot start python3 for Minecraft downloads")?;
    ensure!(status.success(), "download failed for {id} ({status})");
    for folder in ["mods", "config", "resourcepacks"] {
        let path = dir.join(folder);
        if !path.try_exists()? {
            fs::create_dir(&path)?;
        }
        source::directory(&path)?;
    }
    if !profiles.contains_key(&id) {
        let text = format!(
            r#"[profile]
name = "{id}"
version = "{minecraft}"
loader = "neoforge"
loader_version = "{neoforge}"

[server]
address = "localhost"
port = 25565

[java]
version = 21
min_ram = 1024
max_ram = 4096
"#
        );
        parse_profile(&text)?;
        let folder = root.join("profiles");
        let mut file = tempfile::NamedTempFile::new_in(&folder)?;
        file.write_all(text.as_bytes())?;
        file.persist_noclobber(folder.join(format!("{id}.toml")))?;
        println!(
            "Created profiles/{id}.toml. Set server.address and check Java settings before publishing."
        );
    }
    Ok(id)
}

pub fn load(
    root: &Path,
    id: &str,
    profile: &ClientProfile,
    entries: &[Entry],
) -> Result<Option<Game>> {
    let dir = root.join("updates").join(id).join(".minecraft");
    if fs::symlink_metadata(&dir).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
        return Ok(None);
    }
    source::directory(&dir)?;
    let path = dir.join("manifest.json");
    if fs::symlink_metadata(&path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
        return Ok(None);
    }
    let file = source::open(root, &path)?;
    ensure!(
        file.metadata()?.len() <= 32 * 1024 * 1024,
        "manifest too large"
    );
    let mut bytes = Vec::new();
    file.take(32 * 1024 * 1024).read_to_end(&mut bytes)?;
    let game: Game = serde_json::from_slice(&bytes)?;
    ensure!(
        game.matches(profile),
        "versions differ from profile, run installclient again"
    );
    let mut paths: HashSet<_> = entries.iter().map(|e| e.path.to_lowercase()).collect();
    for row in &game.files {
        ensure!(
            row.path.split('/').all(source::valid_name) && paths.insert(row.path.to_lowercase()),
            "invalid or conflicting path: {:?}",
            row.path
        );
        ensure!(
            row.sha256.len() == 64 && row.sha256.bytes().all(|c| c.is_ascii_hexdigit()),
            "invalid SHA-256 for {}",
            row.path
        );
        ensure!(
            valid_url(&row.url),
            "unexpected download URL for {}",
            row.path
        );
    }
    for path in &paths {
        for (i, _) in path.match_indices('/') {
            ensure!(
                !paths.contains(&path[..i]),
                "file conflicts with a directory: {path}"
            );
        }
    }
    let mc = &game.minecraft;
    let neo = &game.neoforge;
    ensure!(
        paths.contains(&format!("versions/{mc}/{mc}.jar"))
            && paths.contains(&format!("versions/{mc}/{mc}.json"))
            && paths.contains(&format!(
                "libraries/net/neoforged/neoforge/{neo}/neoforge-{neo}-installer.jar"
            )),
        "incomplete Minecraft manifest"
    );
    Ok(Some(game))
}

fn valid_url(url: &str) -> bool {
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
    ) && path.split('/').all(source::valid_name)
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/-._+".contains(&b))
}
