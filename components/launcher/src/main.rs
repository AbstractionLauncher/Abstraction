#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod bridge;
#[cfg(windows)]
mod desktop;
#[cfg(any(windows, test))]
mod embedded;
mod game;
#[cfg(windows)]
mod webview;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    if let Err(error) = desktop::run() {
        desktop::show_error(&error.to_string());
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}

#[cfg(not(windows))]
fn main() {
    use serde::Deserialize;
    use std::io::{BufRead, Read};
    #[derive(Deserialize)]
    struct Input {
        origin: String,
        request: serde_json::Value,
    }
    let mut line = String::new();
    if std::io::stdin()
        .lock()
        .take(4097)
        .read_line(&mut line)
        .is_ok()
        && line.len() <= 4096
        && let Ok(input) = serde_json::from_str::<Input>(&line)
    {
        game::start(&input.origin, &input.request.to_string(), |event| {
            println!("{event}")
        });
    } else {
        eprintln!("Запустите игру из Abstraction.AppImage");
        std::process::exit(2);
    }
}

#[cfg(all(debug_assertions, any(windows, test)))]
fn preview_url(value: &str) -> Option<String> {
    let port = value
        .strip_prefix("http://127.0.0.1:")?
        .strip_suffix("/app/")?;
    if !port.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    match port.parse::<u16>().ok()? {
        0 => None,
        80 => Some("http://127.0.0.1/app/".to_owned()),
        port => Some(format!("http://127.0.0.1:{port}/app/")),
    }
}

#[cfg(all(test, debug_assertions))]
#[test]
fn preview_allows_only_the_local_app() {
    let url = "http://127.0.0.1:18472/app/";
    assert_eq!(preview_url(url).as_deref(), Some(url));
    assert_eq!(
        preview_url("http://127.0.0.1:80/app/").as_deref(),
        Some("http://127.0.0.1/app/")
    );
    for invalid in [
        "http://127.0.0.1:0/app/",
        "http://127.0.0.1:65536/app/",
        "http://127.0.0.1:+80/app/",
        "http://127.0.0.1:80@example.org/app/",
        "http://127.0.0.1:80/other/app/",
        "http://127.0.0.1:80/app/?url=example.org",
        "http://localhost:80/app/",
        "https://launcher.abstractionlauncher.ru/app/",
    ] {
        assert!(preview_url(invalid).is_none());
    }
}
