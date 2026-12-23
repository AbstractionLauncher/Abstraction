use std::{
    cell::RefCell,
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
};

use serde::Deserialize;
use webview2_com::{
    Microsoft::Web::WebView2::Win32::ICoreWebView2, WebMessageReceivedEventHandler, take_pwstr,
};
use windows::{
    Win32::{
        Foundation::{E_POINTER, HWND, LPARAM, WPARAM},
        UI::WindowsAndMessaging::{PostMessageW, WM_APP},
    },
    core::{HSTRING, PWSTR, Result},
};

pub const GAME_EVENT: u32 = WM_APP + 1;
const READY: &str = r#"{"type":"ready","version":1}"#;
const FAILED: &str =
    r#"{"type":"game","stage":"error","message":"Не удалось запустить игровой процесс."}"#;
const BUSY: &str =
    r#"{"type":"game","stage":"error","message":"Игра уже запущена или запускается."}"#;
const INVALID: &str =
    r#"{"type":"game","stage":"error","message":"Некорректные параметры запуска."}"#;

struct Job {
    base: String,
    events: Receiver<String>,
}

thread_local! {
    static ACTIVE: RefCell<Option<Job>> = const { RefCell::new(None) };
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
enum Request {
    Probe {},
    Play {
        profile: String,
        token: String,
        memory: u32,
    },
}

fn request(payload: &str) -> Option<Request> {
    if payload.len() > 2048 {
        return None;
    }
    let request: Request = serde_json::from_str(payload).ok()?;
    if let Request::Play {
        profile,
        token,
        memory,
    } = &request
        && (!abstraction_config::valid_profile_id(profile)
            || token.len() != 64
            || !token.bytes().all(|c| c.is_ascii_hexdigit())
            || *memory == 0)
    {
        return None;
    }
    Some(request)
}

fn trusted(base: &str, url: &str) -> bool {
    base.starts_with("https://")
        && crate::embedded::allows_navigation(base, url)
        && !url
            .split(['?', '#'])
            .next()
            .unwrap_or_default()
            .contains("%25")
}

fn current(view: &ICoreWebView2, base: &str) -> Result<bool> {
    let mut source = PWSTR::null();
    unsafe { view.Source(&mut source)? };
    Ok(trusted(base, &take_pwstr(source)))
}

pub fn install(hwnd: HWND, view: &ICoreWebView2, base: &str) -> Result<()> {
    let Some(origin) = base
        .strip_suffix("/app/")
        .filter(|s| s.starts_with("https://"))
    else {
        return Ok(());
    };
    let origin = origin.to_owned();
    let base = base.to_owned();
    let handler = WebMessageReceivedEventHandler::create(Box::new(move |view, args| unsafe {
        let view = view.ok_or(E_POINTER)?;
        let args = args.ok_or(E_POINTER)?;
        let mut source = PWSTR::null();
        args.Source(&mut source)?;
        if !trusted(&base, &take_pwstr(source)) || !current(&view, &base)? {
            return Ok(());
        }
        let mut json = PWSTR::null();
        args.WebMessageAsJson(&mut json)?;
        let payload = take_pwstr(json);
        let reply = match request(&payload) {
            Some(Request::Probe {}) => READY,
            Some(Request::Play { .. }) => {
                if ACTIVE.with_borrow(Option::is_some) {
                    BUSY
                } else if launch(hwnd, &base, origin.clone(), payload).is_err() {
                    FAILED
                } else {
                    return Ok(());
                }
            }
            None => INVALID,
        };
        view.PostWebMessageAsJson(&HSTRING::from(reply))
    }));
    unsafe { view.add_WebMessageReceived(&handler, &mut 0) }
}

fn launch(hwnd: HWND, base: &str, origin: String, payload: String) -> std::io::Result<()> {
    let (tx, events) = mpsc::sync_channel(64);
    let handle = hwnd.0 as usize;
    thread::Builder::new().name("game".into()).spawn(move || {
        let notify = || unsafe {
            let _ = PostMessageW(Some(HWND(handle as _)), GAME_EVENT, WPARAM(0), LPARAM(0));
        };
        let emit = |event| {
            if tx.send(event).is_ok() {
                notify();
            }
        };
        if std::panic::catch_unwind(|| crate::game::start(&origin, &payload, emit)).is_err() {
            emit(FAILED.to_owned());
        }
        drop(tx);
        notify();
    })?;
    ACTIVE.set(Some(Job {
        base: base.to_owned(),
        events,
    }));
    Ok(())
}

pub fn deliver(view: &ICoreWebView2) -> Result<()> {
    let next = ACTIVE.with_borrow_mut(|active| {
        let job = active.as_ref()?;
        match job.events.try_recv() {
            Ok(event) => Some((job.base.clone(), event)),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                *active = None;
                None
            }
        }
    });
    if let Some((base, event)) = next
        && current(view, &base)?
    {
        unsafe { view.PostWebMessageAsJson(&HSTRING::from(event.as_str()))? };
    }
    Ok(())
}

pub fn disconnect() {
    ACTIVE.take();
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_accepts_probe_and_valid_play() {
        assert!(matches!(
            request(r#"{"type":"probe"}"#),
            Some(Request::Probe {})
        ));
        assert!(request(r#"{"type":"probe","url":"other"}"#).is_none());
        let valid = json!({
            "type": "play", "profile": "NovaAera", "token": "ac".repeat(32), "memory": 4096
        });
        assert!(matches!(
            request(&valid.to_string()),
            Some(Request::Play { .. })
        ));
        for (field, value) in [
            ("type", json!("open")),
            ("profile", json!("../NovaAera")),
            ("profile", json!("CON")),
            ("token", json!("")),
            ("token", json!("g".repeat(64))),
            ("memory", json!(0)),
            ("memory", json!(4294967296u64)),
            ("origin", json!("https://example.org")),
            ("path", json!("/tmp/test")),
        ] {
            let mut invalid = valid.clone();
            invalid[field] = value;
            assert!(request(&invalid.to_string()).is_none(), "{field}");
        }
    }

    #[test]
    fn only_accepts_messages_within_the_https_app() {
        let base = "https://play.example.org:8443/app/";
        assert!(trusted(base, "https://play.example.org:8443/app/home#play"));
        for other in [
            "https://play.example.org/app/",
            "https://play.example.org:8443/admin/",
            "https://play.example.org:8443/app/%2e%2e/",
            "https://play.example.org:8443/app/%252e%252e/",
            "https://play.example.org.invalid:8443/app/",
            "https://play.example.org:8443@evil.invalid/app/",
        ] {
            assert!(!trusted(base, other));
        }
        let preview = "http://127.0.0.1:18472/app/";
        assert!(!trusted(preview, preview));
    }
}
