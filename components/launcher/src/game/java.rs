use std::fs::{self, File};
use std::io::{self, BufReader, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use serde_json::json;
use sha2::{Digest, Sha256};
use tempfile::{Builder, NamedTempFile};
use zip::ZipArchive;

use super::{Client, directory, linked};

struct Runtime {
    name: &'static str,
    executable: &'static str,
    size: u64,
    sha256: &'static str,
    unpacked: u64,
    tree_hash: &'static str,
}

#[cfg(windows)]
const JRE: Runtime = Runtime {
    name: "zulu21.54.201-ca-jre21.0.13.1-win_x64",
    executable: "bin/java.exe",
    size: 49_379_113,
    sha256: "888995f738298e22c34c3e4bf72230573360e4b63a19455ec76c0bf59235a972",
    unpacked: 152_229_492,
    tree_hash: "fcc8cc56bf858e38757b30eefd6e87b925809c17e6af9bebc9779dd18d56fb9a",
};

#[cfg(not(windows))]
const JRE: Runtime = Runtime {
    name: "zulu21.54.201-ca-jre21.0.13.1-linux_x64",
    executable: "bin/java",
    size: 52_677_340,
    sha256: "550fc0d5970edc2eec738adc0cc9093cc7d0f9ef2a3e628fd47c5dbf2f39db5f",
    unpacked: 166_516_323,
    tree_hash: "1a7bf52f40afa5258f1281e91b0582bde4c77bb056d3bb2ea23b9bc1ae17ec33",
};

fn progress(client: &Client<'_>, message: &str, current: u64, total: u64) {
    (client.notify)(
        json!({"type":"game","stage":"java","message":message,"current":current,"total":total})
            .to_string(),
    );
}

fn check_archive(
    client: &Client<'_>,
    mut source: impl Read,
    mut destination: impl Write,
    message: &str,
) -> Result<bool> {
    let mut buffer = vec![0; 128 * 1024];
    let mut hash = Sha256::new();
    let mut current = 0;
    let mut last = Instant::now();
    progress(client, message, 0, JRE.size);
    loop {
        let n = source.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        current += n as u64;
        if current > JRE.size {
            return Ok(false);
        }
        hash.update(&buffer[..n]);
        destination.write_all(&buffer[..n])?;
        if last.elapsed() >= Duration::from_millis(100) {
            progress(client, message, current, JRE.size);
            last = Instant::now();
        }
    }
    progress(client, message, current, JRE.size);
    Ok(current == JRE.size && format!("{:x}", hash.finalize()) == JRE.sha256)
}

fn quarantine(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        result => {
            result?;
        }
    }
    let parent = path.parent().context("Нет родительской папки Java")?;
    let old = Builder::new().prefix("quarantine-").tempdir_in(parent)?;
    fs::rename(path, old.path().join(path.file_name().unwrap()))
        .context("Не удалось переместить повреждённую Java в карантин")?;
    let _ = old.keep();
    Ok(())
}

fn archive(root: &Path, client: &Client<'_>) -> Result<File> {
    let path = root.join(format!("{}.zip", JRE.name));
    if let Ok(meta) = fs::symlink_metadata(&path)
        && meta.is_file()
        && !linked(&meta)
        && meta.len() == JRE.size
    {
        let mut file = File::open(&path)?;
        if check_archive(client, &mut file, io::sink(), "Проверка архива Java 21")? {
            file.rewind()?;
            return Ok(file);
        }
    }
    quarantine(&path)?;
    client.status("java", "Подключение к серверу Azul…");
    let url = format!("https://cdn.azul.com/zulu/bin/{}.zip", JRE.name);
    let mut response = client
        .http
        .get(&url)
        .call()
        .context("Не удалось скачать Java 21")?;
    ensure!(response.status() == 200, "Неверный ответ сервера Azul");
    let mut temp = NamedTempFile::new_in(root)?;
    ensure!(
        check_archive(
            client,
            response.body_mut().as_reader(),
            &mut temp,
            "Загрузка Java 21"
        )?,
        "Загруженный архив Java 21 повреждён"
    );
    temp.as_file().sync_all()?;
    temp.rewind()?;
    Ok(temp.persist_noclobber(path)?)
}

fn valid_tree(root: &Path, client: &Client<'_>) -> Result<bool> {
    let meta = fs::symlink_metadata(root)?;
    if linked(&meta) || !meta.is_dir() {
        return Ok(false);
    }
    let mut files = Vec::new();
    let mut pending = vec![root.to_owned()];
    let mut size = 0;
    let mut count = 0;
    while let Some(dir) = pending.pop() {
        for item in fs::read_dir(dir)? {
            count += 1;
            let item = item?;
            let path = item.path();
            let meta = fs::symlink_metadata(&path)?;
            if linked(&meta) || count > 512 || item.file_name().to_string_lossy().contains('\\') {
                return Ok(false);
            }
            if meta.is_dir() {
                pending.push(path);
                continue;
            }
            if !meta.is_file() || meta.len() > JRE.unpacked - size {
                return Ok(false);
            }
            let name = path
                .strip_prefix(root)?
                .to_str()
                .context("Неверное имя файла Java")?
                .replace('\\', "/");
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                let executable = name.starts_with("bin/")
                    || matches!(name.as_str(), "lib/jspawnhelper" | "lib/jexec");
                if meta.nlink() != 1 || executable && meta.mode() & 0o100 == 0 {
                    return Ok(false);
                }
            }
            size += meta.len();
            files.push((name, path, meta.len()));
        }
    }
    if size != JRE.unpacked {
        return Ok(false);
    }
    files.sort_unstable();
    let mut hash = Sha256::new();
    let mut current = 0;
    let message = "Проверка файлов Java 21";
    progress(client, message, 0, size);
    for (name, path, len) in files {
        hash.update(name.as_bytes());
        hash.update([0]);
        hash.update(len.to_le_bytes());
        if io::copy(&mut File::open(path)?.take(len + 1), &mut hash)? != len {
            return Ok(false);
        }
        current += len;
        if len >= 1 << 20 || current == size {
            progress(client, message, current, size);
        }
    }
    Ok(format!("{:x}", hash.finalize()) == JRE.tree_hash)
}

fn license<'a>(name: &'a str, target: &str) -> Result<&'a str> {
    let mut parts = name.split('/');
    let (Some("legal"), Some(module), Some(file), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        anyhow::bail!("Недопустимая ссылка в архиве Java");
    };
    ensure!(
        module != "java.base"
            && (matches!(
                file,
                "LICENSE" | "ADDITIONAL_LICENSE_INFO" | "ASSEMBLY_EXCEPTION"
            ) || name == "legal/jdk.localedata/cldr.md")
            && target == format!("../java.base/{file}"),
        "Недопустимая ссылка в архиве Java"
    );
    Ok(file)
}

fn extract(file: File, root: &Path, client: &Client<'_>) -> Result<()> {
    let mut archive = ZipArchive::new(BufReader::new(file))?;
    let prefix = format!("{}/", JRE.name);
    let mut copies = Vec::new();
    let mut current = 0;
    let message = "Распаковка Java 21";
    progress(client, message, 0, JRE.unpacked);
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let name = entry
            .name()
            .strip_prefix(&prefix)
            .context("Неверная структура архива Java")?;
        if name.is_empty() && entry.is_dir() {
            continue;
        }
        let name = name.strip_suffix('/').unwrap_or(name);
        ensure!(
            name.split('/')
                .all(|part| !matches!(part, "" | "." | "..") && !part.contains(['\\', ':', '\0'])),
            "Неверный путь в архиве Java"
        );
        let path = root.join(name);
        if entry.is_dir() {
            fs::create_dir_all(&path)?;
            continue;
        }
        fs::create_dir_all(path.parent().unwrap())?;
        if entry.is_symlink() {
            let name = name.to_owned();
            let mut target = String::new();
            entry.take(128).read_to_string(&mut target)?;
            let source = root.join("legal/java.base").join(license(&name, &target)?);
            copies.push((source, path));
            continue;
        }
        ensure!(
            entry.size() <= JRE.unpacked - current,
            "Превышен размер Java"
        );
        let mut output = File::create_new(&path)?;
        let size = entry.size();
        let written = io::copy(&mut (&mut entry).take(size + 1), &mut output)?;
        ensure!(written == size, "Повреждён файл Java");
        #[cfg(unix)]
        if entry.unix_mode().unwrap_or_default() & 0o111 != 0 {
            use std::os::unix::fs::PermissionsExt;
            output.set_permissions(fs::Permissions::from_mode(0o755))?;
        }
        current += written;
        if written >= 1 << 20 {
            progress(client, message, current, JRE.unpacked);
        }
    }
    for (source, path) in copies {
        current += fs::copy(source, path)?;
    }
    ensure!(
        current == JRE.unpacked,
        "Неверный размер распакованной Java"
    );
    progress(client, message, current, JRE.unpacked);
    Ok(())
}

pub(super) fn install(base: &Path, client: &Client<'_>) -> Result<PathBuf> {
    let root = base.join("runtimes");
    directory(&root)?;
    let file = archive(&root, client)?;
    let runtime = root.join(JRE.name);
    if !valid_tree(&runtime, client).unwrap_or(false) {
        let staging = Builder::new().prefix(".java-").tempdir_in(&root)?;
        extract(file, staging.path(), client).context("Не удалось распаковать Java 21")?;
        ensure!(
            valid_tree(staging.path(), client)?,
            "Файлы Java 21 не прошли проверку"
        );
        quarantine(&runtime)?;
        fs::rename(staging.path(), &runtime).context("Не удалось установить Java 21")?;
    }
    Ok(runtime.join(JRE.executable))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_only_known_license_copies() {
        assert!(license("legal/java.xml/LICENSE", "../java.base/LICENSE").is_ok());
        assert!(license("legal/jdk.localedata/cldr.md", "../java.base/cldr.md").is_ok());
        assert!(license("legal/java.xml/cldr.md", "../java.base/cldr.md").is_err());
        assert!(license("legal/java.xml/LICENSE", "../../bin/java").is_err());
        assert!(license("bin/java", "../java.base/LICENSE").is_err());
    }

    #[test]
    #[ignore = "requires the local Zulu ZIP in target/neo6"]
    fn cached_install_repairs_corruption_in_cyrillic_directory() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let base = temp.path().join("Мой проект");
        let root = base.join("runtimes");
        fs::create_dir_all(&root)?;
        let name = format!("{}.zip", JRE.name);
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/neo6")
            .join(&name);
        fs::copy(fixture, root.join(&name))?;
        let client = Client {
            http: super::super::agent(),
            origin: String::new(),
            token: String::new(),
            notify: &|event| assert!(!event.contains("Подключение")),
        };
        let java = install(&base, &client)?;
        assert_eq!(java, root.join(JRE.name).join(JRE.executable));
        assert!(java.is_file());
        assert_eq!(install(&base, &client)?, java);
        File::options()
            .write(true)
            .open(&java)?
            .write_all(b"broken")?;
        assert_eq!(install(&base, &client)?, java);
        assert!(valid_tree(&root.join(JRE.name), &client)?);
        assert_eq!(
            fs::read_dir(&root)?
                .filter_map(Result::ok)
                .filter(|e| e.file_name().to_string_lossy().starts_with("quarantine-"))
                .count(),
            1
        );
        Ok(())
    }
}
