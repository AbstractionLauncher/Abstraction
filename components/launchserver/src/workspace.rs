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
    const STOCK_ALPHA_6: &str = "b917ea707621fd3f2e94585d7eb1b9e4918f9e26f711ca1371d4ed86a25d62e6";
    let dir = root.join("runtime");
    if is_stock_runtime(&dir, &[STOCK_ALPHA_5, STOCK_ALPHA_6])? {
        let next = tempfile::tempdir_in(root)?;
        seed_runtime(next.path())?;
        crate::builder::exchange(next.path(), &dir)?;
        println!("Updated stock runtime. Run build to publish the new launcher.");
    }
    Ok(())
}

#[cfg(any(target_os = "linux", test))]
fn is_stock_runtime(dir: &Path, revisions: &[&str]) -> Result<bool> {
    let Ok(runtime) = crate::runtime::Runtime::load(dir) else {
        return Ok(false);
    };
    Ok(revisions.contains(&runtime.revision.as_str()) && fs::read_dir(dir)?.count() == 7)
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
        (
            "private/library.js",
            include_bytes!("../../launcher/ui/private/library.js"),
        ),
        (
            "private/library.html",
            include_bytes!("../../launcher/ui/private/library.html"),
        ),
        (
            "private/library.css",
            include_bytes!("../../launcher/ui/private/library.css"),
        ),
    ];
    let private = dir.join("private");
    fs::create_dir(&private).with_context(|| format!("cannot create {}", private.display()))?;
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
        for name in ["library.js", "library.html", "library.css"] {
            assert!(runtime.join("private").join(name).is_file(), "{name}");
        }

        fs::write(runtime.join("index.html"), "custom")?;
        fs::remove_file(runtime.join("app.css"))?;
        fs::remove_dir_all(runtime.join("private"))?;
        init(dir.path())?;
        assert_eq!(fs::read_to_string(runtime.join("index.html"))?, "custom");
        assert!(!runtime.join("app.css").exists());
        assert!(!runtime.join("private").exists());
        Ok(())
    }

    #[test]
    fn stock_upgrade_rejects_custom_files_and_empty_directories() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let runtime = dir.path();
        seed_runtime(runtime)?;
        fs::remove_dir_all(runtime.join("private"))?;
        let revision = crate::runtime::Runtime::load(runtime)?.revision;
        let revisions = ["other", revision.as_str()];
        assert!(is_stock_runtime(runtime, &revisions)?);

        let custom = runtime.join("custom");
        fs::create_dir(&custom)?;
        assert!(!is_stock_runtime(runtime, &revisions)?);
        fs::remove_dir(custom)?;
        fs::write(runtime.join("index.html"), "custom")?;
        assert!(!is_stock_runtime(runtime, &revisions)?);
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
