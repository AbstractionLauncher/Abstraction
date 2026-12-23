use std::fs::{self, File, Metadata};
use std::io;
use std::path::Path;

use anyhow::{Context, Result, ensure};

pub(crate) fn metadata(path: &Path) -> Result<Metadata> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        !meta.is_symlink(),
        "symbolic links are not allowed: {}",
        path.display()
    );
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(
            meta.file_attributes() & 0x400 == 0,
            "reparse point: {}",
            path.display()
        );
    }
    Ok(meta)
}

pub(crate) fn directory(path: &Path) -> Result<()> {
    ensure!(
        metadata(path)?.is_dir(),
        "expected directory: {}",
        path.display()
    );
    Ok(())
}

pub(crate) fn open(root: &Path, path: &Path) -> Result<File> {
    let file = open_beneath(root, path.strip_prefix(root)?)
        .with_context(|| format!("cannot open {}", path.display()))?;
    let meta = file.metadata()?;
    ensure!(meta.is_file(), "not a regular file: {}", path.display());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            meta.nlink() == 1,
            "hard links are not allowed: {}",
            path.display()
        );
    }
    Ok(file)
}

#[cfg(unix)]
fn open_beneath(root: &Path, path: &Path) -> io::Result<File> {
    use rustix::fs::{Mode, OFlags, openat};
    let mut dir = File::open(root)?;
    let mut parts = path.iter().peekable();
    while let Some(part) = parts.next() {
        let mut flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
        if parts.peek().is_some() {
            flags |= OFlags::DIRECTORY;
        }
        dir = File::from(openat(&dir, part, flags, Mode::empty())?);
    }
    Ok(dir)
}

#[cfg(not(unix))]
fn open_beneath(root: &Path, path: &Path) -> io::Result<File> {
    File::open(root.join(path))
}

pub(crate) fn valid_name(name: &str) -> bool {
    if name.is_empty()
        || name.starts_with('.')
        || name.ends_with(['.', ' '])
        || name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
        || name.contains(char::is_control)
    {
        return false;
    }
    let stem = name
        .split('.')
        .next()
        .unwrap()
        .trim_end()
        .to_ascii_lowercase();
    !matches!(
        stem.as_str(),
        "aux" | "con" | "prn" | "nul" | "conin$" | "conout$"
    ) && !matches!(
        stem.as_bytes(),
        [b'c', b'o', b'm', b'0'..=b'9'] | [b'l', b'p', b't', b'0'..=b'9']
    )
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
pub(super) struct Stamp {
    pub size: u64,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}

impl Stamp {
    pub fn read(file: &File) -> io::Result<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        let meta = file.metadata()?;
        Ok(Self {
            size: meta.len(),
            modified: meta.modified()?,
            #[cfg(unix)]
            identity: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
        })
    }
}
