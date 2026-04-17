use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};

use filetime::FileTime;
use tempfile::TempDir;

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_cleanrun"))
}

fn run(args: &[String]) -> Output {
    Command::new(bin())
        .args(args)
        .output()
        .expect("failed to execute cleanrun")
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
}

impl Scratch {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let target = tmp.path().join("target");
        fs::create_dir(&target).unwrap();
        let log_file = tmp.path().join("cleanrun.log");
        let deleted_list = tmp.path().join("deleted.list");
        Self {
            _tmp: tmp,
            target,
            log_file,
            deleted_list,
        }
    }

    fn common_args(&self) -> Vec<String> {
        vec![
            self.target.display().to_string(),
            "30d".into(),
            "--log-file".into(),
            self.log_file.display().to_string(),
            "--deleted-list".into(),
            self.deleted_list.display().to_string(),
        ]
    }
}

#[test]
fn deletes_old_keeps_new() {
    let s = Scratch::new();
    let old = mkdir_aged(&s.target, "old", days(60));
    let new = mkdir_aged(&s.target, "new", days(1));

    let args = s.common_args();
    let out = run(&args);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    assert!(!old.exists(), "old dir should have been deleted");
    assert!(new.exists(), "new dir should remain");

    let listed = fs::read_to_string(&s.deleted_list).unwrap();
    assert_eq!(listed.trim(), old.display().to_string());
}

#[test]
fn dry_run_deletes_nothing_and_skips_list_file() {
    let s = Scratch::new();
    let old = mkdir_aged(&s.target, "old", days(60));

    let mut args = s.common_args();
    args.push("--dry-run".into());
    let out = run(&args);
    assert!(out.status.success());

    assert!(old.exists(), "dry-run must not delete");
    assert!(
        !s.deleted_list.exists(),
        "dry-run must not create the deleted list"
    );
}

#[test]
fn safeguard_skips_ancient_dirs() {
    let s = Scratch::new();
    let ancient = mkdir_aged(&s.target, "ancient", days(365 * 10));

    let args = s.common_args();
    let out = run(&args);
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

    let args = s.common_args();
    let out = run(&args);
    assert!(out.status.success());

    assert!(old_file.exists(), "loose files must not be deleted");
}

#[test]
fn appends_to_existing_list() {
    let s = Scratch::new();
    fs::write(&s.deleted_list, "previous-run\n").unwrap();
    let old = mkdir_aged(&s.target, "old", days(60));

    let args = s.common_args();
    let out = run(&args);
    assert!(out.status.success());

    let listed = fs::read_to_string(&s.deleted_list).unwrap();
    let lines: Vec<&str> = listed.lines().collect();
    assert_eq!(lines, vec!["previous-run", &old.display().to_string()]);
}

#[test]
fn invalid_period_exits_nonzero() {
    let s = Scratch::new();
    let out = Command::new(bin())
        .arg(&s.target)
        .arg("notaduration")
        .arg("--log-file")
        .arg(&s.log_file)
        .arg("--deleted-list")
        .arg(&s.deleted_list)
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("invalid period"), "stderr was: {stderr}");
}

#[test]
fn missing_target_exits_nonzero() {
    let s = Scratch::new();
    let out = Command::new(bin())
        .arg(s.target.join("does-not-exist"))
        .arg("30d")
        .arg("--log-file")
        .arg(&s.log_file)
        .arg("--deleted-list")
        .arg(&s.deleted_list)
        .output()
        .unwrap();
    assert!(!out.status.success());
}
