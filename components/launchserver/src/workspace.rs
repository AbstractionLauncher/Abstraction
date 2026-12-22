use std::fs;
use std::io::{ErrorKind, Write};
#[cfg(unix)]
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;

use anyhow::{Context, Result};

const DIRECTORIES: &[&str] = &[
    "config",
    "keys",
    "modules",
    "launcher-modules",
    "profiles",
    "updates",
    "runtime",
    "builds",
    "cache",
    "logs",
];

pub fn init(root: &Path) -> Result<()> {
    fs::create_dir_all(root).with_context(|| format!("cannot create {}", root.display()))?;
    for &name in DIRECTORIES {
        let path = root.join(name);
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        if name == "keys" {
            builder.mode(0o700);
        }
        builder
            .create(&path)
            .with_context(|| format!("cannot create {}", path.display()))?;
    }
    let sample = root.join("config/Caddyfile.example");
    match fs::File::create_new(&sample) {
        Ok(mut file) => file
            .write_all(include_bytes!("../templates/Caddyfile.example"))
            .with_context(|| format!("cannot write {}", sample.display()))?,
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => {
            return Err(error).with_context(|| format!("cannot create {}", sample.display()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initializes_workspace_without_overwriting_profiles() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("server");
        init(&root)?;
        for name in DIRECTORIES {
            assert!(root.join(name).is_dir(), "{name}");
        }
        let profile = root.join("profiles/Survival.toml");
        let sample = root.join("config/Caddyfile.example");
        assert!(fs::read_to_string(&sample)?.contains("reverse_proxy 127.0.0.1:18472"));
        fs::write(&sample, "keep")?;
        fs::write(&profile, "name = 'Survival'")?;
        init(&root)?;
        assert_eq!(fs::read_to_string(&sample)?, "keep");
        assert_eq!(fs::read_to_string(profile)?, "name = 'Survival'");
        Ok(())
    }

    #[test]
    fn reports_conflicting_file_without_removing_it() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("logs");
        fs::write(&path, "keep")?;
        assert!(init(dir.path()).unwrap_err().to_string().contains("logs"));
        assert_eq!(fs::read_to_string(path)?, "keep");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn keys_are_private_on_creation() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir()?;
        init(dir.path())?;
        let keys = fs::metadata(dir.path().join("keys"))?;
        assert_eq!(keys.permissions().mode() & 0o777, 0o700);
        Ok(())
    }
}
