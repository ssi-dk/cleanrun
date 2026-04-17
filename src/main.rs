use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, SystemTime};

use clap::Parser;
use log::{LevelFilter, debug, info, warn};

// Do not delete directories older than five years, to guard against computer
// clock issues.
const SAFEGUARD: Duration = Duration::from_secs(5 * 365 * 24 * 60 * 60);

#[derive(Parser, Debug)]
#[command(about = "Delete top-level entries in a directory that are older than a given period.")]
struct Args {
    /// Directory to scan. Only its immediate children are considered.
    target: PathBuf,

    /// Max age, e.g. "30d", "2w", "1h". Anything older is deleted.
    period: String,

    /// Report what would be deleted without removing anything.
    #[arg(long)]
    dry_run: bool,

    /// Path to the program log file.
    #[arg(long)]
    log_file: PathBuf,

    /// Path to the file listing deleted top-level directories (one per line, appended).
    #[arg(long)]
    deleted_list: PathBuf,
}

fn main() -> ExitCode {
    let args = Args::parse();

    let period = match humantime::parse_duration(&args.period) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("invalid period {:?}: {e}", args.period);
            return ExitCode::from(2);
        }
    };

    if !args.target.is_dir() {
        eprintln!("target is not a directory: {}", args.target.display());
        return ExitCode::from(2);
    }

    if let Err(e) = setup_logging(&args.log_file) {
        eprintln!("failed to initialise logging: {e}");
        return ExitCode::from(2);
    }

    let mut deleted_list = if args.dry_run {
        None
    } else {
        match open_deleted_list(&args.deleted_list) {
            Ok(w) => Some(w),
            Err(e) => {
                warn!(
                    "failed to open deleted list {}: {e}",
                    args.deleted_list.display()
                );
                return ExitCode::from(2);
            }
        }
    };

    debug!(
        "scanning {} with period {}",
        args.target.display(),
        humantime::format_duration(period)
    );

    match run(&args.target, period, args.dry_run, deleted_list.as_mut()) {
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
    dry_run: bool,
    mut deleted_list: Option<&mut BufWriter<File>>,
) -> std::io::Result<()> {
    let now = SystemTime::now();
    let entries = fs::read_dir(target)?;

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

        if age <= period || age > SAFEGUARD {
            continue;
        }

        if dry_run {
            info!("would remove {}", path.display());
            continue;
        }

        info!("removing {}", path.display());
        if let Err(e) = fs::remove_dir_all(&path) {
            warn!("failed to remove {}: {e}", path.display());
            continue;
        }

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

    Ok(())
}

fn open_deleted_list(path: &Path) -> std::io::Result<BufWriter<File>> {
    let file = OpenOptions::new().create(true).append(true).open(path)?;
    Ok(BufWriter::new(file))
}

fn setup_logging(log_file: &Path) -> Result<(), fern::InitError> {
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

    let file_dispatch = fern::Dispatch::new()
        .level(LevelFilter::Info)
        .format(format)
        .chain(fern::log_file(log_file)?);

    fern::Dispatch::new()
        .chain(stderr_dispatch)
        .chain(file_dispatch)
        .apply()?;

    Ok(())
}
