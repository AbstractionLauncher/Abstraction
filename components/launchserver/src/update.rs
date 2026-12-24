use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use tokio::io::AsyncReadExt;

pub const RESTART: u8 = 75;
const SCRIPT: &str = concat!(include_str!("release.py"), "\n", include_str!("update.py"));
const UNSUPPORTED: &str = "LaunchServer updates require Linux x86_64.";
const INVALID: &str = "Update failed: invalid updater response.";
const MAX_OUTPUT: usize = 512;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    Check,
    Install,
}

pub struct Report {
    pub message: String,
    pub staged: bool,
}

fn health_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(Ipv4Addr::UNSPECIFIED) => Ipv4Addr::LOCALHOST.into(),
        IpAddr::V6(Ipv6Addr::UNSPECIFIED) => Ipv6Addr::LOCALHOST.into(),
        ip => ip,
    }
}

fn executable() -> Result<PathBuf> {
    std::env::current_exe()
        .and_then(|path| path.canonicalize())
        .context("Update failed: cannot locate LaunchServer.")
}

fn command(root: &Path, exe: &Path, address: SocketAddr, mode: &str) -> Command {
    let mut command = Command::new("python3");
    command
        .current_dir(root)
        .args(["-I", "-c", SCRIPT, mode, crate::VERSION])
        .arg(exe)
        .arg(health_ip(address.ip()).to_string())
        .arg(address.port().to_string());
    command
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub fn supervise(root: &Path) -> Result<ExitCode> {
    use std::os::unix::process::CommandExt;

    let root = root
        .canonicalize()
        .context("cannot resolve workspace root")?;
    let exe = executable()?;
    let state = root.join(".abstraction-update");
    ensure!(
        exe == root.join("launchserver")
            || (exe == state.join("previous")
                && crate::catalog::source::metadata(&state.join("pending"))?.is_file()),
        "LaunchServer supervision requires an installed server in the workspace root."
    );
    let config = abstraction_config::load_or_create(&root.join("LaunchServer.toml"))?;
    let address = SocketAddr::new(config.network.host, config.network.port);
    let error = command(&root, &exe, address, "supervise").exec();
    Err(error).context("cannot start python3 for LaunchServer supervision")
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
pub fn supervise(_: &Path) -> Result<ExitCode> {
    bail!(UNSUPPORTED)
}

pub async fn run(root: &Path, address: SocketAddr, action: Action) -> Result<Report> {
    ensure!(
        cfg!(all(target_os = "linux", target_arch = "x86_64")),
        UNSUPPORTED
    );
    let (mode, seconds) = match action {
        Action::Check => ("check", 90),
        Action::Install => {
            ensure!(
                std::env::var("ABSTRACTION_SUPERVISED").as_deref() == Ok("1"),
                "Update failed: start LaunchServer through start.sh or its systemd service."
            );
            ("update", 300)
        }
    };
    let mut child = tokio::process::Command::from(command(root, &executable()?, address, mode))
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("Update failed: cannot start python3.")?;
    let mut output = Vec::new();
    let status = tokio::time::timeout(Duration::from_secs(seconds), async {
        child
            .stdout
            .take()
            .context(INVALID)?
            .take(MAX_OUTPUT as u64 + 1)
            .read_to_end(&mut output)
            .await
            .context(INVALID)?;
        ensure!(output.len() <= MAX_OUTPUT, INVALID);
        child
            .wait()
            .await
            .context("Update failed: cannot wait for updater.")
    })
    .await
    .context("Update failed: operation timed out.")??;
    report(action, status.code(), &output)
}

fn report(action: Action, code: Option<i32>, output: &[u8]) -> Result<Report> {
    let mut lines = std::str::from_utf8(output).context(INVALID)?.lines();
    let line = lines.next().context(INVALID)?;
    ensure!(
        line.strip_prefix("Update ")
            .or_else(|| line.strip_prefix("Update: "))
            .is_some_and(|text| !text.trim().is_empty())
            && line.bytes().all(|b| (b' '..=b'~').contains(&b))
            && lines.next().is_none(),
        INVALID
    );
    let staged = match code {
        Some(0) => false,
        Some(1) => bail!("{line}"),
        Some(code) if code == i32::from(RESTART) && action == Action::Install => true,
        _ => bail!("Update failed: updater exited unexpectedly."),
    };
    Ok(Report {
        message: line.to_owned(),
        staged,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn health_check_maps_wildcards_to_the_matching_loopback() {
        for (host, expected) in [
            ("0.0.0.0", "127.0.0.1"),
            ("::", "::1"),
            ("127.0.0.2", "127.0.0.2"),
            ("2001:db8::1", "2001:db8::1"),
        ] {
            assert_eq!(health_ip(host.parse().unwrap()).to_string(), expected);
        }
    }

    #[test]
    fn restart_requires_a_staged_installation() {
        let line = b"Update staged.\n";
        assert!(report(Action::Install, Some(75), line).unwrap().staged);
        assert!(!report(Action::Install, Some(0), line).unwrap().staged);
        assert!(report(Action::Check, Some(0), b"Update: current.\n").is_ok());
        assert!(report(Action::Check, Some(75), line).is_err());
        assert!(report(Action::Install, None, line).is_err());
        assert!(report(Action::Install, Some(2), line).is_err());
    }

    #[test]
    fn rejects_unexpected_or_multiline_output() {
        for line in ["", "not a report", "Update ok\nprivate", "Update \x1b[0m"] {
            assert!(report(Action::Install, Some(75), line.as_bytes()).is_err());
        }
        let error = report(Action::Check, Some(1), b"Update failed.\n")
            .err()
            .unwrap();
        assert_eq!(error.to_string(), "Update failed.");
    }
}
