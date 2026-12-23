use std::fs;
use std::io::{ErrorKind, Write};
#[cfg(unix)]
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;

use anyhow::{Context, Result};

use crate::catalog::source;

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
    seed_runtime(&root.join("runtime"))?;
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

#[cfg(target_os = "linux")]
pub fn upgrade_stock_runtime(root: &Path) -> Result<()> {
    const STOCK_ALPHA_5: &str = "a1578ca8f3cbcd5ef6a083be7101af750b6e6206b3ecbbf712858fa75d4d3034";
    let dir = root.join("runtime");
    if let Ok(old) = crate::runtime::Runtime::load(&dir)
        && old.revision == STOCK_ALPHA_5
        && fs::read_dir(&dir)?.count() == 7
    {
        let next = tempfile::tempdir_in(root)?;
        seed_runtime(next.path())?;
        crate::builder::exchange(next.path(), &dir)?;
        println!("Updated stock runtime. Run build to publish the new launcher.");
    }
    Ok(())
}

pub(crate) fn seed_runtime(dir: &Path) -> Result<()> {
    source::directory(dir)?;
    if fs::read_dir(dir)?.next().transpose()?.is_some() {
        return Ok(());
    }
    const DEFAULTS: &[(&str, &[u8])] = &[
        (
            "launcher.toml",
            br#"title = "Abstraction"
width = 1120
height = 700
min_width = 900
min_height = 570
resizable = true
"#,
        ),
        ("index.html", include_bytes!("../../launcher/ui/index.html")),
        ("app.js", include_bytes!("../../launcher/ui/app.js")),
        ("app.css", include_bytes!("../../launcher/ui/app.css")),
        (
            "citadel.webp",
            include_bytes!("../../launcher/ui/citadel.webp"),
        ),
        ("mark.svg", include_bytes!("../../launcher/ui/mark.svg")),
        ("icon.png", include_bytes!("../../launcher/ui/icon.png")),
    ];
    for (name, data) in DEFAULTS {
        let path = dir.join(name);
        fs::File::create_new(&path)
            .and_then(|mut file| file.write_all(data))
            .with_context(|| format!("cannot create {}", path.display()))?;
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
    fn seeds_only_empty_runtime_directories() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let runtime = dir.path().join("runtime");
        fs::create_dir(&runtime)?;
        init(dir.path())?;
        let window = crate::runtime::Runtime::load(&runtime)?.window;
        assert_eq!(window.title, "Abstraction");
        assert_eq!((window.width, window.height), (1120, 700));
        assert_eq!((window.min_width, window.min_height), (900, 570));
        assert!(window.resizable);

        fs::write(runtime.join("index.html"), "custom")?;
        fs::remove_file(runtime.join("app.css"))?;
        init(dir.path())?;
        assert_eq!(fs::read_to_string(runtime.join("index.html"))?, "custom");
        assert!(!runtime.join("app.css").exists());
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
