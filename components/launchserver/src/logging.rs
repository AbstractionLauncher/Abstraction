use std::io;
use std::path::Path;

use anyhow::{Context, Result};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::{Registry, filter::LevelFilter, fmt, prelude::*, reload};

pub const STARTED: &str = "launchserver.started";

pub struct Logging {
    filter: reload::Handle<LevelFilter, Registry>,
    _guard: WorkerGuard,
}

impl Logging {
    pub fn set_level(&self, level: &str) -> Result<()> {
        self.filter
            .reload(level.parse::<LevelFilter>()?)
            .context("cannot reload log level")
    }
}

pub fn init(root: &Path, level: &str) -> Result<Logging> {
    let (layer, filter) = reload::Layer::new(level.parse::<LevelFilter>()?);
    let logs = root.join("logs");
    let file = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix("launchserver")
        .filename_suffix("log")
        .max_log_files(14)
        .build(&logs)
        .with_context(|| format!("cannot open logs in {}", logs.display()))?;
    let (writer, guard) = tracing_appender::non_blocking(file);
    tracing_subscriber::registry()
        .with(layer)
        .with(
            fmt::layer()
                .with_target(false)
                .with_ansi(false)
                .with_writer(io::stderr)
                .with_filter(tracing_subscriber::filter::filter_fn(|meta| {
                    meta.name() != STARTED
                })),
        )
        .with(fmt::layer().with_ansi(false).with_writer(writer))
        .try_init()
        .context("cannot initialize tracing")?;
    Ok(Logging {
        filter,
        _guard: guard,
    })
}
