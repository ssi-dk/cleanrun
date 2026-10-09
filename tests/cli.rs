use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};

use filetime::FileTime;
use tempfile::TempDir;

// YYMMDD_[InstrumentSerialNumber]_[Run Number]_A[FlowCellBarcode]
const ILLUMINA_REGEX: &str = r"^([0-9]{2}[0-2][0-9][0-3][0-9])_[A-Za-z0-9]+_[0-9]+_A[A-Za-z0-9]+$";

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_cleanrun"))
}

fn run_with_config(config_path: &Path) -> Output {
    run_with_config_and_flags(config_path, &[])
}

fn run_with_config_and_flags(config_path: &Path, extra: &[&str]) -> Output {
    Command::new(bin())
        .arg("--config-path")
        .arg(config_path)
        .args(extra)
        .output()
        .expect("failed to execute cleanrun")
}

fn run_with_config_and_home(config_path: &Path, home: Option<&str>) -> Output {
    let mut command = Command::new(bin());
    command.arg("--config-path").arg(config_path);
    match home {
        Some(home) => {
            command.env("HOME", home);
        }
        None => {
            command.env_remove("HOME");
        }
    }
    command.output().expect("failed to execute cleanrun")
}

fn mkdir_aged(parent: &Path, name: &str, age: Duration) -> PathBuf {
    let p = parent.join(name);
    fs::create_dir(&p).unwrap();
    let mtime = SystemTime::now() - age;
    filetime::set_file_mtime(&p, FileTime::from_system_time(mtime)).unwrap();
    p
}

fn days(n: u64) -> Duration {
    Duration::from_secs(n * 24 * 60 * 60)
}

struct Scratch {
    _tmp: TempDir,
    target: PathBuf,
    log_file: PathBuf,
    deleted_list: PathBuf,
    lock_file_path: PathBuf,
    config_path: PathBuf,
}

impl Scratch {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let target = tmp.path().join("target");
        fs::create_dir(&target).unwrap();
        let log_file = tmp.path().join("cleanrun.log");
        let deleted_list = tmp.path().join("deleted.list");
        let lock_file_path = tmp.path().join("cleanrun.lock");
        let config_path = tmp.path().join("config.yaml");
        Self {
            _tmp: tmp,
            target,
            log_file,
            deleted_list,
            lock_file_path,
            config_path,
        }
    }

    fn write_config(&self, period: &str) {
        let yaml = format!(
            "target: {}\nperiod: {}\nonly_delete_after: 2020-01-01\nlog_file: {}\ndeleted_list: {}\nlock_file_path: {}\ndelete_regex: '{ILLUMINA_REGEX}'\n",
            self.target.display(),
            period,
            self.log_file.display(),
            self.deleted_list.display(),
            self.lock_file_path.display(),
        );
        fs::write(&self.config_path, yaml).unwrap();
    }
}

#[test]
fn deletes_old_keeps_new() {
    let s = Scratch::new();
    let old_name = "240101_INST1_1_AFC001";
    let new_name = "240102_INST1_2_AFC002";
    let old = mkdir_aged(&s.target, old_name, days(60));
    let new = mkdir_aged(&s.target, new_name, days(1));
    let expected_old = fs::canonicalize(&s.target).unwrap().join(old_name);
    s.write_config("30d");

    let out = run_with_config(&s.config_path);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    assert!(!old.exists(), "old dir should have been deleted");
    assert!(new.exists(), "new dir should remain");

    let listed = fs::read_to_string(&s.deleted_list).unwrap();
    assert_eq!(listed.trim(), expected_old.display().to_string());
}

#[test]
fn dry_run_deletes_nothing_and_checks_writability() {
    let s = Scratch::new();
    let old = mkdir_aged(&s.target, "240101_INST1_1_AFC001", days(60));
    s.write_config("30d");

    let out = run_with_config_and_flags(&s.config_path, &["--dry-run"]);
    assert!(out.status.success());

    assert!(old.exists(), "dry-run must not delete");

    // dry-run touches both files to verify writability
    assert!(s.log_file.exists(), "dry-run must touch log_file");
    assert!(s.deleted_list.exists(), "dry-run must touch deleted_list");

    // but must not write any deletion records
    let listed = fs::read_to_string(&s.deleted_list).unwrap();
    assert!(listed.is_empty(), "dry-run must not write to deleted_list");
}

#[test]
fn safeguard_skips_ancient_dirs() {
    let s = Scratch::new();
    let ancient = mkdir_aged(&s.target, "200101_INST1_1_AFC001", days(365 * 10));
    s.write_config("30d");

    let out = run_with_config(&s.config_path);
    assert!(out.status.success());

    assert!(ancient.exists(), "safeguard should skip 10-year-old dir");
    if s.deleted_list.exists() {
        let listed = fs::read_to_string(&s.deleted_list).unwrap();
        assert!(
            listed.trim().is_empty(),
            "nothing should be listed, got {listed:?}"
        );
    }
}

#[test]
fn files_at_top_level_are_ignored() {
    let s = Scratch::new();
    let old_file = s.target.join("old_file");
    fs::write(&old_file, b"data").unwrap();
    let mtime = SystemTime::now() - days(60);
    filetime::set_file_mtime(&old_file, FileTime::from_system_time(mtime)).unwrap();
    s.write_config("30d");

    let out = run_with_config(&s.config_path);
    assert!(out.status.success());

    assert!(old_file.exists(), "loose files must not be deleted");
}

#[test]
fn appends_to_existing_list() {
    let s = Scratch::new();
    fs::write(&s.deleted_list, "previous-run\n").unwrap();
    let old_name = "240101_INST1_1_AFC001";
    mkdir_aged(&s.target, old_name, days(60));
    let expected_old = fs::canonicalize(&s.target).unwrap().join(old_name);
    s.write_config("30d");

    let out = run_with_config(&s.config_path);
    assert!(out.status.success());

    let listed = fs::read_to_string(&s.deleted_list).unwrap();
    let lines: Vec<&str> = listed.lines().collect();
    assert_eq!(
        lines,
        vec!["previous-run", &expected_old.display().to_string()]
    );
}

#[test]
fn invalid_period_exits_nonzero() {
    let s = Scratch::new();
    s.write_config("notaduration");

    let out = run_with_config(&s.config_path);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(concat!(
            "Error in cleanrun version ",
            env!("CARGO_PKG_VERSION")
        )),
        "stderr was: {stderr}"
    );
    assert!(stderr.contains("invalid period"), "stderr was: {stderr}");
}

#[test]
fn unknown_config_field_exits_nonzero() {
    let s = Scratch::new();
    let yaml = format!(
        "target: {}\nperiod: 30d\nonly_delete_after: 2020-01-01\nlog_file: {}\ndeleted_list: {}\nlock_file_path: {}\ndelete_regex: '{ILLUMINA_REGEX}'\nunexpected: true\n",
        s.target.display(),
        s.log_file.display(),
        s.deleted_list.display(),
        s.lock_file_path.display(),
    );
    fs::write(&s.config_path, yaml).unwrap();

    let out = run_with_config(&s.config_path);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("unknown field"), "stderr was: {stderr}");
    assert!(stderr.contains("unexpected"), "stderr was: {stderr}");
}

#[test]
fn missing_target_exits_nonzero() {
    let s = Scratch::new();
    let bogus = s.target.join("does-not-exist");
    let yaml = format!(
        "target: {}\nperiod: 30d\nonly_delete_after: 2020-01-01\nlog_file: {}\ndeleted_list: {}\nlock_file_path: {}\ndelete_regex: '{ILLUMINA_REGEX}'\n",
        bogus.display(),
        s.log_file.display(),
        s.deleted_list.display(),
        s.lock_file_path.display(),
    );
    fs::write(&s.config_path, yaml).unwrap();

    let out = run_with_config(&s.config_path);
    assert!(!out.status.success());
}

#[test]
fn tilde_config_paths_expand_from_home() {
    let s = Scratch::new();
    let home = s._tmp.path().join("home");
    let target = home.join("target");
    fs::create_dir_all(&target).unwrap();

    let old_name = "240101_INST1_1_AFC001";
    mkdir_aged(&target, old_name, days(60));
    let expected_old = fs::canonicalize(&target).unwrap().join(old_name);

    let yaml = format!(
        "\
target: ~/target
delete_regex: '{ILLUMINA_REGEX}'
period: 30d
only_delete_after: 2020-01-01
log_file: ~/cleanrun.log
deleted_list: ~/deleted.list
lock_file_path: ~/cleanrun.lock
"
    );
    fs::write(&s.config_path, yaml).unwrap();

    let out = run_with_config_and_home(&s.config_path, Some(home.to_str().unwrap()));
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    assert!(!target.join(old_name).exists(), "old dir should be deleted");
    let listed = fs::read_to_string(home.join("deleted.list")).unwrap();
    assert_eq!(listed.trim(), expected_old.display().to_string());
}

#[test]
fn relative_config_path_exits_nonzero() {
    let s = Scratch::new();
    let yaml = format!(
        "target: target\nperiod: 30d\nonly_delete_after: 2020-01-01\nlog_file: {}\ndeleted_list: {}\nlock_file_path: {}\ndelete_regex: '{ILLUMINA_REGEX}'\n",
        s.log_file.display(),
        s.deleted_list.display(),
        s.lock_file_path.display(),
    );
    fs::write(&s.config_path, yaml).unwrap();

    let out = run_with_config(&s.config_path);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("does not begin with / or ~"),
        "stderr was: {stderr}"
    );
}

#[test]
fn tilde_user_config_path_exits_nonzero() {
    let s = Scratch::new();
    let yaml = format!(
        "target: ~someone/target\nperiod: 30d\nonly_delete_after: 2020-01-01\nlog_file: {}\ndeleted_list: {}\nlock_file_path: {}\ndelete_regex: '{ILLUMINA_REGEX}'\n",
        s.log_file.display(),
        s.deleted_list.display(),
        s.lock_file_path.display(),
    );
    fs::write(&s.config_path, yaml).unwrap();

    let out = run_with_config(&s.config_path);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("does not begin with / or ~"),
        "stderr was: {stderr}"
    );
}

#[test]
fn tilde_config_path_without_home_exits_nonzero() {
    let s = Scratch::new();
    let yaml = format!(
        "target: ~/target\nperiod: 30d\nonly_delete_after: 2020-01-01\nlog_file: {}\ndeleted_list: {}\nlock_file_path: {}\ndelete_regex: '{ILLUMINA_REGEX}'\n",
        s.log_file.display(),
        s.deleted_list.display(),
        s.lock_file_path.display(),
    );
    fs::write(&s.config_path, yaml).unwrap();

    let out = run_with_config_and_home(&s.config_path, None);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("HOME not found"), "stderr was: {stderr}");
}

#[test]
fn tilde_config_path_with_relative_home_exits_nonzero() {
    let s = Scratch::new();
    let yaml = format!(
        "target: ~/target\nperiod: 30d\nonly_delete_after: 2020-01-01\nlog_file: {}\ndeleted_list: {}\nlock_file_path: {}\ndelete_regex: '{ILLUMINA_REGEX}'\n",
        s.log_file.display(),
        s.deleted_list.display(),
        s.lock_file_path.display(),
    );
    fs::write(&s.config_path, yaml).unwrap();

    let out = run_with_config_and_home(&s.config_path, Some("relative-home"));
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("HOME is not absolute"),
        "stderr was: {stderr}"
    );
}

#[test]
fn shipped_configs_are_parseable() {
    // Load shipped configs, redirect their paths at tmp locations, and run the
    // binary in dry-run mode. Guards against configs drifting out of sync with
    // the Config schema.
    for config in [
        "examples/config.yaml",
        "deploy/nextseq1000_1/config.yaml",
        "deploy/nextseq1000_2/config.yaml",
    ] {
        let config_path = Path::new(env!("CARGO_MANIFEST_DIR")).join(config);
        let text = fs::read_to_string(&config_path).expect("shipped config should exist");
        let mut value: serde_yaml::Value =
            serde_yaml::from_str(&text).expect("shipped config must be valid YAML");

        let s = Scratch::new();
        let map = value
            .as_mapping_mut()
            .expect("shipped config must be a mapping");
        map.insert("target".into(), s.target.display().to_string().into());
        map.insert("log_file".into(), s.log_file.display().to_string().into());
        map.insert(
            "deleted_list".into(),
            s.deleted_list.display().to_string().into(),
        );
        map.insert(
            "lock_file_path".into(),
            s.lock_file_path.display().to_string().into(),
        );
        fs::write(&s.config_path, serde_yaml::to_string(&value).unwrap()).unwrap();

        let out = run_with_config_and_flags(&s.config_path, &["--dry-run"]);
        assert!(
            out.status.success(),
            "{config} stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn missing_config_file_exits_nonzero() {
    let s = Scratch::new();
    let out = run_with_config(&s.config_path);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(concat!(
            "Error in cleanrun version ",
            env!("CARGO_PKG_VERSION")
        )),
        "stderr was: {stderr}"
    );
    assert!(
        stderr.contains("failed to read config"),
        "stderr was: {stderr}"
    );
}

#[test]
fn dirs_not_matching_delete_regex_are_kept() {
    let s = Scratch::new();
    let matching = mkdir_aged(&s.target, "240101_INST1_1_AFC001", days(60));
    let non_matching = mkdir_aged(&s.target, "not_a_run", days(60));
    s.write_config("30d");

    let out = run_with_config(&s.config_path);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    assert!(!matching.exists(), "matching old dir should be deleted");
    assert!(
        non_matching.exists(),
        "non-matching dir must not be deleted"
    );
}

#[test]
fn invalid_delete_regex_exits_nonzero() {
    let s = Scratch::new();
    let yaml = format!(
        "target: {}\nperiod: 30d\nonly_delete_after: 2020-01-01\nlog_file: {}\ndeleted_list: {}\nlock_file_path: {}\ndelete_regex: '('\n",
        s.target.display(),
        s.log_file.display(),
        s.deleted_list.display(),
        s.lock_file_path.display(),
    );
    fs::write(&s.config_path, yaml).unwrap();

    let out = run_with_config(&s.config_path);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("delete_regex"), "stderr was: {stderr}");
}

#[test]
fn removal_failure_continues_and_exits_nonzero() {
    use std::os::unix::fs::PermissionsExt;

    let s = Scratch::new();
    let stuck = mkdir_aged(&s.target, "240101_INST1_1_AFC001", days(60));
    let removable = mkdir_aged(&s.target, "240102_INST1_2_AFC002", days(60));

    // A file inside a read-only subdirectory cannot be unlinked, so removal of
    // `stuck` fails partway.
    let locked = stuck.join("locked");
    fs::create_dir(&locked).unwrap();
    fs::write(locked.join("file"), b"data").unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
    // Creating `locked` bumped the run dir's mtime, so age it again
    let mtime = SystemTime::now() - days(60);
    filetime::set_file_mtime(&stuck, FileTime::from_system_time(mtime)).unwrap();
    s.write_config("30d");

    let out = run_with_config(&s.config_path);

    // Restore permissions so TempDir can clean up
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "stderr: {stderr}");
    assert!(stderr.contains("Failed to remove"), "stderr: {stderr}");
    assert!(!removable.exists(), "other dirs should still be processed");

    let listed = fs::read_to_string(&s.deleted_list).unwrap();
    let expected = fs::canonicalize(&s.target)
        .unwrap()
        .join("240102_INST1_2_AFC002");
    assert_eq!(listed.trim(), expected.display().to_string());
}

#[test]
fn logs_before_config_parsed_go_to_stderr_and_later_logs_to_file() {
    let s = Scratch::new();
    s.write_config("30d");

    let out = Command::new(bin())
        .arg("--config-path")
        .arg(&s.config_path)
        .env("RUST_LOG", "debug")
        .output()
        .expect("failed to execute cleanrun");
    assert!(out.status.success());

    // The config is logged at debug level while it is being loaded, before the
    // log file is known
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("Config ("), "stderr was: {stderr}");

    let logged = fs::read_to_string(&s.log_file).unwrap();
    assert!(
        logged.contains("Starting cleanrun version"),
        "log file was: {logged}"
    );
}

#[test]
fn held_lock_exits_successfully_without_deleting() {
    let s = Scratch::new();
    let old = mkdir_aged(&s.target, "240101_INST1_1_AFC001", days(60));
    s.write_config("30d");

    let lock = fs::File::create(&s.lock_file_path).unwrap();
    lock.try_lock().unwrap();

    let out = run_with_config(&s.config_path);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        old.exists(),
        "nothing may be deleted while the lock is held"
    );
}
