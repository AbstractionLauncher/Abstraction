use abstraction_config::Config;
use std::env;
use std::io::{self, BufRead, IsTerminal, Write};
use std::net::SocketAddr;
use std::path::Path;
use std::thread;
use tokio::sync::mpsc;

use crate::update;

mod theme;

const LOGO: [&str; 5] = [
    r"    ___    __         __                  __  _",
    r"   /   |  / /_  _____/ /__________ ______/ /_(_)___  ____",
    r"  / /| | / __ \/ ___/ __/ ___/ __ `/ ___/ __/ / __ \/ __ \",
    r" / ___ |/ /_/ (__  ) /_/ /  / /_/ / /__/ /_/ / /_/ / / / /",
    r"/_/  |_/_.___/____/\__/_/   \__,_/\___/\__/_/\____/_/ /_/",
];

fn terminal_columns() -> usize {
    #[cfg(unix)]
    if let Ok(size) = rustix::termios::tcgetwinsize(io::stdout())
        && size.ws_col > 0
    {
        return usize::from(size.ws_col);
    }
    env::var("COLUMNS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(80)
}

pub fn initialized(root: &Path) -> io::Result<()> {
    let style = theme::stdout();
    let mut out = io::stdout().lock();
    if out.is_terminal() {
        write_banner(&mut out, terminal_columns(), style)?;
    }
    writeln!(
        out,
        "{}Abstraction LaunchServer {}{} ready in {}",
        style.accent,
        crate::VERSION,
        style.reset,
        root.display()
    )
}

pub fn startup(config: &Config) -> io::Result<()> {
    let stdout = io::stdout();
    let style = theme::stdout();
    let mut out = stdout.lock();
    if out.is_terminal() {
        write_banner(&mut out, terminal_columns(), style)?;
    }

    summary(&mut out, config, style, None)?;
    writeln!(
        out,
        "\nType '{}help{}' for available commands.",
        style.accent, style.reset
    )?;
    out.flush()
}

pub fn status(config: &Config, uptime: u64) -> io::Result<()> {
    summary(io::stdout().lock(), config, theme::stdout(), Some(uptime))
}

fn summary(
    mut out: impl Write,
    config: &Config,
    style: &theme::Theme,
    uptime: Option<u64>,
) -> io::Result<()> {
    let (label, reset) = (style.accent, style.reset);
    let mut row = |name: &str, value: &str| writeln!(out, "{label}{name:<9}{reset} {value}");
    let net = &config.network;
    let endpoints = net.endpoints();
    let tls = endpoints.http.starts_with("https://");
    if uptime.is_none() {
        row("Status", "LaunchServer started")?;
    }
    row("Project", &config.project.name)?;
    row("Version", crate::VERSION)?;
    row("Listen", &SocketAddr::new(net.host, net.port).to_string())?;
    row(if tls { "HTTPS" } else { "HTTP" }, &endpoints.http)?;
    row(if tls { "WSS" } else { "WS" }, &endpoints.ws)?;
    if let Some(seconds) = uptime {
        row("Uptime", &format!("{seconds}s"))?;
    }
    Ok(())
}

fn write_banner(mut out: impl Write, columns: usize, style: &theme::Theme) -> io::Result<()> {
    let width = LOGO.iter().map(|row| row.len()).max().unwrap();
    let mut line = |color: &str, text: &str| writeln!(out, "{color}{text}{}", style.reset);

    if columns > width {
        for (color, row) in style.logo.into_iter().zip(LOGO) {
            line(color, row)?;
        }
    } else {
        line(style.accent, "Abstraction")?;
    }
    let rule = if style.rule.is_empty() { "-" } else { "─" };
    line(
        style.rule,
        &rule.repeat(width.min(columns.saturating_sub(1))),
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Command<'a> {
    Help,
    Version,
    Status,
    Reload,
    Update(update::Action),
    Build,
    Profiles,
    ProfileInfo(&'a str),
    InstallClient {
        minecraft: &'a str,
        neoforge: Option<&'a str>,
        id: Option<&'a str>,
    },
    SyncProfiles,
    SyncUpdates,
    SyncAll,
    Stop,
}

const PROFILE_INFO_USAGE: &str = "profile info <id>";
const INSTALL_CLIENT_USAGE: &str = "installclient neoforge [mc] <mc>-<neoforge> [id]";
const COMMANDS: &[(&str, Command<'static>, &str)] = &[
    ("help", Command::Help, "List available commands"),
    ("version", Command::Version, "Show the LaunchServer version"),
    ("status", Command::Status, "Show server status and uptime"),
    ("reload", Command::Reload, "Reload LaunchServer.toml"),
    (
        "update check",
        Command::Update(update::Action::Check),
        "Check for a newer LaunchServer release",
    ),
    (
        "update",
        Command::Update(update::Action::Install),
        "Update LaunchServer and restart if needed",
    ),
    (
        "build",
        Command::Build,
        "Publish runtime and build Windows EXE and Linux AppImage",
    ),
    ("profiles", Command::Profiles, "List available profiles"),
    (
        "syncProfiles",
        Command::SyncProfiles,
        "Reload profile settings",
    ),
    (
        "syncUpdates",
        Command::SyncUpdates,
        "Rebuild file manifests",
    ),
    (
        "syncAll",
        Command::SyncAll,
        "Reload profiles and rebuild file manifests",
    ),
    ("applyworkspace", Command::SyncAll, "Alias for syncAll"),
    ("stop", Command::Stop, "Shut down the server gracefully"),
];

fn numeric_version(version: &str, min_parts: usize) -> bool {
    (min_parts..=3).contains(&version.split('.').count())
        && version
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

fn parse_install_client(mut args: std::str::SplitWhitespace<'_>) -> Option<Command<'_>> {
    let first_arg = args.next()?;
    if !first_arg.eq_ignore_ascii_case("neoforge") {
        let minecraft = args.next()?;
        return (abstraction_config::valid_profile_id(first_arg)
            && numeric_version(minecraft, 2)
            && args.next()?.eq_ignore_ascii_case("neoforge")
            && args.next().is_none())
        .then_some(Command::InstallClient {
            minecraft,
            neoforge: None,
            id: Some(first_arg),
        });
    }
    let first = args.next()?;
    let (minecraft, neoforge) = match first.split_once('-') {
        Some(pair) => pair,
        None => {
            let pair = args.next()?.split_once('-')?;
            if first != pair.0 {
                return None;
            }
            pair
        }
    };
    let id = args.next();
    if args.next().is_some()
        || id.is_some_and(|id| !abstraction_config::valid_profile_id(id))
        || !numeric_version(minecraft, 2)
        || !numeric_version(neoforge.strip_suffix("-beta").unwrap_or(neoforge), 3)
    {
        return None;
    }
    Some(Command::InstallClient {
        minecraft,
        neoforge: Some(neoforge),
        id,
    })
}

pub fn parse(line: &str) -> Option<Command<'_>> {
    let mut args = line.split_whitespace();
    let name = args.next()?;
    if name.eq_ignore_ascii_case("installclient") {
        let command = parse_install_client(args);
        if command.is_none() {
            println!("Usage: {INSTALL_CLIENT_USAGE}");
        }
        return command;
    }
    if name.eq_ignore_ascii_case("profile") {
        if let (Some(action), Some(id), None) = (args.next(), args.next(), args.next())
            && action.eq_ignore_ascii_case("info")
            && abstraction_config::valid_profile_id(id)
        {
            return Some(Command::ProfileInfo(id));
        }
        println!("Usage: {PROFILE_INFO_USAGE}");
        return None;
    }
    if name.eq_ignore_ascii_case("update") {
        return match args.next() {
            None => Some(Command::Update(update::Action::Install)),
            Some(action) if action.eq_ignore_ascii_case("check") && args.next().is_none() => {
                Some(Command::Update(update::Action::Check))
            }
            _ => {
                println!("Usage: update [check]");
                None
            }
        };
    }

    if args.next().is_none() {
        for &(keyword, command, _) in COMMANDS {
            if name.eq_ignore_ascii_case(keyword) {
                return Some(command);
            }
        }
    }
    println!("Unknown command. Type 'help' for available commands.");
    None
}

pub fn help() {
    let style = theme::stdout();
    let row = |name: &str, description: &str| {
        println!("  {}{name:<19}{}{description}", style.accent, style.reset);
    };
    println!("Available commands");
    for &(name, command, description) in COMMANDS {
        row(name, description);
        if command == Command::Profiles {
            row(PROFILE_INFO_USAGE, "Show details for one profile");
            row("installclient", "Install a Minecraft client with NeoForge");
            println!("    {INSTALL_CLIENT_USAGE}");
            println!("    installclient <id> <mc> NEOFORGE (use pinned loader version)");
        }
    }
}

pub fn prompt(interactive: bool) {
    if interactive {
        let style = theme::stdout();
        let mut out = io::stdout().lock();
        let _ =
            write!(out, "{}abstraction >{} ", style.accent, style.reset).and_then(|_| out.flush());
    }
}

pub fn input() -> io::Result<(bool, mpsc::Receiver<String>)> {
    let interactive = io::stdin().is_terminal() && io::stdout().is_terminal();
    let (tx, rx) = mpsc::channel(16);
    thread::Builder::new()
        .name("console-input".into())
        .spawn(move || {
            if let Err(error) = read_lines(io::stdin().lock(), tx) {
                tracing::warn!(%error, "Console input stopped");
            }
        })?;
    Ok((interactive, rx))
}

fn read_lines(reader: impl BufRead, tx: mpsc::Sender<String>) -> io::Result<()> {
    for line in reader.lines() {
        if tx.blocking_send(line?).is_err() {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_banner_has_a_matching_rule_and_no_escapes() {
        let mut bytes = Vec::new();
        write_banner(&mut bytes, 80, &theme::PLAIN).unwrap();
        let text = String::from_utf8(bytes).unwrap();
        let mut lines = text.lines();
        for row in LOGO {
            assert_eq!(lines.next(), Some(row));
        }
        assert_eq!(lines.next().unwrap(), "-".repeat(58));
        assert!(lines.next().is_none());
    }

    #[test]
    fn narrow_terminal_uses_one_line_title() {
        let mut bytes = Vec::new();
        write_banner(&mut bytes, 40, &theme::PLAIN).unwrap();
        assert_eq!(
            bytes,
            format!("Abstraction\n{}\n", "-".repeat(39)).as_bytes()
        );
    }

    #[test]
    fn color_resets_before_each_newline() {
        for style in [&theme::RGB, &theme::INDEXED] {
            let mut bytes = Vec::new();
            write_banner(&mut bytes, 80, style).unwrap();
            let text = String::from_utf8(bytes).unwrap();
            assert!(text.lines().all(|line| line.ends_with("\x1b[0m")));
            assert!(text.contains(&"─".repeat(58)));
            assert_eq!(text.lines().count(), 6);
        }
    }

    #[test]
    fn red_palette_and_compact_banner_match_the_summary() {
        for (style, top, bottom, accent) in [
            (
                &theme::RGB,
                "38;2;255;155;128",
                "38;2;203;23;41",
                "38;2;255;84;72",
            ),
            (&theme::INDEXED, "38;5;216", "38;5;160", "38;5;203"),
        ] {
            let mut bytes = Vec::new();
            write_banner(&mut bytes, 80, style).unwrap();
            let text = String::from_utf8(bytes).unwrap();
            assert!(text.starts_with(&format!("\x1b[{top}m")));
            assert!(
                text.lines()
                    .nth(4)
                    .unwrap()
                    .starts_with(&format!("\x1b[{bottom}m"))
            );
            let mut bytes = Vec::new();
            write_banner(&mut bytes, 40, style).unwrap();
            summary(&mut bytes, &Config::default(), style, None).unwrap();
            let text = String::from_utf8(bytes).unwrap();
            assert!(text.starts_with(&format!("\x1b[{accent}mAbstraction\x1b[0m\n")));
            assert!(text.contains(&format!(
                "\x1b[{accent}mStatus   \x1b[0m LaunchServer started"
            )));
        }
    }

    #[test]
    fn commands_ignore_case_and_surrounding_whitespace() {
        assert_eq!(parse("  HELP "), Some(Command::Help));
        assert_eq!(parse("version"), Some(Command::Version));
        assert_eq!(parse("Status\r\n"), Some(Command::Status));
        assert_eq!(parse("reload"), Some(Command::Reload));
        assert_eq!(parse("stop"), Some(Command::Stop));
    }

    #[test]
    fn update_accepts_only_an_optional_check() {
        assert_eq!(
            parse("  UpDaTe \r\n"),
            Some(Command::Update(update::Action::Install))
        );
        assert_eq!(
            parse("  UPDATE\tcHeCk  "),
            Some(Command::Update(update::Action::Check))
        );
        for line in [
            "update now",
            "update check 1",
            "update force",
            "updatecheck",
        ] {
            assert_eq!(parse(line), None, "{line}");
        }
    }

    #[test]
    fn profile_commands_match_help_and_preserve_id_case() {
        for &(name, command, _) in COMMANDS {
            assert_eq!(parse(name), Some(command));
        }
        let line = PROFILE_INFO_USAGE.replace("<id>", "HiTech");
        assert_eq!(parse(&line), Some(Command::ProfileInfo("HiTech")));
        assert_eq!(
            parse("  PROFILE\tInFo   PvP_1-beta\r\n"),
            Some(Command::ProfileInfo("PvP_1-beta"))
        );
        assert_eq!(parse("PROFILES"), Some(Command::Profiles));
        assert_eq!(parse("syncPROFILES"), Some(Command::SyncProfiles));
        assert_eq!(parse("syncupdates"), Some(Command::SyncUpdates));
        assert_eq!(parse("  SyncAll  "), Some(Command::SyncAll));
        assert_eq!(parse("  applyWORKSPACE  "), Some(Command::SyncAll));
        assert_eq!(parse(" BuILD "), Some(Command::Build));
        assert_eq!(parse("build foo"), None);
    }

    #[test]
    fn install_client_accepts_short_and_explicit_versions() {
        for line in [
            "installclient neoforge 1.21.1-21.1.268",
            "installClient NeoForge 1.21.1 1.21.1-21.1.268",
        ] {
            for id in [None, Some("NovaAera")] {
                let input = format!("  {line}\t{}\r\n", id.unwrap_or_default());
                assert_eq!(
                    parse(&input),
                    Some(Command::InstallClient {
                        minecraft: "1.21.1",
                        neoforge: Some("21.1.268"),
                        id,
                    })
                );
            }
        }
        assert_eq!(
            parse("installclient neoforge 1.21-21.0.1-beta"),
            Some(Command::InstallClient {
                minecraft: "1.21",
                neoforge: Some("21.0.1-beta"),
                id: None,
            })
        );
        assert_eq!(
            parse("installclient NovaAera 1.21.1 NEOFORGE"),
            Some(Command::InstallClient {
                minecraft: "1.21.1",
                neoforge: None,
                id: Some("NovaAera"),
            })
        );
    }

    #[test]
    fn install_client_rejects_bad_versions_and_arguments() {
        for args in [
            "",
            "NovaAera",
            "forge 1.21.1-21.1.268",
            "neoforge",
            "neoforge NovaAera",
            "neoforge 1.21.1",
            "neoforge 1.21.1 21.1.268",
            "neoforge 1.21 1.21.1-21.1.268",
            "neoforge 1.21.1 1.21.2-21.1.268 NovaAera",
            "neoforge 1..1-21.1.268",
            "neoforge 1.21.1-",
            "neoforge 1.21.1-21.1",
            "neoforge 1.21.1-21.1.268-../",
            "neoforge 1.21.1-21.1.268 ../NovaAera",
            "neoforge 1.21.1-21.1.268 NovaAera extra",
            "neoforge 1.21.1 1.21.1-21.1.268 NovaAera extra",
        ] {
            assert_eq!(parse(&format!("installclient {args}")), None, "{args}");
        }
    }

    #[test]
    fn rejects_invalid_profile_commands() {
        for line in [
            "profile",
            "profile info",
            "profile show Survival",
            "profile info Survival extra",
            "profile info ../Survival",
            "profiles Survival",
            "syncProfiles Survival",
            "syncUpdates Survival",
            "syncAll now",
            "applyworkspace now",
        ] {
            assert_eq!(parse(line), None, "{line}");
        }
    }

    #[test]
    fn rejects_unknown_commands_and_unexpected_arguments() {
        for line in ["", "  \t", "unknown", "stop now", "status stop"] {
            assert_eq!(parse(line), None);
        }
    }

    #[test]
    fn eof_closes_input_after_the_last_line_without_injecting_stop() {
        let (tx, mut rx) = mpsc::channel(2);
        read_lines(&b"help\r\nstatus"[..], tx).unwrap();
        assert_eq!(rx.try_recv().unwrap(), "help");
        assert_eq!(rx.try_recv().unwrap(), "status");
        assert_eq!(rx.try_recv(), Err(mpsc::error::TryRecvError::Disconnected));
    }
}
