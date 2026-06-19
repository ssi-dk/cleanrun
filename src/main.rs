use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;
use std::sync::LazyLock;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, anyhow, bail};
use chrono::{FixedOffset, Local, LocalResult, NaiveDate, TimeZone};
use clap::Parser;
use fs2::FileExt;
use log::{LevelFilter, debug, info, warn};
use regex::Regex;
use serde::Deserialize;

static LONG_VERSION: LazyLock<String> = LazyLock::new(|| {
    let mut s = env!("CARGO_PKG_VERSION").to_owned();
    match (
        option_env!("VERGEN_GIT_SHA"),
        option_env!("VERGEN_GIT_COMMIT_DATE"),
    ) {
        (Some(sha), Some(date)) => {
            s.push_str(" commit ");
            s.push_str(sha);
            s.push_str(" from ");
            s.push_str(date);
            if option_env!("VERGEN_GIT_DIRTY").is_some_and(|s| s == "true") {
                s.push_str(" (dirty git repository)");
            }
        }
        _ => s.push_str(" (commit not available at build time)"),
    }
    s
});

fn long_version() -> &'static str {
    &LONG_VERSION
}

fn format_anyhow_error(error: &anyhow::Error) -> String {
    format!("Error in cleanrun version {}:\n{error:#}", long_version())
}

#[derive(Parser, Debug)]
#[command(
    about = "Delete top-level entries in a directory that are older than a given period.",
    version,
    long_version = long_version()
)]
struct Args {
    /// Path to the YAML configuration file.
    #[arg(long)]
    config_path: PathBuf,

    /// Report what would be deleted without removing anything.
    #[arg(long)]
    dry_run: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UnvalidatedConfig {
    target: PathBuf,
    period: String,
    only_delete_after: String,
    log_file: PathBuf,
    deleted_list: PathBuf,
    lock_file_path: PathBuf,
}

struct OnlyDeleteAfter {
    // Display name, such as "2026-01-02"
    string: String,
    // Corresponding system time on the current system. This is a best-effort guess,
    // since it depends on time zone. However, it can be at most 24 hours off due to
    // timezone effects.
    system_time: SystemTime,
}

struct Config {
    /// Absolute, canonicalized path to an existing directory. Symlinks are resolved.
    target: PathBuf,

    /// Age threshold parsed from the `period` humantime string in the config file.
    /// Duration is minimum 3 days
    period: Duration,

    /// Only delete subdirs whose date is after this date, to prevent computer clock issues
    only_delete_after: OnlyDeleteAfter,

    /// Absolute path. Either an existing file, or a path whose parent directory exists.
    log_file: PathBuf,

    /// Absolute path. Either an existing file, or a path whose parent directory exists.
    deleted_list: PathBuf,

    /// Absolute path. Either an existing file, or a path whose parent directory exists.
    lock_file_path: PathBuf,
}

// YYMMDD_[InstrumentSerialNumber]_[Run Number]_A[FlowCellBarcode]
const ILLUMINA_REGEX_STR: &str =
    r"^([0-9]{2}[0-2][0-9][0-3][0-9])_[A-Za-z0-9]+_[0-9]+_A[A-Za-z0-9]+$";

static ILLUMINA_REGEX: LazyLock<Regex> = LazyLock::new(|| Regex::new(ILLUMINA_REGEX_STR).unwrap());

enum RegexDateResult {
    Date(NaiveDate),
    Malformed(String),
    NoRegexMatch,
}

fn match_illumina_run_name(s: &OsStr) -> RegexDateResult {
    let caps = match s.to_str().and_then(|s| ILLUMINA_REGEX.captures(s)) {
        Some(s) => s,
        None => return RegexDateResult::NoRegexMatch,
    };
    let yymmdd = caps.get(1).unwrap().as_str();
    match NaiveDate::parse_from_str(yymmdd, "%y%m%d") {
        Err(_) => RegexDateResult::Malformed(yymmdd.to_owned()),
        Ok(d) => RegexDateResult::Date(d),
    }
}

// Config paths can begin with / or ~. If the latter, replace ~ with env var HOME.
// Reject if not these two.
fn home_resolve_config_path(
    path: &Path,
    label: &str,
    home: &mut Option<PathBuf>,
) -> Result<PathBuf> {
    let mut components = path.components();
    match components.next() {
        None => bail!("In config, field {} is an empty string", label),
        Some(Component::RootDir) => Ok(path.to_path_buf()),
        Some(Component::Normal(first)) if first == "~" => {
            let mut expanded = match home {
                None => {
                    let buf = PathBuf::from(std::env::var_os("HOME").ok_or_else(|| {
                        anyhow::anyhow!(
                            "Config field {} begins with ~, but env var HOME not found",
                            label
                        )
                    })?);
                    if !buf.is_absolute() {
                        bail!(
                            "Config field {} begins with ~, but env var HOME is not absolute, found {}",
                            label,
                            buf.display()
                        )
                    }
                    home.replace(buf.clone());
                    buf
                }
                Some(h) => h.clone(),
            };
            for component in components {
                expanded.push(component.as_os_str())
            }
            Ok(expanded)
        }
        Some(_) => bail!("In config, field {} does not begin with / or ~", label),
    }
}

impl TryFrom<UnvalidatedConfig> for Config {
    type Error = anyhow::Error;

    fn try_from(raw: UnvalidatedConfig) -> Result<Self> {
        let mut home_env_var: Option<PathBuf> = None;
        let target = home_resolve_config_path(&raw.target, "target", &mut home_env_var)?
            .canonicalize()
            .with_context(|| {
                format!(
                    "Failed to canonicalize config target path: {}",
                    raw.target.display()
                )
            })?;

        let log_file = home_resolve_config_path(&raw.log_file, "log_file", &mut home_env_var)?;
        let deleted_list =
            home_resolve_config_path(&raw.deleted_list, "deleted_list", &mut home_env_var)?;
        let lock_file_path =
            home_resolve_config_path(&raw.lock_file_path, "lock_file_path", &mut home_env_var)?;

        // Period parseable
        let period = humantime::parse_duration(&raw.period)
            .with_context(|| format!("invalid period {:?}", raw.period))?;

        // Period cannot be smaller than 24 hours. This is because this program measures the age of
        // a run by the mtime of the top-level directory, however data can be written into subdirectories
        // without modifying mtime.
        // We assume the files are written over a period of < 24 hours (since sequencing takes at most
        // that long), and so the time may be at most 24 hours off.
        // Practically, the period is going to be > 14 days, so this is just a safety measure.
        if period < Duration::from_hours(24 * 3) {
            bail!(
                "In config, period must be at least 72 hours, but is set to {}",
                humantime::format_duration(period)
            );
        }

        let only_delete_after = match NaiveDate::parse_from_str(&raw.only_delete_after, "%Y-%m-%d")
        {
            Ok(date) => {
                // Since this is only_delete_after, the minimum age must be at midnight next day,
                // hence the hours, minutes seconds here.
                let naive_dt = date.and_hms_opt(23, 59, 59).unwrap();

                // Convert to system time using local time zone and datetime info.
                // If ambiguous or unknown, we fall back to UTC+1 which is Danish winter time.
                let system_time: SystemTime = match Local.from_local_datetime(&naive_dt) {
                    LocalResult::Single(dt) => dt.into(),
                    LocalResult::Ambiguous(earliest, _) => earliest.into(),
                    LocalResult::None => {
                        let danish_time_offset = FixedOffset::east_opt(3600).unwrap();
                        let dt = danish_time_offset
                            .from_local_datetime(&naive_dt)
                            .single()
                            .unwrap();
                        dt.into()
                    }
                };
                OnlyDeleteAfter {
                    string: raw.only_delete_after,
                    system_time,
                }
            }
            Err(e) => {
                bail!(
                    "In config, field 'only_delete_after' could not be parsed as a date in format YYYY-MM-DD. \
                    Got string: {}.\n\
                    Got error: {}",
                    raw.only_delete_after,
                    e
                );
            }
        };

        // Target a canonical directory
        if !target.is_dir() {
            bail!(
                "config field 'target' is not a directory: {}",
                target.display()
            );
        }

        // Files must be files if they exist, and their parent must be existing directory
        for (field, path) in [
            ("log_file", &log_file),
            ("deleted_list", &deleted_list),
            ("lock_file_path", &lock_file_path),
        ] {
            if path.exists() {
                if !path.is_file() {
                    bail!(
                        "config field '{field}' exists but is not a file: {}",
                        path.display()
                    );
                }
            } else {
                let parent = path.parent().ok_or_else(|| {
                    anyhow!(
                        "config field '{field}' has no parent directory: {}",
                        path.display()
                    )
                })?;
                if !parent.is_dir() {
                    bail!(
                        "config field '{field}' parent directory does not exist: {}",
                        parent.display()
                    );
                }
            }
        }

        Ok(Config {
            target,
            period,
            only_delete_after,
            log_file,
            deleted_list,
            lock_file_path,
        })
    }
}

fn load_config(path: &Path) -> Result<Config> {
    let text = fs::read_to_string(path)
        .with_context(|| format!("failed to read config {}", path.display()))?;
    debug!("Config ({}):\n{}", path.display(), text.trim_end());
    let raw: UnvalidatedConfig = serde_yaml::from_str(&text)
        .with_context(|| format!("failed to parse config {}", path.display()))?;
    Config::try_from(raw)
}

enum DeletedList {
    // Dyn object for testability
    Actual(Box<dyn Write>),
    DryRun,
}

impl DeletedList {
    fn is_dry_run(&self) -> bool {
        matches!(self, DeletedList::DryRun)
    }

    fn record_deletion(&mut self, path: &Path) -> io::Result<()> {
        match self {
            DeletedList::DryRun => Ok(()),
            DeletedList::Actual(writer) => writeln!(writer, "{}", path.display()),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            DeletedList::DryRun => Ok(()),
            DeletedList::Actual(writer) => writer.flush(),
        }
    }
}

fn main() -> ExitCode {
    let args = Args::parse();

    let config = match load_config(&args.config_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{}", format_anyhow_error(&e));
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
    info!("Starting cleanrun version {}", *LONG_VERSION);

    let _lock = match acquire_lock(&config.lock_file_path) {
        Ok(Some(f)) => f,
        Ok(None) => {
            info!(
                "Another instance is running (lock held: {}); exiting",
                config.lock_file_path.display()
            );
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            warn!(
                "Failed to acquire lock {}: {e}",
                config.lock_file_path.display()
            );
            return ExitCode::from(2);
        }
    };

    // For dry-run, check log files and deleted list is writeable, because
    // otherwise, if these were not writeable, a dry run could accidentallty
    // succeed, since these are not actually written to
    if args.dry_run {
        for (name, path) in [
            ("log_file", &config.log_file),
            ("deleted_list", &config.deleted_list),
        ] {
            if let Err(e) = check_writable(path) {
                warn!("dry-run: cannot write to {name} {}: {e}", path.display());
                return ExitCode::from(2);
            }
        }
    }

    let mut deleted_list = if args.dry_run {
        DeletedList::DryRun
    } else {
        match open_deleted_list(&config.deleted_list) {
            Ok(w) => w,
            Err(e) => {
                warn!(
                    "Failed to open deleted list {}: {e}",
                    config.deleted_list.display()
                );
                return ExitCode::from(2);
            }
        }
    };

    match run(
        &config.target,
        config.period,
        config.only_delete_after,
        &mut deleted_list,
    ) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            warn!("{}", format_anyhow_error(&e));
            ExitCode::FAILURE
        }
    }
}

fn run(
    target: &Path,
    period: Duration,
    only_delete_after: OnlyDeleteAfter,
    deleted_list: &mut DeletedList,
) -> Result<()> {
    info!(
        "Cleaning {} with min age {}, min mtime {}",
        target.display(),
        humantime::format_duration(period),
        only_delete_after.string,
    );
    let now = SystemTime::now();
    let entries = fs::read_dir(target)?;
    let (mut removed, mut skipped) = (0u32, 0u32);

    for entry in entries {
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                warn!("Failed to read entry in {}: {e}", target.display());
                continue;
            }
        };
        let path = entry.path();

        let metadata = match entry.metadata() {
            Ok(m) => m,
            Err(e) => {
                warn!("Stat failed for {}: {e}", path.display());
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

        // Check directory matches Illumina pattern. If it does, set the mtime to the maximum
        // of the observed mtime and the date in the name, as a safety measure
        let effective_mtime = match match_illumina_run_name(&entry.file_name()) {
            RegexDateResult::NoRegexMatch => {
                warn!(
                    "Skipping {}: Does not match Illumina pattern {}",
                    entry.file_name().display(),
                    ILLUMINA_REGEX_STR
                );
                skipped += 1;
                continue;
            }
            RegexDateResult::Malformed(raw) => {
                warn!(
                    "Skipping {}: matched Illumina pattern but date is malformed: {raw}",
                    entry.file_name().display()
                );
                skipped += 1;
                continue;
            }
            RegexDateResult::Date(date) => {
                let name_time: SystemTime = date.and_hms_opt(0, 0, 0).unwrap().and_utc().into();
                mtime.max(name_time)
            }
        };

        let age = match now.duration_since(effective_mtime) {
            Ok(a) => a,
            Err(_) => {
                warn!("Skipping {}: mtime in the future", path.display());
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

        if effective_mtime <= only_delete_after.system_time {
            debug!(
                "Skipping subdirectory {} older than config's only_delete_after {} \
                - this is a safeguard to prevent clock issues or archives from being deleted",
                entry.file_name().display(),
                only_delete_after.string,
            );
            skipped += 1;
            continue;
        }

        if deleted_list.is_dry_run() {
            info!("Would remove {}", entry.file_name().display());
            removed += 1;
            continue;
        }

        info!(
            "Removing {} with age {}",
            entry.file_name().display(),
            humantime::Duration::from(age)
        );
        assert!(!deleted_list.is_dry_run());
        if let Err(e) = fs::remove_dir_all(&path) {
            warn!("Failed to remove {}: {e}", path.display());
            skipped += 1;
            continue;
        }
        removed += 1;

        deleted_list
            .record_deletion(&path)
            .with_context(|| format!("failed to record deletion of {}", path.display()))?;

        // Flush after each delete
        deleted_list
            .flush()
            .context("failed to flush deleted list")?;
    }

    let (removed_str, skipped_str) = if deleted_list.is_dry_run() {
        ("would be removed", "would be skipped")
    } else {
        ("removed", "skipped")
    };
    info!(
        "Completed cleanrun: {} directories {}, {} directories {}",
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

fn check_writable(path: &Path) -> io::Result<()> {
    OpenOptions::new().create(true).append(true).open(path)?;
    Ok(())
}

fn open_deleted_list(path: &Path) -> io::Result<DeletedList> {
    debug!("Opening deleted list at path {}", path.display());
    let file = OpenOptions::new().create(true).append(true).open(path)?;
    Ok(DeletedList::Actual(Box::new(BufWriter::new(file))))
}

fn setup_logging(log_file: Option<&Path>) -> Result<(), fern::InitError> {
    if log_file.is_none() {
        debug!("--dry-run set; logging to stderr only")
    }

    let default_level = LevelFilter::Warn;

    // Set level
    let stderr_level = std::env::var("RUST_LOG")
        .ok()
        .and_then(|v| v.parse::<LevelFilter>().ok())
        .unwrap_or(default_level);

    // Format logger messages
    let format =
        |out: fern::FormatCallback, message: &std::fmt::Arguments, record: &log::Record| {
            out.finish(format_args!(
                "{} [{}] {}",
                chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
                record.level(),
                message
            ))
        };

    // Split logging to both stderr and the logger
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

#[cfg(test)]
mod tests {
    use super::*;
    use filetime::FileTime;
    use tempfile::TempDir;

    struct FailingWriter;

    impl Write for FailingWriter {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("simulated write failure"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn mkdir_aged(parent: &Path, name: &str, age: Duration) -> PathBuf {
        let path = parent.join(name);
        fs::create_dir(&path).unwrap();
        let mtime = SystemTime::now() - age;
        filetime::set_file_mtime(&path, FileTime::from_system_time(mtime)).unwrap();
        path
    }

    fn days(n: u64) -> Duration {
        Duration::from_secs(n * 24 * 60 * 60)
    }

    #[test]
    fn run_stops_after_deleted_list_write_failure() {
        let tmp = TempDir::new().unwrap();
        let target = tmp.path().join("target");
        fs::create_dir(&target).unwrap();
        mkdir_aged(&target, "240101_INST1_1_AFC001", days(60));
        mkdir_aged(&target, "240102_INST1_2_AFC002", days(60));

        let mut deleted_list = DeletedList::Actual(Box::new(FailingWriter));
        let err = run(
            &target,
            days(30),
            OnlyDeleteAfter {
                string: "1970-01-01".to_owned(),
                system_time: SystemTime::UNIX_EPOCH,
            },
            &mut deleted_list,
        )
        .unwrap_err();

        assert!(err.to_string().contains("failed to record deletion"));

        let remaining_old_dirs = fs::read_dir(&target)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().unwrap().is_dir())
            .count();
        assert_eq!(remaining_old_dirs, 1);
    }
}
