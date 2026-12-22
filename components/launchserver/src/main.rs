mod console;
mod http;
mod logging;
mod workspace;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use abstraction_config::Config;
use anyhow::{Context, Result, ensure};
use clap::Parser;
use console::Command;
use tokio::net::TcpListener;

const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Parser)]
#[command(version, about, color = clap::ColorChoice::Never)]
struct Args {
    #[arg(
        long,
        default_value = ".",
        help = "Path to the LaunchServer data directory"
    )]
    root: PathBuf,

    #[arg(
        long,
        help = "Prepare directories and validate the configuration, then exit"
    )]
    init: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    workspace::init(&args.root)?;
    let path = args.root.join("LaunchServer.toml");
    let config = abstraction_config::load_or_create(&path)?;
    if args.init {
        console::initialized(&args.root)?;
        return Ok(());
    }

    let log = logging::init(&args.root, &config.logging.level)?;
    let result = run(&path, config, &log).await;
    if let Err(error) = &result {
        tracing::error!(%error, "LaunchServer stopped unexpectedly");
    }
    result
}

async fn run(path: &Path, config: Config, log: &logging::Logging) -> Result<()> {
    let address = SocketAddr::new(config.network.host, config.network.port);
    let listener = TcpListener::bind(address)
        .await
        .with_context(|| format!("cannot listen on {address}"))?;
    let status = http::Status::new(config);
    let (interactive, mut input) = console::input().context("cannot start console")?;
    let mut stopped = status.shutdown.subscribe();
    let server = axum::serve(listener, http::router(status.clone()))
        .with_graceful_shutdown(async move {
            let _ = stopped.changed().await;
        })
        .into_future();
    tokio::pin!(server);
    let signal = shutdown_signal();
    tokio::pin!(signal);

    tracing::info!(name: logging::STARTED, version = VERSION, %address, "Abstraction LaunchServer started");
    console::startup(&status.config.borrow()).context("cannot print startup summary")?;
    console::prompt(interactive);
    loop {
        tokio::select! {
            result = &mut server => return result.context("HTTP server exited"),
            result = &mut signal => {
                result.context("cannot listen for shutdown signals")?;
                break;
            }
            Some(line) = input.recv() => {
                match console::parse(&line) {
                    Some(Command::Help) => console::help(),
                    Some(Command::Version) => println!("Abstraction LaunchServer {VERSION}"),
                    Some(Command::Status) => console::status(&status.config.borrow(), status.uptime())?,
                    Some(Command::Reload) => match reload(path, address, &status, log) {
                        Ok(()) => {
                            tracing::info!("Configuration reloaded");
                            println!("Reload complete.");
                        }
                        Err(error) => {
                            tracing::warn!(%error, "Keeping previous configuration");
                            println!("Reload failed: {error:#}");
                        }
                    },
                    Some(Command::Stop) => break,
                    None => {}
                }
                console::prompt(interactive);
            }
        }
    }

    tracing::info!("Stopping LaunchServer");
    status.shutdown.send_replace(true);
    tokio::time::timeout(Duration::from_secs(5), async {
        server.await?;
        status.shutdown.closed().await;
        std::io::Result::Ok(())
    })
    .await
    .context("HTTP shutdown timed out")??;
    tracing::info!("LaunchServer stopped");
    Ok(())
}

fn reload(
    path: &Path,
    address: SocketAddr,
    status: &http::Status,
    log: &logging::Logging,
) -> Result<()> {
    let next = abstraction_config::load(path)?;
    ensure!(
        SocketAddr::new(next.network.host, next.network.port) == address,
        "changing network.host or network.port requires a restart"
    );
    log.set_level(&next.logging.level)?;
    status.config.send_replace(next);
    Ok(())
}

#[cfg(unix)]
async fn shutdown_signal() -> std::io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut terminate = signal(SignalKind::terminate())?;
    tokio::select! {
        result = tokio::signal::ctrl_c() => result,
        _ = terminate.recv() => Ok(()),
    }
}

#[cfg(not(unix))]
async fn shutdown_signal() -> std::io::Result<()> {
    tokio::signal::ctrl_c().await
}
