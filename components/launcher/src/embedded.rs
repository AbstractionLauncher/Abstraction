use std::io::{self, Read, Seek, SeekFrom};

use serde::Deserialize;

const MAGIC: &[u8; 16] = b"ABSTRACTION-CFG1";
const MAX_JSON: usize = 4096;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub url: String,
    pub title: String,
    pub width: i32,
    pub height: i32,
    pub min_width: i32,
    pub min_height: i32,
    pub resizable: bool,
    revision: String,
}

#[cfg(windows)]
pub fn load() -> Result<Config, Box<dyn std::error::Error>> {
    #[cfg(debug_assertions)]
    if let Some(value) = std::env::var_os("ABSTRACTION_PREVIEW_URL") {
        let url = value
            .to_str()
            .and_then(crate::preview_url)
            .ok_or("ABSTRACTION_PREVIEW_URL должен иметь вид http://127.0.0.1:порт/app/")?;
        return Ok(Config {
            url,
            title: "Abstraction".into(),
            width: 1120,
            height: 700,
            min_width: 900,
            min_height: 570,
            resizable: true,
            revision: String::new(),
        });
    }
    let exe = std::fs::File::open(std::env::current_exe()?)?;
    read_config(exe).map_err(|_| {
        "Конфигурация лаунчера отсутствует или повреждена. Скачайте сборку с сервера проекта."
            .into()
    })
}

fn read_config(mut exe: impl Read + Seek) -> io::Result<Config> {
    let invalid = || io::Error::from(io::ErrorKind::InvalidData);
    let mut length = [0; 4];
    let mut magic = [0; MAGIC.len()];
    let footer = exe.seek(SeekFrom::End(-((length.len() + magic.len()) as i64)))?;
    exe.read_exact(&mut length)?;
    exe.read_exact(&mut magic)?;
    let length = u32::from_le_bytes(length) as usize;
    if &magic != MAGIC || !(1..=MAX_JSON).contains(&length) || length as u64 >= footer {
        return Err(invalid());
    }
    exe.seek(SeekFrom::Start(footer - length as u64))?;
    let mut json = vec![0; length];
    exe.read_exact(&mut json)?;
    if json.iter().find(|c| !c.is_ascii_whitespace()) != Some(&b'{') {
        return Err(invalid());
    }
    let mut config: Config = serde_json::from_slice(&json).map_err(|_| invalid())?;
    config.url = app_url(&config.url).ok_or_else(invalid)?;
    if config.title.trim().is_empty()
        || config.title.contains(char::is_control)
        || !(320..=8192).contains(&config.width)
        || !(240..=8192).contains(&config.height)
        || !(320..=config.width).contains(&config.min_width)
        || !(240..=config.height).contains(&config.min_height)
        || config.revision.len() != 64
        || !config.revision.bytes().all(|c| c.is_ascii_hexdigit())
    {
        return Err(invalid());
    }
    Ok(config)
}

fn app_url(value: &str) -> Option<String> {
    let origin = value.strip_suffix("/app/")?;
    if origin.strip_prefix("https://")?.contains('/') {
        return None;
    }
    let origin = abstraction_config::normalize_origin(origin)?;
    let origin = origin.strip_suffix(":443").unwrap_or(&origin);
    Some(format!("{origin}/app/"))
}

pub fn allows_navigation(base: &str, target: &str) -> bool {
    let Some(relative) = target.strip_prefix(base) else {
        return false;
    };
    let path = relative
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    !path.starts_with('/')
        && !path.contains('\\')
        && !path.contains("%2f")
        && !path.contains("%5c")
        && !path
            .replace("%2e", ".")
            .split('/')
            .any(|part| matches!(part, "." | ".."))
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use serde_json::{Value, json};

    use super::*;

    fn config() -> Value {
        json!({
            "url": "https://Play.Example.org:443/app/",
            "title": "Проект NovaAera",
            "width": 1180,
            "height": 760,
            "min_width": 840,
            "min_height": 580,
            "resizable": false,
            "revision": "ab".repeat(32),
        })
    }

    fn image(json: &[u8]) -> Vec<u8> {
        let mut bytes = b"MZ".to_vec();
        bytes.extend_from_slice(json);
        bytes.extend_from_slice(&(json.len() as u32).to_le_bytes());
        bytes.extend_from_slice(b"ABSTRACTION-CFG1");
        bytes
    }

    #[test]
    fn reads_window_settings_from_the_very_end() {
        let mut json = config().to_string().into_bytes();
        json.resize(4096, b' ');
        let config = read_config(Cursor::new(image(&json))).unwrap();
        assert_eq!(config.url, "https://play.example.org/app/");
        assert_eq!(config.title, "Проект NovaAera");
        assert_eq!((config.width, config.height), (1180, 760));
        assert_eq!((config.min_width, config.min_height), (840, 580));
        assert!(!config.resizable);
        json.push(b' ');
        assert!(read_config(Cursor::new(image(&json))).is_err());
    }

    #[test]
    fn rejects_missing_or_malformed_trailers() {
        let bytes = image(config().to_string().as_bytes());
        let length = bytes.len() - 20;
        for size in [0, 2, length, length + 4, bytes.len() - 1] {
            assert!(read_config(Cursor::new(&bytes[..size])).is_err());
        }
        for invalid in [0, length as u32 + 1, u32::MAX] {
            let mut damaged = bytes.clone();
            damaged[length..length + 4].copy_from_slice(&invalid.to_le_bytes());
            assert!(read_config(Cursor::new(damaged)).is_err());
        }
        let mut damaged = bytes;
        *damaged.last_mut().unwrap() = b'2';
        assert!(read_config(Cursor::new(damaged)).is_err());
        for invalid in [b"{}".as_slice(), b"{", b"[1]", b"\xff"] {
            assert!(read_config(Cursor::new(image(invalid))).is_err());
        }
    }

    #[test]
    fn rejects_invalid_window_settings() {
        for (key, value) in [
            ("width", json!(8193)),
            ("height", json!(8193)),
            ("min_width", json!(319)),
            ("min_height", json!(239)),
            ("min_width", json!(1181)),
            ("min_height", json!(761)),
            ("resizable", json!(1)),
            ("title", json!("  ")),
            ("title", json!("A\0B")),
            ("revision", json!("ab")),
            ("revision", json!("g".repeat(64))),
            ("url", json!("http://127.0.0.1:8080/app/")),
            ("unexpected", json!(true)),
        ] {
            let mut invalid = config();
            invalid[key] = value;
            let bytes = image(invalid.to_string().as_bytes());
            assert!(read_config(Cursor::new(bytes)).is_err(), "{invalid}");
        }
    }

    #[test]
    fn pins_navigation_to_the_configured_https_app() {
        for url in [
            "https://play.example.org/app/",
            "https://192.0.2.1:8443/app/",
            "https://[2001:db8::1]/app/",
        ] {
            assert_eq!(app_url(url).as_deref(), Some(url));
            assert!(allows_navigation(url, url));
            assert!(allows_navigation(url, &format!("{url}news/item?x=1#title")));
        }
        let base = "https://play.example.org/app/";
        for invalid in [
            "http://play.example.org/app/",
            "https://admin:secret@play.example.org/app/",
            "https://play.example.org@evil.example/app/",
            "https://play.example.org:0/app/",
            "https://play.example.org:65536/app/",
            "https://play.example.org//app/",
            "https://play.example.org/path/app/",
            "https://play.example.org/application/",
            "https://play.example.org/app",
            "https://play.example.org/app/../",
            "https://play.example.org/app/%2e./",
            "https://play.example.org/app/%2fhost",
            "https://play.example.org/app/\\host",
            "https://127.1/app/",
            "https://0.0.0.0/app/",
        ] {
            assert!(app_url(invalid).is_none(), "{invalid}");
            assert!(!allows_navigation(base, invalid), "{invalid}");
        }
        for outside in [
            "https://play.example.org.invalid/app/",
            "https://play.example.org:444/app/",
            "https://play.example.org/other/",
        ] {
            assert!(!allows_navigation(base, outside));
        }
        for invalid in ["?query=1", "#fragment", "nested"] {
            assert!(app_url(&format!("{base}{invalid}")).is_none());
        }
    }
}
