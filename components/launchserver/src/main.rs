mod accounts;
mod builder;
mod catalog;
mod console;
mod http;
mod logging;
mod minecraft;
mod runtime;
mod update;
mod workspace;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use abstraction_config::Config;
use anyhow::{Context, Result, ensure};
use catalog::{Catalog, SyncMode};
use clap::Parser;
use console::Command;
use tokio::net::TcpListener;
use tokio::task::JoinSet;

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

    #[arg(long, hide = true)]
    supervise: bool,
}

fn main() -> Result<ExitCode> {
    let args = Args::parse();
    if args.supervise && !args.init {
        return update::supervise(&args.root);
    }
    workspace::init(&args.root)?;
    let path = args.root.join("LaunchServer.toml");
    let config = abstraction_config::load_or_create(&path)?;
    if args.init {
        #[cfg(target_os = "linux")]
        workspace::upgrade_stock_runtime(&args.root)?;
        console::initialized(&args.root)?;
        return Ok(ExitCode::SUCCESS);
    }

    let log = logging::init(&args.root, &config.logging.level)?;
    let result = run(&path, config, &log);
    if let Err(error) = &result {
        tracing::error!(%error, "LaunchServer stopped unexpectedly");
    }
    result
}

#[tokio::main]
async fn run(path: &Path, config: Config, log: &logging::Logging) -> Result<ExitCode> {
    let root = path
        .parent()
        .context("missing workspace root")?
        .canonicalize()?;
    let address = SocketAddr::new(config.network.host, config.network.port);
    let listener = TcpListener::bind(address)
        .await
        .with_context(|| format!("cannot listen on {address}"))?;
    let address = listener.local_addr()?;
    let catalog = Catalog::default().build(&root, SyncMode::All)?;
    let launcher = builder::Release::load(&root)?;
    let status = http::Status::new(config, catalog, launcher);
    let mut tasks = JoinSet::<Result<Completed>>::new();
    let mut apply_after_install = false;
    let mut installing = false;
    let mut reload_blocked = false;
    let (interactive, mut input) = console::input().context("cannot start console")?;
    let mut stopped = status.shutdown.subscribe();
    let server = axum::serve(
        listener,
        http::router(status.clone()).into_make_service_with_connect_info::<SocketAddr>(),
    )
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
    let exit = loop {
        tokio::select! {
            biased;
            result = &mut server => return result.context("HTTP server exited").map(|()| ExitCode::SUCCESS),
            result = &mut signal => {
                result.context("cannot listen for shutdown signals")?;
                break ExitCode::SUCCESS;
            }
            Some(result) = tasks.join_next(), if !tasks.is_empty() => {
                let apply = std::mem::take(&mut apply_after_install);
                installing = false;
                reload_blocked = false;
                match result.context("workspace task interrupted").and_then(|r| r) {
                    Ok(Completed::Updated(Ok(report))) => {
                        println!("{}", report.message);
                        if report.staged {
                            break ExitCode::from(update::RESTART);
                        }
                    }
                    Ok(Completed::Updated(Err(error))) => println!("{error}"),
                    Ok(Completed::Built(Ok(release))) => {
                        let revision = release.runtime.revision[..12].to_owned();
                        status.launcher.send_replace(Arc::new(release));
                        println!("Build complete: {revision}");
                        for file in builder::DOWNLOADS {
                            println!("  builds/current/{file}");
                        }
                    }
                    Ok(Completed::Built(Err(error))) => {
                        tracing::warn!(%error, "Keeping previous launcher");
                        println!("Build failed: {error:#}");
                    }
                    Ok(Completed::Installed(id)) if apply => {
                        println!("Prepared {id}. Applying workspace.");
                        sync(&mut tasks,&status,&root,SyncMode::All);
                    }
                    Ok(Completed::Installed(id)) => println!("Prepared {id}. Run applyworkspace to publish."),
                    Ok(Completed::Published(next)) => {
                        let count = next.profiles.len();
                        status.catalog.send_replace(Arc::new(next));
                        println!("Sync complete: {count} profile(s).");
                    }
                    Err(error) => {
                        tracing::warn!(%error, "Keeping previous workspace");
                        println!("Sync failed: {error:#}");
                    }
                }
                console::prompt(interactive);
            }
            Some(line) = input.recv() => {
                match console::parse(&line) {
                    Some(Command::Help) => console::help(),
                    Some(Command::Version) => println!("Abstraction LaunchServer {VERSION}"),
                    Some(Command::Status) => console::status(&status.config.borrow(), status.uptime())?,
                    Some(Command::Profiles) => {
                        let catalog = status.catalog.borrow();
                        if catalog.profiles.is_empty() {
                            println!("No profiles published.");
                        }
                        for (id,client) in &catalog.profiles {
                            let profile = &client.profile;
                            println!("{id}  {}  {}  {} {}",profile.name,profile.version,profile.loader,profile.loader_version.as_deref().unwrap_or_default());
                        }
                    }
                    Some(Command::ProfileInfo(id)) => show_profile(&status.catalog.borrow(),id),
                    Some(Command::SyncAll) if installing => {
                        apply_after_install = true;
                        println!("Workspace sync queued after installclient.");
                    }
                    Some(Command::Reload) if reload_blocked => {
                        println!("Wait for the current operation before reloading configuration.");
                    }
                    Some(Command::SyncAll | Command::SyncProfiles | Command::SyncUpdates |
                        Command::InstallClient{..} | Command::Build | Command::Update(_)) if !tasks.is_empty() => {
                        println!("Workspace busy. Wait for the current operation to finish.");
                    }
                    Some(Command::Update(action)) => {
                        reload_blocked = true;
                        let root = root.clone();
                        tasks.spawn(async move {
                            Ok(Completed::Updated(update::run(&root, address, action).await))
                        });
                    }
                    Some(Command::Build) => {
                        reload_blocked = true;
                        let root = root.clone();
                        let public_url = status.config.borrow().network.public_url.clone();
                        println!("Building Windows x64 and Linux x64 launchers...");
                        tasks.spawn(async move {
                            Ok(Completed::Built(builder::build(root, public_url).await))
                        });
                    }
                    Some(Command::InstallClient {minecraft,neoforge,id}) => {
                        let root = root.clone();
                        let minecraft = minecraft.to_owned();
                        let neoforge = neoforge.map(str::to_owned);
                        let id = id.map(str::to_owned);
                        installing = true;
                        tasks.spawn(async move {
                            minecraft::install(&root, minecraft, neoforge, id).await.map(Completed::Installed)
                        });
                    }
                    Some(Command::SyncProfiles) => sync(&mut tasks,&status,&root,SyncMode::Profiles),
                    Some(Command::SyncUpdates) => sync(&mut tasks,&status,&root,SyncMode::Updates),
                    Some(Command::SyncAll) => sync(&mut tasks,&status,&root,SyncMode::All),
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
                    Some(Command::Stop) => break ExitCode::SUCCESS,
                    None => {}
                }
                console::prompt(interactive);
            }
        }
    };

    tracing::info!("Stopping LaunchServer");
    tasks.abort_all();
    status.shutdown.send_replace(true);
    let shutdown = tokio::time::timeout(Duration::from_secs(5), async {
        server.await?;
        status.shutdown.closed().await;
        std::io::Result::Ok(())
    })
    .await;
    match shutdown {
        Err(_) if exit == ExitCode::from(update::RESTART) => {
            tracing::warn!("HTTP shutdown timed out, continuing with the staged update");
        }
        result => result.context("HTTP shutdown timed out")??,
    }
    tracing::info!("LaunchServer stopped");
    Ok(exit)
}

enum Completed {
    Updated(Result<update::Report>),
    Built(Result<builder::Release>),
    Installed(String),
    Published(Catalog),
}

fn sync(
    tasks: &mut JoinSet<Result<Completed>>,
    status: &http::Status,
    root: &Path,
    mode: SyncMode,
) {
    let current = status.catalog.borrow().clone();
    let root = root.to_path_buf();
    tasks.spawn_blocking(move || current.build(&root, mode).map(Completed::Published));
}

fn show_profile(catalog: &Catalog, id: &str) {
    let Some(client) = catalog.profiles.get(id) else {
        println!("Unknown profile: {id}");
        return;
    };
    let profile = &client.profile;
    println!("Profile    {id} ({})", profile.name);
    println!("Minecraft  {}", profile.version);
    println!(
        "Loader     {} {}",
        profile.loader,
        profile.loader_version.as_deref().unwrap_or_default()
    );
    println!(
        "Server     {}:{}",
        client.server.address, client.server.port
    );
    println!("Java       {}", client.java.version);
    println!(
        "Memory     {} - {} MiB",
        client.java.min_ram, client.java.max_ram
    );
    println!(
        "Game files {}",
        catalog.games.get(id).map_or(0, |g| g.files.len())
    );
    println!(
        "Pack files {}",
        catalog.manifests.get(id).map_or(0, |m| m.len())
    );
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
    ensure!(
        status.config.borrow().auth.is_none() || next.auth.is_some(),
        "cannot remove [auth] during reload"
    );
    log.set_level(&next.logging.level)?;
    status.replace_config(next);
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
