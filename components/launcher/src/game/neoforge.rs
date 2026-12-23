use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use md5::Md5;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tempfile::{NamedTempFile, TempDir};
use zip::ZipArchive;

use super::Install;

const MC: &str = "1.21.1";
const NEO: &str = "21.1.268";
const VERSION: &str = "neoforge-21.1.268";
const CLIENT: &str = "versions/1.21.1/1.21.1.jar";
const GAME_JSON: &str = "versions/1.21.1/1.21.1.json";
const GAME_HASH: &str = "1f5f480e653e64eef1a7b68641b7c28dbf3b2a7f2884847a9058c21a7919d991";
const INSTALLER: &str = "libraries/net/neoforged/neoforge/21.1.268/neoforge-21.1.268-installer.jar";
const INSTALLER_HASH: &str = "6e9da1f350ab34b303ebdec2d446389bd176632d84b61f7ba52eb5a80086c8ff";
const MAPPINGS: &str = "libraries/net/minecraft/client/1.21.1-20240808.144430/client-1.21.1-20240808.144430-mappings.txt";
const OUTPUTS: [(&str, &str); 4] = [
    (
        "patched.jar",
        "libraries/net/neoforged/neoforge/21.1.268/neoforge-21.1.268-client.jar",
    ),
    (
        "extra.jar",
        "libraries/net/minecraft/client/1.21.1-20240808.144430/client-1.21.1-20240808.144430-extra.jar",
    ),
    (
        "slim.jar",
        "libraries/net/minecraft/client/1.21.1-20240808.144430/client-1.21.1-20240808.144430-slim.jar",
    ),
    (
        "srg.jar",
        "libraries/net/minecraft/client/1.21.1-20240808.144430/client-1.21.1-20240808.144430-srg.jar",
    ),
];
const MAIN: &str = "cpw.mods.bootstraplauncher.BootstrapLauncher";
const SEP: &str = if cfg!(windows) { ";" } else { ":" };
const LOG: &str = "logs/abstraction.log";

fn pinned(path: &Path, expected: &str) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?.take(16 << 20).read_to_end(&mut bytes)?;
    ensure!(
        format!("{:x}", Sha256::digest(&bytes)) == expected,
        "Неизвестная версия файла {}",
        path.display()
    );
    Ok(bytes)
}

fn entry(archive: &mut ZipArchive<io::Cursor<Vec<u8>>>, name: &str) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    archive
        .by_name(name)?
        .take((32 << 20) + 1)
        .read_to_end(&mut data)?;
    ensure!(data.len() <= 32 << 20, "Слишком большой файл {name}");
    Ok(data)
}

fn offline_uuid(username: &str) -> String {
    let mut id = Md5::digest(format!("OfflinePlayer:{username}"));
    id[6] = (id[6] & 15) | 0x30;
    id[8] = (id[8] & 63) | 0x80;
    format!("{id:x}")
}

fn library(item: &Value) -> Result<String> {
    let path = item["downloads"]["artifact"]["path"]
        .as_str()
        .context("Нет пути библиотеки")?;
    ensure!(
        (path.ends_with(".jar") || path.ends_with(".zip"))
            && path.split('/').all(|part| {
                !part.is_empty()
                    && !part.starts_with('.')
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
            }),
        "Неверный путь библиотеки"
    );
    Ok(format!("libraries/{path}"))
}

fn classpath(game: &Value, neo: &Value, os: &str) -> Result<Vec<String>> {
    let mut keys = HashSet::new();
    let mut paths = Vec::new();
    for metadata in [neo, game] {
        for item in metadata["libraries"]
            .as_array()
            .context("Нет списка библиотек")?
        {
            if let Some(rules) = item["rules"].as_array()
                && !rules
                    .iter()
                    .any(|r| r["action"] == "allow" && r["os"]["name"] == os)
            {
                continue;
            }
            let mut parts = item["name"]
                .as_str()
                .context("Нет имени библиотеки")?
                .split(':');
            let group = parts.next().context("Нет группы библиотеки")?;
            let artifact = parts.next().context("Нет имени артефакта")?;
            parts.next().context("Нет версии библиотеки")?;
            let classifier = parts.next().unwrap_or_default();
            if classifier.starts_with("natives-") && classifier != format!("natives-{os}")
                || classifier == "linux-aarch_64"
                || !keys.insert((group, artifact, classifier))
            {
                continue;
            }
            let path = library(item)?;
            ensure!(path.ends_with(".jar"), "Недопустимый формат библиотеки");
            paths.push(path);
        }
    }
    Ok(paths)
}

fn game_args(
    install: &Install<'_>,
    game: &Value,
    neo: &Value,
    natives: &str,
) -> Result<Vec<String>> {
    let mut cp = classpath(game, neo, std::env::consts::OS)?;
    let module_spec = neo["arguments"]["jvm"][4]
        .as_str()
        .context("Нет списка модулей")?;
    let mut modules = Vec::new();
    for item in module_spec.split("${classpath_separator}") {
        let path = item.replace("${library_directory}", "libraries");
        ensure!(cp.contains(&path), "Неизвестный модуль Java");
        modules.push(path);
    }
    cp.push(CLIENT.to_owned());
    for path in &cp {
        ensure!(install.root.join(path).is_file(), "Нет файла {path}");
    }
    cp.retain(|path| !modules.contains(path));
    let mut args = vec![
        format!("-Xms{}M", install.min_ram),
        format!("-Xmx{}M", install.max_ram),
        format!("-Djava.library.path={natives}"),
        format!("-Djna.tmpdir={natives}"),
        format!("-Dorg.lwjgl.system.SharedLibraryExtractPath={natives}"),
        format!("-Dio.netty.native.workdir={natives}"),
        "-Dminecraft.launcher.brand=Abstraction".into(),
        format!("-Dminecraft.launcher.version={}", env!("CARGO_PKG_VERSION")),
        "-Djava.net.preferIPv6Addresses=system".into(),
        format!("-DignoreList=client-extra,{VERSION}.jar,{MC}.jar"),
        "-DlibraryDirectory=libraries".into(),
        "-p".into(),
        modules.join(SEP),
    ];
    if cfg!(windows) {
        args.push("-XX:HeapDumpPath=MojangTricksIntelDriversForPerformance_javaw.exe_minecraft.exe.heapdump".into());
    }
    args.extend(
        [
            "--add-modules",
            "ALL-MODULE-PATH",
            "--add-opens",
            "java.base/java.util.jar=cpw.mods.securejarhandler",
            "--add-opens",
            "java.base/java.lang.invoke=cpw.mods.securejarhandler",
            "--add-exports",
            "java.base/sun.security.util=cpw.mods.securejarhandler",
            "--add-exports",
            "jdk.naming.dns/com.sun.jndi.dns=java.naming",
            "-cp",
            &cp.join(SEP),
            MAIN,
            "--username",
            install.username,
            "--version",
            VERSION,
            "--gameDir",
            ".",
            "--assetsDir",
            "assets",
            "--assetIndex",
            game["assetIndex"]["id"]
                .as_str()
                .context("Нет индекса ресурсов")?,
            "--uuid",
            &offline_uuid(install.username),
            "--accessToken",
            "0",
            "--clientId",
            "0",
            "--xuid",
            "0",
            "--userType",
            "legacy",
            "--versionType",
            "release",
            "--fml.neoForgeVersion",
            NEO,
            "--fml.fmlVersion",
            "4.0.45",
            "--fml.mcVersion",
            MC,
            "--fml.neoFormVersion",
            "20240808.144430",
            "--launchTarget",
            "forgeclient",
        ]
        .map(String::from),
    );
    Ok(args)
}

fn argfile(mut file: impl Write, args: &[String]) -> Result<()> {
    for arg in args {
        ensure!(
            arg.is_ascii() && !arg.contains(char::is_control),
            "Неверный аргумент Java"
        );
        writeln!(
            file,
            "\"{}\"",
            arg.replace('\\', "\\\\").replace('"', "\\\"")
        )?;
    }
    Ok(())
}

struct Session<'a> {
    install: &'a Install<'a>,
    log: File,
    temp: TempDir,
    work: String,
    progress: &'a dyn Fn(&str),
}

impl Session<'_> {
    fn prepare(&self, profile: &Value, patch: &[u8]) -> Result<()> {
        let root = self.install.root;
        let cache = root.join(".abstraction/neoforge-21.1.268.sha256");
        if fs::symlink_metadata(&cache).is_ok_and(|m| m.is_file() && m.len() == 64)
            && let Ok(saved) = fs::read_to_string(&cache)
            && fingerprint(root).is_ok_and(|actual| actual == saved)
        {
            return Ok(());
        }
        let mut libraries = HashMap::new();
        for item in profile["libraries"]
            .as_array()
            .context("Нет библиотек установщика")?
        {
            if item["downloads"]["artifact"]["url"]
                .as_str()
                .is_some_and(|url| !url.is_empty())
            {
                let name = item["name"].as_str().context("Нет имени библиотеки")?;
                libraries.insert(name, library(item)?);
            }
        }
        fs::write(self.temp.path().join("client.lzma"), patch)?;
        let mut count = 0;
        for tool in profile["processors"]
            .as_array()
            .context("Нет обработчиков NeoForge")?
        {
            if tool["sides"]
                .as_array()
                .is_some_and(|sides| !sides.iter().any(|side| side == "client"))
                || tool["args"][1] == "DOWNLOAD_MOJMAPS"
            {
                continue;
            }
            let jar = tool["jar"].as_str().context("Нет обработчика")?;
            let (main, title) = match jar {
                "net.neoforged.installertools:installertools:2.1.2" => (
                    "net.neoforged.installertools.ConsoleTool",
                    "Подготовка имён классов Minecraft",
                ),
                "net.neoforged.installertools:jarsplitter:2.1.2" => (
                    "net.neoforged.jarsplitter.ConsoleTool",
                    "Разделение файлов Minecraft",
                ),
                "net.neoforged:AutoRenamingTool:2.0.3:all" => {
                    ("net.neoforged.art.Main", "Преобразование классов Minecraft")
                }
                "net.neoforged.installertools:binarypatcher:2.1.2:fatjar" => (
                    "net.neoforged.binarypatcher.ConsoleTool",
                    "Применение патчей NeoForge",
                ),
                _ => bail!("Неизвестный обработчик NeoForge"),
            };
            let mut cp = Vec::new();
            for name in tool["classpath"]
                .as_array()
                .context("Нет classpath обработчика")?
            {
                let path = libraries
                    .get(name.as_str().context("Неверное имя библиотеки")?)
                    .context("Неизвестная библиотека обработчика")?;
                ensure!(
                    path.ends_with(".jar") && root.join(path).is_file(),
                    "Нет файла {path}"
                );
                cp.push(path.as_str());
            }
            ensure!(
                tool["classpath"][0] == jar,
                "Неверная точка входа обработчика"
            );
            let mut args = vec![
                "-Xmx1G".into(),
                "-XX:ActiveProcessorCount=2".into(),
                "-Djava.awt.headless=true".into(),
                "-cp".into(),
                cp.join(SEP),
                main.into(),
            ];
            for value in tool["args"]
                .as_array()
                .context("Нет параметров обработчика")?
            {
                let arg = value.as_str().context("Неверный параметр")?;
                let local = |name| format!("{}/{name}", self.work);
                args.push(match arg {
                    "{MINECRAFT_JAR}" => CLIENT.into(),
                    "{MOJMAPS}" => MAPPINGS.into(),
                    "{MAPPINGS}" => local("mappings.txt"),
                    "{MERGED_MAPPINGS}" => local("merged.txt"),
                    "{MC_SLIM}" => local("slim.jar"),
                    "{MC_EXTRA}" => local("extra.jar"),
                    "{MC_SRG}" => local("srg.jar"),
                    "{BINPATCH}" => local("client.lzma"),
                    "{PATCHED}" => local("patched.jar"),
                    "[net.neoforged:neoform:1.21.1-20240808.144430@zip]" => libraries
                        .get(&arg[1..arg.len() - 1])
                        .context("Нет NeoForm")?
                        .clone(),
                    "--task" | "MCP_DATA" | "MERGE_MAPPING" | "--input" | "--output" | "--key"
                    | "mappings" | "--left" | "--right" | "--classes" | "--fields"
                    | "--methods" | "--reverse-right" | "--slim" | "--extra" | "--srg"
                    | "--names" | "--ann-fix" | "--ids-fix" | "--src-fix" | "--record-fix"
                    | "--clean" | "--apply" => arg.into(),
                    _ => bail!("Неизвестный параметр NeoForge"),
                });
            }
            (self.progress)(title);
            self.java(&args, false)
                .with_context(|| format!("{title}. См. {LOG}"))?;
            count += 1;
        }
        ensure!(count == 5, "Неполный набор обработчиков NeoForge");
        for (name, _) in OUTPUTS {
            let archive = ZipArchive::new(File::open(self.temp.path().join(name))?)?;
            ensure!(!archive.is_empty(), "Пустой архив {name}");
        }
        for (name, destination) in OUTPUTS {
            fs::rename(self.temp.path().join(name), root.join(destination))?;
        }
        let mut stamp = NamedTempFile::new_in(self.temp.path())?;
        stamp.write_all(fingerprint(root)?.as_bytes())?;
        stamp.persist(cache)?;
        Ok(())
    }

    fn java(&self, args: &[String], game: bool) -> Result<()> {
        let mut file = NamedTempFile::new_in(self.temp.path())?;
        writeln!(file, "-Dstdout.encoding=UTF-8\n-Dstderr.encoding=UTF-8")?;
        argfile(&mut file, args)?;
        let name = file.path().strip_prefix(self.install.root)?;
        let mut cmd = Command::new(self.install.java);
        cmd.current_dir(self.install.root)
            .arg(format!("@{}", name.display()))
            .stdin(Stdio::null())
            .stdout(self.log.try_clone()?)
            .stderr(self.log.try_clone()?)
            .env_remove("CLASSPATH")
            .env_remove("JDK_JAVA_OPTIONS")
            .env_remove("JAVA_TOOL_OPTIONS")
            .env_remove("_JAVA_OPTIONS");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        let mut child = cmd.spawn().context("Не удалось запустить Java")?;
        let status = if game {
            (self.progress)("running");
            child.wait()?
        } else {
            let start = Instant::now();
            loop {
                if let Some(status) = child.try_wait()? {
                    break status;
                }
                if start.elapsed() > Duration::from_secs(300) {
                    let _ = child.kill();
                    let _ = child.wait();
                    bail!("Истекло время подготовки NeoForge. Подробности в {LOG}");
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        };
        ensure!(
            status.success(),
            "Java завершилась с ошибкой ({status}). Подробности в {LOG}"
        );
        Ok(())
    }
}

fn fingerprint(root: &Path) -> Result<String> {
    let mut hash = Sha256::new();
    hash.update(INSTALLER_HASH);
    hash.update(GAME_HASH);
    for path in [CLIENT, MAPPINGS]
        .into_iter()
        .chain(OUTPUTS.map(|(_, path)| path))
    {
        let path = root.join(path);
        ensure!(
            fs::symlink_metadata(&path)?.is_file(),
            "Неверный файл кэша NeoForge"
        );
        let mut file = File::open(path)?;
        hash.update(file.metadata()?.len().to_be_bytes());
        io::copy(&mut file, &mut hash)?;
    }
    Ok(format!("{:x}", hash.finalize()))
}

pub fn run(install: &Install<'_>, progress: &dyn Fn(&str)) -> Result<()> {
    ensure!(
        install.minecraft == MC && install.neoforge == NEO,
        "Поддерживается Minecraft {MC} с NeoForge {NEO}"
    );
    ensure!(
        cfg!(all(
            any(windows, target_os = "linux"),
            target_arch = "x86_64"
        )),
        "Требуется Windows или Linux x64"
    );
    ensure!(
        install.java.is_absolute() && install.java.is_file(),
        "Не найден исполняемый файл Java"
    );
    ensure!(
        install.min_ram > 0 && install.min_ram <= install.max_ram,
        "Неверные параметры памяти"
    );
    ensure!(
        (1..=16).contains(&install.username.len())
            && install
                .username
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_'),
        "Неверное имя игрока"
    );
    progress("Подготовка NeoForge");
    let root = install.root;
    let game: Value = serde_json::from_slice(&pinned(&root.join(GAME_JSON), GAME_HASH)?)?;
    let data = pinned(&root.join(INSTALLER), INSTALLER_HASH)?;
    let mut installer = ZipArchive::new(io::Cursor::new(data))?;
    let neo: Value = serde_json::from_slice(&entry(&mut installer, "version.json")?)?;
    let profile: Value = serde_json::from_slice(&entry(&mut installer, "install_profile.json")?)?;
    ensure!(
        game["id"] == MC
            && neo["id"] == VERSION
            && neo["inheritsFrom"] == MC
            && neo["mainClass"] == MAIN
            && profile["minecraft"] == MC
            && profile["version"] == VERSION,
        "Версии Minecraft и NeoForge не совпадают"
    );
    let temp = tempfile::Builder::new()
        .prefix("neo-")
        .tempdir_in(root.join(".abstraction"))?;
    let work = temp
        .path()
        .strip_prefix(root)?
        .to_string_lossy()
        .replace('\\', "/");
    let log = NamedTempFile::new_in(root.join("logs"))?.persist(root.join(LOG))?;
    let session = Session {
        install,
        log,
        temp,
        work,
        progress,
    };
    fs::create_dir(session.temp.path().join("natives"))?;
    let args = game_args(install, &game, &neo, &format!("{}/natives", session.work))?;
    session.prepare(&profile, &entry(&mut installer, "data/client.lzma")?)?;
    drop(installer);
    progress("Запуск Minecraft");
    session.java(&args, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn local_profile_uses_java_name_based_uuid() {
        assert_eq!(offline_uuid("Steve"), "5627dd98e6be3c21b8a8e92344183641");
    }

    #[test]
    fn keeps_neo_overrides_and_only_native_libraries_for_x64_host() -> Result<()> {
        let jar = |name, path| json!({"name":name,"downloads":{"artifact":{"path":path}}});
        let neo = json!({"libraries":[jar("g:lib:2","lib-2.jar")]});
        let mut windows = jar("g:lib:2:natives-windows", "win.jar");
        windows["rules"] = json!([{"action":"allow","os":{"name":"windows"}}]);
        let game = json!({"libraries":[
            jar("g:lib:1","lib-1.jar"),windows,
            jar("g:lib:2:natives-windows-arm64","arm.jar"),
            jar("g:lib:2:natives-windows-x86","x86.jar"),
            jar("g:lib:2:natives-linux","linux.jar")
        ]});
        assert_eq!(
            classpath(&game, &neo, "windows")?,
            ["libraries/lib-2.jar", "libraries/win.jar"]
        );
        assert_eq!(
            classpath(&game, &neo, "linux")?,
            ["libraries/lib-2.jar", "libraries/linux.jar"]
        );
        for invalid in [
            "../bad.jar",
            "name.jar;evil.jar",
            "/file.jar",
            "file:bad.jar",
            "file\\bad.jar",
            "file.exe",
        ] {
            assert!(library(&jar("name", invalid)).is_err());
        }
        Ok(())
    }

    #[test]
    fn java_argfile_preserves_spaces_quotes_backslashes_and_long_classpaths() -> Result<()> {
        let mut bytes = Vec::new();
        let long = "libraries/lib.jar;".repeat(2200);
        argfile(
            &mut bytes,
            &[r#"C:\Game Dir\"quoted""#.into(), long.clone()],
        )?;
        assert_eq!(
            String::from_utf8(bytes)?,
            format!("\"C:\\\\Game Dir\\\\\\\"quoted\\\"\"\n\"{long}\"\n")
        );
        assert!(argfile(Vec::new(), &["invalid\noption".into()]).is_err());
        Ok(())
    }

    #[test]
    fn cache_tracks_client_mappings_and_all_generated_jars() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let paths = [CLIENT, MAPPINGS]
            .into_iter()
            .chain(OUTPUTS.map(|(_, path)| path));
        for path in paths.clone() {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(path, "first")?;
        }
        let stamp = fingerprint(root)?;
        for path in paths {
            fs::write(root.join(path), "other")?;
            assert_ne!(stamp, fingerprint(root)?);
            fs::write(root.join(path), "first")?;
        }
        assert_eq!(stamp, fingerprint(root)?);
        Ok(())
    }
}
