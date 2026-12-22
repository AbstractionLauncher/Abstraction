use abstraction_config::Config;
use std::env;
use std::io::{self, BufRead, IsTerminal, Write};
use std::net::SocketAddr;
use std::path::Path;
use std::thread;
use tokio::sync::mpsc;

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
pub enum Command {
    Help,
    Version,
    Status,
    Reload,
    Stop,
}

const COMMANDS: &[(&str, Command, &str)] = &[
    ("help", Command::Help, "List available commands"),
    ("version", Command::Version, "Show the LaunchServer version"),
    ("status", Command::Status, "Show server status and uptime"),
    ("reload", Command::Reload, "Reload LaunchServer.toml"),
    ("stop", Command::Stop, "Shut down the server gracefully"),
];

pub fn parse(line: &str) -> Option<Command> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }

    for &(name, command, _) in COMMANDS {
        if line.eq_ignore_ascii_case(name) {
            return Some(command);
        }
    }
    println!("Unknown command. Type 'help' for available commands.");
    None
}

pub fn help() {
    let style = theme::stdout();
    println!("Available commands");
    for &(name, _, description) in COMMANDS {
        println!("  {}{name:<10}{}{description}", style.accent, style.reset);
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
