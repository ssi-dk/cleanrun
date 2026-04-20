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

#[derive(Deserialize)]
struct UnvalidatedConfig {
    target: PathBuf,
    period: String,
    log_file: PathBuf,
    deleted_list: PathBuf,
    lock_file_path: PathBuf,
}

struct Config {
    /// Absolute, canonicalized path to an existing directory. Symlinks are resolved.
    target: PathBuf,

    /// Age threshold parsed from the `period` humantime string in the config file.
    period: Duration,

    /// Absolute path. Either an existing file, or a path whose parent directory exists.
    log_file: PathBuf,

    /// Absolute path. Either an existing file, or a path whose parent directory exists.
    deleted_list: PathBuf,

    /// Absolute path. Either an existing file, or a path whose parent directory exists.
    lock_file_path: PathBuf,
}

impl TryFrom<UnvalidatedConfig> for Config {
    type Error = String;

    fn try_from(raw: UnvalidatedConfig) -> Result<Self, Self::Error> {
        // Paths absolute
        for (field, path) in [
            ("target", &raw.target),
            ("log_file", &raw.log_file),
            ("deleted_list", &raw.deleted_list),
            ("lock_file_path", &raw.lock_file_path),
        ] {
            if !path.is_absolute() {
                return Err(format!(
                    "config field '{field}' must be an absolute path, got: {}",
                    path.display()
                ));
            }
        }

        // Period parseable
        let period = humantime::parse_duration(&raw.period)
            .map_err(|e| format!("invalid period {:?}: {e}", raw.period))?;

        // Target a canonical directory
        let target = fs::canonicalize(&raw.target)
            .map_err(|e| format!("config field 'target' is not an existing directory: {e}"))?;
        if !target.is_dir() {
            return Err(format!(
                "config field 'target' is not a directory: {}",
                target.display()
            ));
        }

        // Files must be files if they exist, and their parent must be existing directory
        for (field, path) in [
            ("log_file", &raw.log_file),
            ("deleted_list", &raw.deleted_list),
            ("lock_file_path", &raw.lock_file_path),
        ] {
            if path.exists() {
                if !path.is_file() {
                    return Err(format!(
                        "config field '{field}' exists but is not a file: {}",
                        path.display()
                    ));
                }
            } else {
                let parent = path.parent().ok_or_else(|| {
                    format!(
                        "config field '{field}' has no parent directory: {}",
                        path.display()
                    )
                })?;
                if !parent.is_dir() {
                    return Err(format!(
                        "config field '{field}' parent directory does not exist: {}",
                        parent.display()
                    ));
                }
            }
        }

        Ok(Config {
            target,
            period,
            log_file: raw.log_file,
            deleted_list: raw.deleted_list,
            lock_file_path: raw.lock_file_path,
        })
    }
}

fn load_config(path: &Path) -> Result<Config, String> {
    let text = fs::read_to_string(path)
        .map_err(|e| format!("failed to read config {}: {e}", path.display()))?;
    debug!("config ({}):\n{}", path.display(), text.trim_end());
    let raw: UnvalidatedConfig = serde_yaml::from_str(&text)
        .map_err(|e| format!("failed to parse config {}: {e}", path.display()))?;
    Config::try_from(raw)
}

enum DeletedList {
    Actual(BufWriter<File>),
    DryRun,
}

impl DeletedList {
    fn is_dry_run(&self) -> bool {
        matches!(self, DeletedList::DryRun)
    }

    fn get_writer(&mut self) -> Option<&mut BufWriter<File>> {
        match self {
            DeletedList::DryRun => None,
            DeletedList::Actual(w) => Some(w),
        }
    }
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

    if let Err(e) = setup_logging(if args.dry_run {
        None
    } else {
        Some(&config.log_file)
    }) {
        eprintln!("failed to initialise logging: {e}");
        return ExitCode::from(2);
    }

    let _lock = match acquire_lock(&config.lock_file_path) {
        Ok(Some(f)) => f,
        Ok(None) => {
            debug!(
                "another instance is running (lock held: {}); exiting",
                config.lock_file_path.display()
            );
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            warn!(
                "failed to acquire lock {}: {e}",
                config.lock_file_path.display()
            );
            return ExitCode::from(2);
        }
    };

    let mut deleted_list = if args.dry_run {
        DeletedList::DryRun
    } else {
        match open_deleted_list(&config.deleted_list) {
            Ok(w) => w,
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
        humantime::format_duration(config.period)
    );

    match run(&config.target, config.period, &mut deleted_list) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            warn!("scan failed: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(target: &Path, period: Duration, deleted_list: &mut DeletedList) -> std::io::Result<()> {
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
                "Skipping subdirectory older than 5 years: {} \
                - this is a safeguard to prevent clock issues or archives from being deleted",
                entry.file_name().display()
            );
            skipped += 1;
            continue;
        }

        if deleted_list.is_dry_run() {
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

        if let Some(writer) = deleted_list.get_writer()
            && let Err(e) = writeln!(writer, "{}", path.display())
        {
            warn!("failed to record deletion of {}: {e}", path.display());
        }
    }

    if let Some(writer) = deleted_list.get_writer()
        && let Err(e) = writer.flush()
    {
        warn!("failed to flush deleted list: {e}");
    }

    let (removed_str, skipped_str) = if deleted_list.is_dry_run() {
        ("would be removed", "would be skipped")
    } else {
        ("removed", "skipped")
    };
    debug!(
        "done: {} {}, {} {}",
        removed, removed_str, skipped, skipped_str
    );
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

fn open_deleted_list(path: &Path) -> std::io::Result<DeletedList> {
    debug!("Opening deleted list at path {}", path.display());
    let file = OpenOptions::new().create(true).append(true).open(path)?;
    Ok(DeletedList::Actual(BufWriter::new(file)))
}

fn setup_logging(log_file: Option<&Path>) -> Result<(), fern::InitError> {
    if log_file.is_none() {
        debug!("--dry-run set; logging to stderr only")
    }

    let default_level = if log_file.is_none() {
        LevelFilter::Debug
    } else {
        LevelFilter::Warn
    };
    let stderr_level = std::env::var("RUST_LOG")
        .ok()
        .and_then(|v| v.parse::<LevelFilter>().ok())
        .unwrap_or(default_level);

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
