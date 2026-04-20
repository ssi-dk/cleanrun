use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, SystemTime};

use clap::Parser;
use fs2::FileExt;
use log::{LevelFilter, debug, info, warn};
use serde::Deserialize;

// Do not delete directories older than five years, to guard against computer
// clock issues.
const SAFEGUARD: Duration = Duration::from_secs(5 * 365 * 24 * 60 * 60);

#[derive(Parser, Debug)]
#[command(about = "Delete top-level entries in a directory that are older than a given period.")]
struct Args {
    /// Path to the YAML configuration file.
    #[arg(long)]
    config_path: PathBuf,

    /// Report what would be deleted without removing anything.
    #[arg(long)]
    dry_run: bool,
}

#[derive(Deserialize, Debug)]
struct Config {
    /// Directory to scan. Only its immediate children are considered.
    target: PathBuf,

    /// Max age, e.g. "30d", "2w", "1h". Anything older is deleted.
    period: String,

    /// Path to the program log file.
    log_file: PathBuf,

    /// Path to the file listing deleted top-level directories (one per line, appended).
    deleted_list: PathBuf,

    /// Directory in which the lock file is created.
    flock_dir: PathBuf,

    /// Name of the lock file inside flock_dir.
    lock_file_name: PathBuf,
}

fn load_config(path: &Path) -> Result<Config, String> {
    let text = fs::read_to_string(path)
        .map_err(|e| format!("failed to read config {}: {e}", path.display()))?;
    debug!("config ({}):\n{}", path.display(), text.trim_end());
    serde_yaml::from_str(&text)
        .map_err(|e| format!("failed to parse config {}: {e}", path.display()))
}

fn main() -> ExitCode {
    let args = Args::parse();

    let config = match load_config(&args.config_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };

    let period = match humantime::parse_duration(&config.period) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("invalid period {:?}: {e}", config.period);
            return ExitCode::from(2);
        }
    };

    if !config.target.is_dir() {
        eprintln!("target is not a directory: {}", config.target.display());
        return ExitCode::from(2);
    }

    if let Err(e) = setup_logging(if args.dry_run {
        None
    } else {
        Some(&config.log_file)
    }) {
        eprintln!("failed to initialise logging: {e}");
        return ExitCode::from(2);
    }

    let lock_path = config.flock_dir.join(&config.lock_file_name);
    let _lock = match acquire_lock(&lock_path) {
        Ok(Some(f)) => f,
        Ok(None) => {
            debug!(
                "another instance is running (lock held: {}); exiting",
                lock_path.display()
            );
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            warn!("failed to acquire lock {}: {e}", lock_path.display());
            return ExitCode::from(2);
        }
    };

    let mut deleted_list = if args.dry_run {
        None
    } else {
        match open_deleted_list(&config.deleted_list) {
            Ok(w) => Some(w),
            Err(e) => {
                warn!(
                    "failed to open deleted list {}: {e}",
                    config.deleted_list.display()
                );
                return ExitCode::from(2);
            }
        }
    };

    debug!(
        "scanning directory {} for subdirectories older than {}",
        config.target.display(),
        humantime::format_duration(period)
    );

    match run(&config.target, period, deleted_list.as_mut()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            warn!("scan failed: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(
    target: &Path,
    period: Duration,
    mut deleted_list: Option<&mut BufWriter<File>>, // None if --dry-run is passed
) -> std::io::Result<()> {
    let now = SystemTime::now();
    let entries = fs::read_dir(target)?;
    let (mut removed, mut skipped) = (0u32, 0u32);

    for entry in entries {
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                warn!("failed to read entry in {}: {e}", target.display());
                continue;
            }
        };
        let path = entry.path();

        let metadata = match entry.metadata() {
            Ok(m) => m,
            Err(e) => {
                warn!("stat failed for {}: {e}", path.display());
                continue;
            }
        };

        // We only copy directories because sequencing runs are directories - files
        if !metadata.is_dir() {
            continue;
        }

        let mtime = match metadata.modified() {
            Ok(t) => t,
            Err(e) => {
                warn!("mtime unavailable for {}: {e}", path.display());
                continue;
            }
        };

        let age = match now.duration_since(mtime) {
            Ok(a) => a,
            Err(_) => {
                debug!("skipping {}: mtime in the future", path.display());
                continue;
            }
        };

        if age <= period {
            debug!(
                "Skipping subdirectory younger than cutoff: {}",
                entry.file_name().display()
            );
            skipped += 1;
            continue;
        }

        // See comment of SAFEGUARD for why
        if age > SAFEGUARD {
            debug!(
                "Skipping subdirectory older than {}: {} \
                - this is a safeguard to prevent clock issues or archives from being deleted",
                humantime::format_duration(SAFEGUARD),
                entry.file_name().display()
            );
            skipped += 1;
            continue;
        }

        if deleted_list.is_none() {
            info!("would remove {}", path.display());
            removed += 1;
            continue;
        }

        info!("removing {}", path.display());
        if let Err(e) = fs::remove_dir_all(&path) {
            warn!("failed to remove {}: {e}", path.display());
            skipped += 1;
            continue;
        }
        removed += 1;

        if let Some(writer) = deleted_list.as_mut()
            && let Err(e) = writeln!(writer, "{}", path.display())
        {
            warn!("failed to record deletion of {}: {e}", path.display());
        }
    }

    if let Some(writer) = deleted_list.as_mut()
        && let Err(e) = writer.flush()
    {
        warn!("failed to flush deleted list: {e}");
    }

    debug!("done: {} removed, {} skipped", removed, skipped);
    Ok(())
}

fn acquire_lock(path: &Path) -> std::io::Result<Option<File>> {
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)?;
    match file.try_lock_exclusive() {
        Ok(()) => Ok(Some(file)),
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
        Err(e) => Err(e),
    }
}

fn open_deleted_list(path: &Path) -> std::io::Result<BufWriter<File>> {
    debug!("Opening deleted list at path {}", path.display());
    let file = OpenOptions::new().create(true).append(true).open(path)?;
    Ok(BufWriter::new(file))
}

fn setup_logging(log_file: Option<&Path>) -> Result<(), fern::InitError> {
    if log_file.is_none() {
        debug!("--dry-run set; logging to stderr only")
    }

    let stderr_level = std::env::var("RUST_LOG")
        .ok()
        .and_then(|v| v.parse::<LevelFilter>().ok())
        .unwrap_or(LevelFilter::Warn);

    let format =
        |out: fern::FormatCallback, message: &std::fmt::Arguments, record: &log::Record| {
            out.finish(format_args!(
                "{} [{}] {}",
                chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
                record.level(),
                message
            ))
        };

    let stderr_dispatch = fern::Dispatch::new()
        .level(stderr_level)
        .format(format)
        .chain(std::io::stderr());

    let mut root = fern::Dispatch::new().chain(stderr_dispatch);

    if let Some(path) = log_file {
        let file_dispatch = fern::Dispatch::new()
            .level(LevelFilter::Info)
            .format(format)
            .chain(fern::log_file(path)?);
        root = root.chain(file_dispatch);
    }

    root.apply()?;

    Ok(())
}
